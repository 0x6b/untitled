mod stats;
#[cfg(test)]
mod tests;
mod timeline;
mod view;

use std::{
    cell::Cell,
    cmp::Reverse,
    collections::HashMap,
    io,
    io::Error,
    mem::take,
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{Sender, channel},
    },
    thread::spawn,
    time::Duration,
};

use imara_diff::{Algorithm, BasicLineDiffPrinter, Diff, InternedInput};
use rune::Tx;
use rune_kit::TreeModel;
use stats::Stats;
use untitled_app::editor::{
    Editor, TextVersion,
    archive::{self, FileVersion, HistoryFile, HistoryRow, ProjectHistory, history_rows, read},
};

use crate::{K, Menu, Mods, Panel, SidebarFocus, Workspace, input::copy};

#[derive(Clone)]
enum Version {
    Current,
    Local(i64),
    Commit(FileVersion),
}

struct Entry {
    file: Arc<HistoryFile>,
    label: String,
    stamp: String,
    compact: Cell<usize>,
    version: Option<Version>,
    commit: Option<usize>,
    parent: i64,
}

#[derive(Clone, Copy, PartialEq)]
enum Preview {
    Text,
    Parent,
    Current,
}

#[derive(Default)]
pub(super) struct History {
    project: Option<ProjectHistory>,
    filtered: bool,
    document: Option<String>,
    path: PathBuf,
    local: Vec<(Arc<HistoryFile>, HistoryRow)>,
    commits: Vec<(PathBuf, FileVersion)>,
    tree: TreeModel<Entry>,
    groups: HashMap<String, Vec<usize>>,
    stats: Stats,
    split: Option<f32>,
    pinned: Option<String>,
    preview: Option<Preview>,
    content: Option<Result<String, String>>,
    // Workers keep only weak tickets. Closing the panel or switching tabs invalidates replies.
    scan: Arc<()>,
    lookup: Arc<()>,
    render: Arc<()>,
    action_pending: bool,
    next: Option<Sender<()>>,
    scanning: bool,
    local_error: Option<String>,
    vcs_error: Option<String>,
    checkpoint: Option<(TextVersion, bool)>,
}

impl History {
    fn commit<'a>(&'a self, entry: &'a Entry) -> Option<&'a FileVersion> {
        entry.commit.map(|i| &self.commits[i].1)
    }

    fn commit_hash(&self, id: &str) -> Option<&str> {
        self.commit(self.tree.get(id)?)?
            .id
            .split_once(':')
            .map(|(_, hash)| hash)
    }

    fn version(&self, id: &str) -> Option<Version> {
        self.tree.get(id)?.version.clone()
    }

    fn close_preview(&mut self) {
        self.preview = None;
        self.content = None;
        self.render = Arc::new(());
        self.action_pending = false;
    }
}

impl Workspace {
    pub(super) fn focus_history(&mut self, tx: &mut Tx) {
        if !self.session.get_mut().in_project() {
            self.session.get_mut().active().msg = "History requires an open project".into();
            return;
        }
        self.focus_editor(tx);
        self.session.get_mut().active().cancel_japanese();
        self.panels.reset();
        self.panels.history = true;
        self.sidebar_focus = Some(SidebarFocus::History);
    }

    pub(super) fn sync_history(&mut self) {
        let session = self.session.get_mut();
        let h = &mut self.history;
        if self.sidebar_focus != Some(SidebarFocus::History) && h.preview.is_some() {
            h.close_preview();
        }
        let project =
            if self.panels.history { session.project_history(&self.network) } else { None };
        let target = project.as_ref().filter(|_| !session.tabs.is_empty()).and_then(|p| {
            let ed = session.active();
            ed.persistent_document_id().map(|id| (id.to_owned(), p.path(ed)))
        });
        let (document, path) = target.map_or_default(|(id, p)| (Some(id), p));
        if h.project == project && h.document == document && h.path == path {
            return;
        }
        *h = History {
            split: h.split,
            filtered: h.filtered && document.is_some(),
            document,
            path,
            project: project.clone(),
            ..Default::default()
        };
        if matches!(self.editor_menu, Some(Menu::History(..))) {
            self.editor_menu = None;
        }
        let Some(project) = project else { return };
        h.stats = Stats::start(self.file.clone(), &h.scan, self.handle.clone(), project.clone());
        h.rebuild();
        if project.can_scan() {
            h.scanning = true;
            let ticket = Arc::downgrade(&h.scan);
            let handle = self.handle.clone();
            spawn(move || {
                let mut batch = Vec::new();
                let emit = |versions: Vec<(PathBuf, FileVersion)>| {
                    if ticket.upgrade().is_none() {
                        return false;
                    }
                    if batch.len() >= 64 {
                        let (send, recv) = channel();
                        let page = take(&mut batch);
                        let pending = ticket.clone();
                        handle.update_if(move |s, _| {
                            if pending.upgrade().is_none() {
                                return false;
                            }
                            s.history.commits.extend(page);
                            s.history.next = Some(send);
                            s.refresh_history_rows();
                            true
                        });
                        if recv.recv().is_err() {
                            return false;
                        }
                    }
                    batch.extend(versions);
                    true
                };
                let result = project.scan(emit);
                handle.update_if(move |s, _| {
                    if ticket.upgrade().is_none() {
                        return false;
                    }
                    let h = &mut s.history;
                    h.scanning = false;
                    h.commits.extend(batch);
                    h.vcs_error = result.err().map(|e| format!("VCS: {e}"));
                    s.refresh_history_rows();
                    true
                });
            });
        }
        self.load_local_history(false);
    }

    fn refresh_history_rows(&mut self) {
        self.history.rebuild();
        // Late matches can change the preview, but must not cancel an explicit open or restore.
        if self.history.preview.is_some() && !self.history.action_pending {
            self.history_content(false);
        }
    }

    pub(super) fn load_local_history(&mut self, saved: bool) {
        let h = &mut self.history;
        let Some(project) = h.project.clone() else { return };
        let session = self.session.get_mut();
        let ed = session.active();
        let stamp = (ed.buffer.text_version().clone(), ed.buffer.is_dirty());
        if h.checkpoint.as_ref() == Some(&stamp) {
            return;
        }
        if saved {
            h.checkpoint = Some(stamp);
        }
        h.lookup = Arc::new(());
        let ticket = Arc::downgrade(&h.lookup);
        let drafts = session.project_drafts();
        let (db, handle) = (self.file.clone(), self.handle.clone());
        if let Err(e) = rune::task::spawn("local-history", move || {
            let result = (|| -> io::Result<_> {
                let mut rows = Vec::new();
                let files = project.files(&db, &drafts)?;
                for file in files {
                    if ticket.upgrade().is_none() {
                        break;
                    }
                    let file = Arc::new(file);
                    rows.extend(
                        history_rows(&db, &file.document, &file.path)?
                            .into_iter()
                            .map(|v| (file.clone(), v)),
                    );
                }
                rows.sort_by_key(|(_, v)| Reverse((v.time, v.revision)));
                Ok(rows)
            })();
            handle.update_if(move |s, _| {
                if ticket.upgrade().is_none() {
                    return false;
                }
                let h = &mut s.history;
                match result {
                    Ok(rows) => {
                        h.local = rows;
                        h.local_error = None;
                    }
                    Err(e) => h.local_error = Some(format!("Local: {e}")),
                }
                s.refresh_history_rows();
                true
            });
        }) {
            h.checkpoint = None;
            h.local_error = Some(format!("Local: {e}"));
        }
    }

    pub(super) fn pin_history(&mut self) {
        let h = &mut self.history;
        if let Some(id) = h.tree.cursor().filter(|id| h.version(id).is_some()) {
            h.pinned = (h.pinned.as_deref() != Some(id)).then(|| id.to_owned());
            h.close_preview();
        }
    }

    pub(super) fn history_key(&mut self, key: K, mods: Mods, tx: &mut Tx) {
        if mods == Mods::SHIFT && key == K::Enter && !tx.key_repeat() {
            return self.restore_history();
        }
        if !mods.is_empty() && !(mods == Mods::SHIFT && matches!(key, K::Char('d' | 'D'))) {
            return;
        }
        let h = &mut self.history;
        if key == K::Esc {
            if h.preview.is_some() {
                h.close_preview();
            } else {
                self.toggle(Panel::History, tx);
            }
            return;
        }
        if key == K::Char('r') && !tx.key_repeat() {
            h.project = None;
            self.sync_history();
            return;
        }
        if key == K::Char('f') && !tx.key_repeat() && h.document.is_some() {
            h.filtered = !h.filtered;
            h.pinned = None;
            h.close_preview();
            h.rebuild();
            return;
        }
        let Some(id) = h.tree.cursor().map(str::to_owned) else { return };
        match key {
            K::Up | K::Down | K::Char('j' | 'k') => {
                let delta = if matches!(key, K::Up | K::Char('k')) { -1 } else { 1 };
                let pos = h.tree.visible_row(&id).unwrap_or(0).saturating_add_signed(delta);
                if let Some(next) = h.tree.visible_id(pos).map(str::to_owned) {
                    h.tree.select(&next);
                }
            }
            K::Char('h') | K::Left => {
                if h.tree.is_expanded(&id) {
                    h.tree.set_expanded(&id, false);
                } else if let Some(parent) = h.tree.parent(&id).map(str::to_owned) {
                    h.tree.select(&parent);
                    h.tree.set_expanded(&parent, false);
                }
                h.compact_times();
            }
            K::Enter if !tx.key_repeat() && h.tree.is_branch(&id) && h.version(&id).is_some() => {
                return self.history_content(true);
            }
            K::Char('l') | K::Right | K::Enter if !tx.key_repeat() => {
                return self.activate_history(tx);
            }
            K::Char('m') if !tx.key_repeat() => return self.pin_history(),
            K::Char('y') if !tx.key_repeat() => {
                if let Some(hash) = h.commit_hash(&id) {
                    copy(&mut self.clipboard, hash.to_owned(), tx);
                }
                return;
            }
            K::Char('p' | 'd' | 'D') if !tx.key_repeat() => {
                let mode = match key {
                    K::Char('p') => Preview::Text,
                    K::Char('D') => Preview::Current,
                    _ if mods == Mods::SHIFT => Preview::Current,
                    _ => Preview::Parent,
                };
                if h.preview == Some(mode) {
                    return h.close_preview();
                }
                h.preview = Some(mode);
            }
            _ => return,
        }
        if let Some(selected) = h.tree.cursor() {
            tx.scroll_into_view_in("history-tree", selected.to_owned());
        }
        self.history_content(false);
    }

    fn activate_history(&mut self, tx: &mut Tx) {
        let h = &mut self.history;
        let Some(id) = h.tree.cursor().map(str::to_owned) else { return };
        if h.tree.is_branch(&id) {
            h.tree.toggle(&id);
            h.populate_group(&id);
            h.compact_times();
            self.history_content(false);
        } else if id == "more" {
            if let Some(next) = h.next.take() {
                let _ = next.send(());
            }
        } else if id == "current" {
            self.focus_editor(tx);
        } else {
            self.history_content(true);
        }
    }

    fn restore_history(&mut self) {
        let h = &mut self.history;
        let Some(entry) = h.tree.cursor().and_then(|id| h.tree.get(id)) else { return };
        let Some(Version::Local(revision)) = entry.version else { return };
        let document = entry.file.document.clone();
        let editor = self.session.get_mut().active();
        if editor.persistent_document_id() != Some(&document) {
            editor.msg = "Open this manuscript before restoring a revision".into();
            return;
        }
        let snapshot = editor.buffer.snapshot();
        h.render = Arc::new(());
        h.action_pending = true;
        let ticket = Arc::downgrade(&h.render);
        let (db, handle) = (self.file.clone(), self.handle.clone());
        if let Err(e) = rune::task::spawn("restore-history", move || {
            let result = read(&db, &document, revision);
            handle.update_if(move |s, tx| {
                if ticket.upgrade().is_none() {
                    return false;
                }
                s.history.action_pending = false;
                if s.sidebar_focus != Some(SidebarFocus::History) {
                    return false;
                }
                let ed = s.session.get_mut().active();
                if ed.persistent_document_id() != Some(&document)
                    || !Arc::ptr_eq(&ed.buffer.snapshot(), &snapshot)
                {
                    ed.msg = "Manuscript changed; restore cancelled".into();
                    return true;
                }
                match result {
                    Ok(body) => {
                        ed.apply_format(&body);
                        ed.msg = format!("Restored r{revision} in the editor");
                        s.focus_editor(tx);
                        s.changed(tx);
                    }
                    Err(e) => ed.msg = format!("History: {e}"),
                }
                true
            });
        }) {
            h.action_pending = false;
            editor.msg = format!("History: {e}");
        }
    }

    fn history_content(&mut self, open: bool) {
        let h = &mut self.history;
        h.render = Arc::new(());
        h.action_pending = false;
        h.content = None;
        if !open && h.preview.is_none() {
            return;
        }
        let Some(entry) = h.tree.cursor().and_then(|id| h.tree.get(id)) else { return };
        let Some(selected) = entry.version.clone() else { return };
        let file = entry.file.clone();
        let document = file.document.clone();
        let Some(project) = h.project.clone() else { return };
        let editor = self.session.get_mut().tabs.iter().find(|ed| {
            if document.is_empty() {
                project.path(ed) == file.path
            } else {
                ed.persistent_document_id() == Some(&document)
            }
        });
        let current = editor.map(|ed| ed.buffer.snapshot());
        let mode = if open { None } else { h.preview };
        let base = h.base(entry).and_then(|e| Some((e.file.clone(), e.version.clone()?)));
        let selected = if mode == Some(Preview::Parent) && base.is_none() {
            h.commit(entry).cloned().map_or(selected, Version::Commit)
        } else {
            selected
        };
        let revision = match &selected {
            Version::Local(id) => Some(*id),
            Version::Current => editor.and_then(Editor::current_revision),
            Version::Commit(_) => None,
        };
        let parent = if matches!(selected, Version::Current) {
            revision.and_then(|id| {
                h.local
                    .iter()
                    .find(|(f, v)| f.document == document && v.revision == id)
                    .map(|(_, v)| v.parent)
            })
        } else {
            Some(entry.parent)
        };
        let (path, db, handle) = (file.path.clone(), self.file.clone(), self.handle.clone());
        h.action_pending = open;
        let ticket = Arc::downgrade(&h.render);
        let delay = if open { Duration::ZERO } else { Duration::from_millis(50) };
        if let Err(e) = rune::task::spawn_after("history-preview", delay, move || {
            if ticket.upgrade().is_none() {
                return;
            }
            let read = |v| match v {
                Version::Current => match &current {
                    Some(text) => Ok(text.as_ref().clone()),
                    None => project.current(&db, &file),
                },
                Version::Local(0) => Ok(String::new()),
                Version::Local(id) => read(&db, &document, id),
                Version::Commit(ref version) => project.commit_text(&path, version, false),
            };
            let result = (|| -> io::Result<String> {
                match mode {
                    Some(Preview::Parent) => {
                        let before = match (base, &selected) {
                            (Some((source, Version::Local(id))), _) if id != 0 => {
                                archive::read(&db, &source.document, id)?
                            }
                            (Some((_, v)), _) => read(v)?,
                            (_, Version::Commit(v)) => project.commit_text(&path, v, true)?,
                            _ if parent.is_none() && revision.is_some_and(|id| id != 0) => {
                                return Err(Error::other("Parent not yet available"));
                            }
                            _ => read(Version::Local(parent.unwrap_or(0)))?,
                        };
                        Ok(diff(&before, &read(selected)?))
                    }
                    Some(Preview::Current) => Ok(diff(&read(selected)?, &read(Version::Current)?)),
                    _ => read(selected),
                }
            })();
            handle.update_if(move |s, tx| {
                if ticket.upgrade().is_none() {
                    return false;
                }
                s.history.action_pending = false;
                if s.sidebar_focus != Some(SidebarFocus::History) {
                    return false;
                }
                if open {
                    match result {
                        Ok(body) => {
                            s.focus_editor(tx);
                            let session = s.session.get_mut();
                            session.new_scratch();
                            session.active().replace(0, 0, &body);
                            s.changed(tx);
                        }
                        Err(e) => s.session.get_mut().active().msg = format!("History: {e}"),
                    }
                } else {
                    s.history.content = Some(result.map_err(|e| e.to_string()));
                }
                true
            });
        }) {
            h.action_pending = false;
            h.content = Some(Err(e.to_string()));
        }
    }
}

fn line_diff(input: &InternedInput<&str>) -> Diff {
    let mut diff = Diff::compute(Algorithm::Histogram, input);
    diff.postprocess_lines(input);
    diff
}

fn diff(from: &str, to: &str) -> String {
    if from == to {
        return "No changes".into();
    }
    let input = InternedInput::new(from, to);
    let diff = line_diff(&input);
    diff.unified_diff(&BasicLineDiffPrinter(&input.interner), Default::default(), &input)
        .to_string()
}
