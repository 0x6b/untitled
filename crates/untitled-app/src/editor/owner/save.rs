//! Speculate on an isolated journal. Only the editor thread can publish a
//! staged replacement, after checking both the live tab and the disk again.
use std::{ops::Range, sync::Arc};

use tempfile::NamedTempFile;
use untitled_sync::Snapshot;
use untitled_workspace::Save;

use super::*;
use crate::editor::{
    Buffer, InputState, InsertState, Journal, Mode, Spans,
    session::{commit_document, disk_matches, stage_remote_document},
};

type Ranges = Vec<Vec<Option<Range<usize>>>>;

pub(in crate::editor) struct Guard {
    root: PathBuf,
    name: String,
    draft: Option<String>,
    live: Option<Live>,
}

struct Live {
    id: String,
    text: Arc<String>,
    revision: i64,
    last: i64,
    mode: Mode,
    spans: Spans,
    head: usize,
    ranges: Ranges,
    baseline: Option<Arc<String>>,
}

pub(in crate::editor) struct Staged {
    temp: Option<NamedTempFile>,
    buffer: Box<dyn FnOnce() -> Editor + Send>,
    ranges: Ranges,
    response: ReadResult,
}

fn ranges(b: &Buffer) -> Ranges {
    b.live_ranges().map(|r| r.borrow().clone()).collect()
}

// Buffer itself contains UI-local identities, weak references and caches.
// Reconstitute just the editable state, in either direction.
pub(in crate::editor) fn snapshot(e: &Editor) -> impl FnOnce() -> Editor + Send + 'static + use<> {
    transfer(e.buffer.worker_copy(), e.journal.as_ref().unwrap())
}

pub(in crate::editor) fn worker_result(e: Editor) -> impl FnOnce() -> Editor + Send + 'static {
    transfer(e.buffer.into_worker_result(), e.journal.as_ref().unwrap())
}

fn transfer<B: FnOnce() -> Buffer + Send + 'static>(
    buffer: B,
    journal: &Journal,
) -> impl FnOnce() -> Editor + Send + 'static + use<B> {
    let journal = journal.save_snapshot();
    move || Editor {
        buffer: buffer(),
        journal: Some(journal()),
        ..Default::default()
    }
}

impl Session {
    pub(in crate::editor) fn prepare_owner_save(
        &mut self,
        args: Save,
    ) -> Result<(Guard, impl FnOnce() -> Result<Staged> + Send + 'static + use<>)> {
        let Save { file, text, base: expected, draft, history, .. } = args;
        let name = file.path;
        let history = history.map(Snapshot::inline).transpose()?;
        let root = self.owner_root(&file.project.project)?;
        let db = self.ensure_workspace_history()?.to_owned();
        let create = expected.is_none() && valid_path(&name);
        if draft.is_some() && (!create || history.is_none()) {
            return Err(Error::other("Expected a new file and project draft history"));
        }
        let path = valid_path(&name).then(|| root.join(&name));
        let (live, buffer) = self.with_owner_project(&root, |s| {
            if create {
                s.prepare_file_operation(FileOperation::Create {
                    path: name.clone(),
                    text: String::new(),
                })?;
            }
            let e = if let Some(source) = &draft {
                let Some(index) = s.draft_index(source, history.as_ref().unwrap())? else {
                    let id = s.new_draft_id(&source.path, &source.base)?;
                    let mut b = Editor::default();
                    b.set_journal(Some(Journal::scratch(&db, id)));
                    return Ok((None, snapshot(&b)));
                };
                Some(&s.tabs[index])
            } else if create {
                let mut b = Editor::default();
                b.set_journal(Some(Journal::new(&db)));
                return Ok((None, snapshot(&b)));
            } else if let Some(path) = &path {
                if !s.tabs.iter().any(|e| e.path == *path) {
                    s.add(Some(saved_file(&root, &name)?))?;
                }
                s.tabs.iter().find(|e| e.path == *path)
            } else {
                s.tabs.iter().find(|e| draft_id(e).as_ref() == Some(&name))
            }
            .ok_or_else(|| Error::other("Unknown project document"))?;
            let b = &e.buffer;
            if !create && path.is_some() && (b.dirty || e.disk_conflict || b.baseline.is_none()) {
                return Err(Error::other("Owner has unsaved changes"));
            }
            let j = b
                .revisions
                .as_ref()
                .ok_or_else(|| Error::other("Missing document history"))?;
            let live = Live {
                id: e.persistent_document_id().unwrap().to_owned(),
                text: b.snapshot(),
                revision: j.current,
                last: j.last,
                mode: e.mode(),
                spans: b.spans.clone(),
                head: b.head,
                ranges: ranges(b),
                baseline: b.baseline.clone(),
            };
            Ok((Some(live), snapshot(e)))
        })?;
        let mode = live.as_ref().map_or(Mode::Normal, |l| l.mode);
        let tracked = live.as_ref().map_or_default(|l| l.ranges.clone());
        let guard = Guard {
            root: root.clone(),
            name: name.clone(),
            draft: draft.map(|source| source.path),
            live,
        };
        Ok((guard, move || {
            let mut e = Editor { path: path.clone().unwrap_or_default(), ..buffer() };
            e.set_mode(mode);
            let _handles = tracked
                .into_iter()
                .map(|r| e.buffer.track_ranges(r))
                .collect::<Vec<_>>();
            if path.is_some()
                && !create
                && !disk_matches(&saved_file(&root, &name)?, e.buffer.text())?
            {
                return Err(Error::other("File changed on disk; read again"));
            }
            let text = text.as_str();
            check_text(text)?;
            let replay = !create && expected.as_deref() != Some(base(&e, &name).as_str());
            let mut temp = None;
            let mut heads = Vec::new();
            if replay {
                if expected.is_none() || e.buffer.text() != text {
                    return Err(Error::other("Stale project document; read again"));
                }
            } else {
                if let Some(history) = history {
                    heads = e.adopt_peer_history(history, text)?;
                } else if e.buffer.text() != text {
                    e.apply_format(text);
                }
                if let Some(path) = path {
                    if let Some(formatted) = e.text_for_save(&path)? {
                        e.apply_format(&formatted);
                    }
                    check_text(e.buffer.text())?;
                    // Formatting may have taken long enough for a directory
                    // to be replaced. Do not stage outside the project.
                    let parent = path.parent().unwrap();
                    if parent.canonicalize()? != parent || (!create && !valid_file(&path)) {
                        return Err(Error::other("Project path changed; read again"));
                    }
                    temp = Some(stage_remote_document(
                        &path,
                        e.buffer.text(),
                        e.buffer.baseline.as_deref(),
                    )?);
                    e.buffer.baseline = Some(e.buffer.snapshot());
                    e.mark_disk_revision();
                    e.journal
                        .as_ref()
                        .unwrap()
                        .record_write(&path, e.buffer.text().as_bytes());
                    e.buffer.dirty = false;
                }
            }
            let history = e.prepare_revision_snapshot(heads)?()?;
            let response = ReadResult {
                text: e.buffer.snapshot(),
                base: base(&e, &name),
                history: Some(history),
                receipt: None,
            };
            Ok(Staged {
                temp,
                ranges: ranges(&e.buffer),
                buffer: Box::new(worker_result(e)),
                response,
            })
        }))
    }
}

impl Guard {
    pub(in crate::editor) fn commit(
        self,
        session: &mut Session,
        staged: Staged,
    ) -> Result<ReadResult> {
        let Self { root, name, draft, live } = self;
        let Staged { temp, buffer, ranges: mapped, response } = staged;
        let stale = || Error::other("Owner document changed; read again");
        if !session.choices().contains(&WorkspaceId::Project(root.clone()))
            || root.canonicalize()? != root
        {
            return Err(stale());
        }
        if let Some(live) = live {
            if let Some(source) = &draft {
                session.with_owner_project(&root, |s| {
                    if !s.tabs.iter().any(|e| draft_id(e).as_ref() == Some(source)) {
                        return Err(stale());
                    }
                    s.prepare_file_operation(FileOperation::Create {
                        path: name.clone(),
                        text: String::new(),
                    })?;
                    Ok(())
                })?;
            }
            let e = session
                .all_tabs_mut()
                .find(|e| e.persistent_document_id() == Some(live.id.as_str()))
                .ok_or_else(stale)?;
            let b = &e.buffer;
            if !Arc::ptr_eq(b.shared_text(), &live.text)
                || e.current_revision() != Some(live.revision)
                || e.mode() != live.mode
                || b.spans != live.spans
                || b.head != live.head
                || b.revisions.as_ref().is_none_or(|j| j.last != live.last)
                || ranges(b) != live.ranges
                || e.disk_conflict
            {
                return Err(stale());
            }
            if let Some(original) = live.baseline {
                if e.path != saved_file(&root, &name)? || b.dirty {
                    return Err(stale());
                }
                if let Some(temp) = temp {
                    commit_document(temp, &e.path, Some(&original))?;
                } else if !disk_matches(&e.path, &original)? {
                    return Err(stale());
                }
            } else if draft.is_some() {
                let path = root.join(&name);
                commit_document(temp.ok_or_else(stale)?, &path, None)?;
                e.path = path;
            } else if draft_id(e).as_ref() != Some(&name) {
                return Err(stale());
            }
            let staged = buffer();
            e.journal = staged.journal;
            e.buffer.adopt_worker_copy(staged.buffer, mapped);
            if let InputState::Insert(state) = &mut e.interaction.input {
                *state = InsertState::Fresh;
            }
        } else {
            session.with_owner_project(&root, |s| {
                if let Some(source) = draft {
                    s.new_draft_id(&source, "")?;
                }
                s.prepare_file_operation(FileOperation::Create {
                    path: name.clone(),
                    text: String::new(),
                })?;
                let path = root.join(name);
                commit_document(temp.ok_or_else(stale)?, &path, None)?;
                s.add(None)?;
                let e = s.active();
                e.path = path;
                let next = buffer();
                e.buffer = next.buffer;
                e.journal = next.journal;
                Ok(())
            })?;
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use fs::write;

    use super::*;
    use crate::test_support::temp_project;

    #[test]
    fn remote_project_draft_first_write_before_sync_blocks_late_or_foreign_history() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let mut s = Session::open_locked(&root.join("owner.sqlite"), vec![root.into()], |_| {})?;
        let mut client = Session::open_locked(&root.join("client.sqlite"), vec![], |_| {})?;
        let e = client.active();
        e.apply_format("first\n");
        e.apply_format("second\n");
        let history = e.revision_snapshot()?;
        let name = draft_id(e).unwrap();
        let args = json!({"project":project_id(root),"path":"page.md","base":null,
            "draft":{"path":name,"base":""},"history":history,"text":"second\n"});
        s.serve_project("save", &args)?;
        let mut sync = json!({"project":project_id(root),"path":name,"base":"",
            "history":history,"draft_text":"second\n"});
        assert!(s.serve_project("history", &sync).is_err());
        assert_eq!(s.serve_project("read", &args)?["history"], history);
        s.new_in_scratch();
        s.active().apply_format("private\n");
        sync["path"] = json!(draft_id(s.active()).unwrap());
        assert!(s.serve_project("history", &sync).is_err());
        assert_eq!(s.active().buffer.text(), "private\n");
        Ok(())
    }

    #[test]
    fn remote_save_returns_the_written_text_even_when_formatting_is_disabled() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let mut s = Session::open_locked(&root.join("owner.sqlite"), vec![root.into()], |_| {})?;
        let text = "<!-- dprint-ignore-file -->\r\n日本語Rust";
        let args = json!({"project":project_id(root), "path":"page.md", "base":null, "text":text});
        let saved = s.serve_project("save", &args)?;
        let expected = format!("{text}\r\n");
        assert_eq!(saved["text"], expected);
        assert_eq!(s.active().buffer.text(), expected);
        assert_eq!(fs::read_to_string(root.join("page.md"))?, expected);
        Ok(())
    }

    #[test]
    fn staged_save_rechecks_disk_and_edits_and_never_clobbers_a_create() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let path = root.join("page.md");
        let db = root.join("session.sqlite");
        let mut s = Session::open_locked(&db, vec![root.into()], |_| {})?;
        let mut args =
            json!({"project":project_id(root), "path":"page.md", "base":null, "text":"peer\n"});
        let (guard, work) = s.prepare_owner_save(Save::deserialize(&args)?)?;
        let staged = work()?;
        assert!(!path.exists());
        write(&path, "original\n")?;
        assert!(guard.commit(&mut s, staged).is_err());
        assert_eq!(fs::read_to_string(&path)?, "original\n");
        s.add(Some(path.clone()))?;
        args["base"] = s.serve_project("read", &args)?["base"].take();
        let (guard, work) = s.prepare_owner_save(Save::deserialize(&args)?)?;
        let staged = work()?;
        write(&path, "external\n")?;
        assert!(guard.commit(&mut s, staged).is_err());
        assert_eq!(fs::read_to_string(&path)?, "external\n");
        assert_eq!(s.active().buffer.text(), "original\n");
        write(&path, "original\n")?;
        let (guard, work) = s.prepare_owner_save(Save::deserialize(args)?)?;
        s.active().apply_format("local original\n");
        assert!(guard.commit(&mut s, work()?).is_err());
        assert_eq!(s.active().buffer.text(), "local original\n");
        assert_eq!(fs::read_to_string(&path)?, "original\n");
        Ok(())
    }
}
