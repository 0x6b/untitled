//! Local project tools. Project IDs are lookup keys, never caller-supplied roots.
use std::{
    collections::BTreeMap,
    fs,
    io::{Error, Result},
    path::{MAIN_SEPARATOR, Path, PathBuf},
    sync::{Arc, OnceLock},
};

use helix_core::SmallVec;
use ignore::WalkBuilder;
#[cfg(test)]
use serde::Deserialize;
use serde::Serialize;
#[cfg(test)]
use serde_json::{Value, json, to_value};
use untitled_sync::{History, HistoryAck, Snapshot};
use untitled_workspace::Request;

use super::{
    Editor, is_markdown,
    project_search::{PAGE, RemoteHit, RemotePage},
    remote::{DraftBase, ExplorerMetadata, Listing},
    session::{FileOperation, Session, WorkspaceId},
};

mod files;
pub(super) use files::IMAGE_LIMIT;
pub(super) mod save;

const MAX_TEXT: usize = 2 * 1024 * 1024;

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{mem::take, sync::Weak};

use blake3::{Hasher, hash};
use files::listing_metadata;
use untitled_search::{Hit, Literal};
use untitled_store::Document;
use untitled_sync::HistoryAck::Draft;
#[cfg(test)]
use untitled_workspace::Files;
pub(super) use untitled_workspace::ReadRequest;
#[cfg(test)]
use untitled_workspace::Search;
use untitled_workspace::{ExplorerTree, File};
use uuid::Uuid;

#[derive(Serialize)]
pub(super) struct ReadResult {
    text: Arc<String>,
    pub base: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    history: Option<History>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(super) enum ListingResult {
    Rows(Vec<String>),
    Tree(ExplorerTree),
    Page(RemotePage),
}

pub(super) type SearchSlot = Arc<OnceLock<SearchCursor>>;

pub(super) struct SearchCursor {
    root: PathBuf,
    query: String,
    offset: usize,
    files: BTreeMap<String, Option<Arc<String>>>,
    line: usize,
    byte: usize,
}

// Borrow up to 17 lines until the final join. Keep the match visible even
// when the entire manuscript is on one line.
fn search_preview(text: &str, byte: usize, snippet: &str) -> (String, usize) {
    let mut lines: SmallVec<[&str; 17]> = text[..byte].lines().rev().take(8).collect();
    lines.reverse();
    let focus = lines.len();
    lines.extend(text[byte..].lines().take(17 - focus));
    for (i, s) in lines.iter_mut().enumerate() {
        if s.len() > 512 {
            *s = if i == focus { snippet } else { &s[..s.floor_char_boundary(512)] };
        }
    }
    (lines.join("\n"), focus + 1)
}

#[cfg(test)]
fn field<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| Error::other(format!("Expected {key}")))
}

pub(super) fn project_id(root: &Path) -> String {
    hash(root.as_os_str().as_encoded_bytes()).to_string()
}

fn draft_id(editor: &Editor) -> Option<String> {
    // ':' is forbidden in real project paths, so this namespace cannot shadow files.
    (editor.path.as_os_str().is_empty()
        && editor.context.remote.is_none()
        && !editor.ghosttext_connected
        && editor.ghosttext_source.is_none())
    .then(|| {
        let id = editor
            .persistent_document_id()
            .map_or_else(|| editor.context.scratch_number.to_string(), str::to_owned);
        format!("draft:{id}.md")
    })
}

pub(super) fn valid_path(name: &str) -> bool {
    is_markdown(Path::new(name)) && visible_name(name)
}

pub(super) fn visible_name(name: &str) -> bool {
    !name.contains([':', '\\'])
        && !name.contains(char::is_control)
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(['.', ' ']))
}

fn valid_file(path: &Path) -> bool {
    regular_file(path, MAX_TEXT)
}

pub(super) fn walk_project(
    root: &Path,
    folders: bool,
    check: impl Fn() -> Result<()>,
    mut visit: impl FnMut(String, &Path),
) -> Result<()> {
    if root.canonicalize()? != root {
        return Err(Error::other("Project moved"));
    }
    for entry in WalkBuilder::new(root).require_git(false).build().flatten() {
        check()?;
        let path = entry.path();
        let Some(relative) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
            continue;
        };
        let name = relative.replace(MAIN_SEPARATOR, "/");
        if entry.file_type().is_some_and(|ty| ty.is_dir()) {
            if folders && visible_name(&name) && path.canonicalize().is_ok_and(|p| p == path) {
                visit(format!("{name}/"), path);
            }
        } else if valid_path(&name) && valid_file(path) {
            visit(name, path);
        }
    }
    Ok(())
}

fn regular_file(path: &Path, limit: usize) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    #[cfg(unix)]
    if MetadataExt::nlink(&meta) != 1 {
        return false;
    }
    meta.is_file() && meta.len() <= limit as u64 && path.canonicalize().is_ok_and(|p| p == path)
}

fn check_text(text: &str) -> Result<()> {
    if text.len() > MAX_TEXT || text.contains('\0') {
        return Err(Error::other("Expected project text up to 2 MiB"));
    }
    Ok(())
}

fn saved_file(root: &Path, name: &str) -> Result<PathBuf> {
    visible_file(root, name, MAX_TEXT)
        .filter(|path| is_markdown(path))
        .ok_or_else(|| Error::other("Expected a visible, saved project Markdown file"))
}

fn visible_file(root: &Path, name: &str, limit: usize) -> Option<PathBuf> {
    if visible_name(name) {
        let path = root.join(name);
        // Match the listing's ignore policy without walking unrelated subtrees.
        let target = path.clone();
        if WalkBuilder::new(root)
            .require_git(false)
            .filter_entry(move |entry| target.starts_with(entry.path()))
            .build()
            .flatten()
            .any(|entry| entry.path() == path && entry.file_type().is_some_and(|t| t.is_file()))
            && regular_file(&path, limit)
        {
            return Some(path);
        }
    }
    None
}

fn base_prefix(editor: &Editor, name: &str) -> Hasher {
    let mut hash = Hasher::new();
    hash.update(name.as_bytes()).update(&[0]);
    hash.update(editor.persistent_document_id().unwrap_or_default().as_bytes())
        .update(&[0]);
    hash.update(&editor.current_revision().unwrap_or_default().to_le_bytes());
    hash
}

fn base(editor: &Editor, name: &str) -> String {
    base_prefix(editor, name)
        .update(editor.buffer.text().as_bytes())
        .finalize()
        .to_string()
}

impl Session {
    // Most conditional reads find an unchanged file. Compare an immutable
    // snapshot on the worker without activating the owner's project or tab.
    pub(super) fn prepare_disk_check(
        &self,
        args: &ReadRequest,
    ) -> Option<impl FnOnce() -> Result<bool> + Send + 'static + use<>> {
        let known = args.known.clone()?;
        let name = args.path.clone();
        if !valid_path(&name) {
            return None;
        }
        let root = self.choices().into_iter().find_map(|id| match id {
            WorkspaceId::Project(root) if args.project == project_id(&root) => Some(root),
            _ => None,
        })?;
        let path = root.join(&name);
        let e = self.all_tabs().find(|e| e.path == path)?;
        let text = e.buffer.snapshot();
        let dirty = e.buffer.dirty || e.disk_conflict;
        let mut hash = base_prefix(e, &name);
        Some(move || {
            if dirty {
                return Ok(false);
            }
            let path = saved_file(&root, &name)?;
            let changed = hash.update(text.as_bytes()).finalize().to_string() != known
                || fs::read_to_string(path)? != *text;
            Ok(changed)
        })
    }

    pub(super) fn owner_root(&self, id: &str) -> Result<PathBuf> {
        self.choices()
            .into_iter()
            .find_map(|workspace| match workspace {
                WorkspaceId::Project(root) if project_id(&root) == id => Some(root),
                _ => None,
            })
            .filter(|root| root.is_dir() && root.canonicalize().is_ok_and(|p| p == *root))
            .ok_or_else(|| Error::other("Unknown or unavailable local project"))
    }

    pub(super) fn manuscript_target(
        &self,
        file: &File,
        require_saved: bool,
    ) -> Result<(PathBuf, PathBuf)> {
        let root = self.owner_root(&file.project.project)?;
        let name = &file.path;
        if !valid_path(name) {
            return Err(Error::other("Invalid manuscript path"));
        }
        let path = if require_saved {
            saved_file(&root, name)?
        } else {
            // Continuations only look up an existing turn, never read this file.
            root.join(name)
        };
        Ok((root, path))
    }

    pub(super) fn review_target(&self, file: &File) -> Result<(PathBuf, PathBuf)> {
        let (root, path) = self.manuscript_target(file, true)?;
        let text = fs::read_to_string(&path)?;
        check_text(&text)?;
        if self
            .all_tabs()
            .any(|e| e.path == path && (e.buffer.dirty || e.buffer.text() != text))
            || self.parked.iter().any(|w| w.saved.iter().any(|t| t.path == path))
        {
            return Err(Error::other("Open and save the owner's file before review"));
        }
        Ok((root, path))
    }

    #[cfg(test)]
    pub fn serve_project(&mut self, name: &str, args: &Value) -> Result<Value> {
        self.serve_project_for(None, name, args)
    }

    #[cfg(test)]
    pub(super) fn serve_project_for(
        &mut self,
        peer: Option<&str>,
        name: &str,
        args: &Value,
    ) -> Result<Value> {
        let mut value = self.run_project(name, args)?;
        let mut recorded = None;
        if let Some(peer) = peer
            && matches!(name, "save" | "create" | "move" | "read")
            && let Some(base) = value["base"].as_str()
        {
            let path = field(args, if name == "move" { "destination" } else { "path" })?;
            let project = field(args, "project")?;
            if name == "read" {
                if let Some(id) = self.read_receipt(peer, project, path, base)? {
                    value["receipt"] = Value::String(id);
                }
            } else {
                recorded =
                    self.record_receipt(peer, name, project, path, args["receipt"].as_str(), base)?;
            }
        }
        if matches!(name, "save" | "create" | "move")
            && let Err(error) = self.persist(self.sqlite_history.as_deref().unwrap())
        {
            self.discard_receipt(recorded);
            return Err(error);
        }
        Ok(value)
    }

    pub(super) fn owner_projects(&self) -> Vec<Listing> {
        let mut projects = Vec::new();
        for id in self.choices() {
            if let WorkspaceId::Project(root) = &id {
                let recent = self.parked.iter().any(|w| w.id == id && w.closed);
                projects.push(Listing {
                    id: project_id(root),
                    name: id.label(),
                    recent,
                    root: root.to_str().map(str::to_owned),
                });
            }
        }
        projects
    }

    #[cfg(test)]
    pub(super) fn run_project(&mut self, name: &str, args: &Value) -> Result<Value> {
        match name {
            "projects" => return Ok(to_value(self.owner_projects())?),
            "files" | "search" => return self.prepare_listing(name, args)?(),
            "save" => {
                let (guard, work) =
                    self.prepare_owner_save(untitled_workspace::Save::deserialize(args)?)?;
                return Ok(to_value(guard.commit(self, work()?)?)?);
            }
            "image" => {
                let request = Request::Image(File::deserialize(args)?);
                return Ok(self.prepare_image(request)?()?.into());
            }
            "paste_image" => {
                let request =
                    Request::PasteImage(untitled_workspace::PasteImage::deserialize(args)?);
                return Ok(self.prepare_image(request)?()?.into());
            }
            "read" if args["preview"] == true => {
                return Ok(to_value(self.prepare_preview(ReadRequest::deserialize(args)?)?()?)?);
            }
            "read" => {
                return Ok(to_value(self
                    .prepare_owner_read(ReadRequest::deserialize(args)?, None)?(
                )?)?);
            }
            "history" => {
                return Ok(to_value(
                    self.owner_history(untitled_workspace::History::deserialize(args)?)?,
                )?);
            }
            "create" | "move" => (),
            _ => return Err(Error::other("Unknown project tool")),
        }
        let root = self.document_root(field(args, "project")?)?;
        let file = File::deserialize(args)?;
        let movement = if name == "move" {
            Some((field(args, "destination")?, field(args, "base")?))
        } else {
            None
        };
        let result = self.with_owner_project(&root, |s| s.change_file(&root, &file, movement))?;
        Ok(to_value(result)?)
    }

    fn document_root(&mut self, project: &str) -> Result<PathBuf> {
        let root = self.owner_root(project)?;
        self.ensure_workspace_history()?;
        Ok(root)
    }

    fn ensure_workspace_history(&self) -> Result<&Path> {
        // Snapshotting history and checking file bindings need a first checkpoint.
        let db = self
            .sqlite_history
            .as_deref()
            .ok_or_else(|| Error::other("Missing SQLite history"))?;
        if !db.try_exists()? {
            self.persist(db)?;
        }
        Ok(db)
    }

    fn with_owner_project<T>(
        &mut self,
        root: &Path,
        run: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        // open_folder restores Recent tabs and their journals. Restore the owner's
        // workspace, split, and in-progress prompt even on a rejected request.
        let previous = self.workspace_id().clone();
        let prompt = self.project_prompt.take();
        let result = self.open_folder(root).and_then(|()| {
            let panes = self.panes;
            let result = run(self);
            self.panes = panes;
            result
        });
        self.switch_to_workspace(previous);
        self.project_prompt = prompt;
        result
    }

    #[cfg(test)]
    pub fn prepare_listing(
        &mut self,
        name: &str,
        args: &Value,
    ) -> Result<impl FnOnce() -> Result<Value> + Send + 'static + use<>> {
        let request = match name {
            "files" => Request::Files(Files::deserialize(args)?),
            "search" => Request::Search(Search::deserialize(args)?),
            _ => return Err(Error::other("Expected files or search")),
        };
        let job = self.prepare_peer_listing("", request)?;
        Ok(move || Ok(to_value(job()?)?))
    }

    pub(super) fn prepare_peer_listing(
        &mut self,
        peer: &str,
        request: Request,
    ) -> Result<impl FnOnce() -> Result<ListingResult> + Send + 'static + use<>> {
        let (project, query, mut offset, picker, folders, metadata) = match request {
            Request::Files(f) => (
                f.project.project,
                None,
                None,
                None,
                f.folders.unwrap_or_default(),
                f.metadata.unwrap_or_default(),
            ),
            Request::Search(s) if !s.query.is_empty() => {
                (s.project.project, Some(s.query), s.offset, s.picker, false, false)
            }
            _ => return Err(Error::other("Expected files or a nonempty search query")),
        };
        let root = self.owner_root(&project)?;
        // One picker per caller. Replacing its slot also stops the old worker.
        let mut cursor = None;
        let mut slot = None;
        let requested = offset.unwrap_or_default();
        if let (Some(query), Some(_)) = (&query, offset) {
            let next = SearchSlot::default();
            slot = Some(Arc::downgrade(&next));
            cursor = self
                .network
                .searches
                .insert(peer.into(), (picker.unwrap_or_default(), next))
                .and_then(|(_, slot)| Arc::into_inner(slot))
                .and_then(OnceLock::into_inner)
                .filter(|c| c.root == root && c.query == *query && c.offset == requested);
        }
        let mut files = BTreeMap::new();
        let mut dirty = BTreeMap::new();
        if cursor.is_none() {
            self.with_owner_project(&root, |s| {
                for tab in &s.tabs {
                    if let Some(id) = draft_id(tab) {
                        files.insert(id, Some(tab.buffer.snapshot()));
                    } else if tab.buffer.dirty && query.is_some() {
                        dirty.insert(tab.path.clone(), tab.buffer.snapshot());
                    }
                }
                Ok(())
            })?;
        }
        Ok(move || {
            let check = || {
                if slot.as_ref().is_some_and(|s| s.strong_count() == 0) {
                    return Err(Error::other("Search superseded"));
                }
                Ok(())
            };
            let (mut line, mut byte) = (0, 0);
            let resumed = cursor.is_some();
            if let Some(c) = cursor {
                if root.canonicalize()? != root {
                    return Err(Error::other("Project moved"));
                }
                files = c.files;
                line = c.line;
                byte = c.byte;
                offset = Some(0);
            } else {
                walk_project(&root, folders, check, |name, path| {
                    files.insert(name, dirty.remove(path));
                })?;
            }
            let Some(query) = query else {
                if metadata {
                    let metadata = listing_metadata(&root, files.keys());
                    return Ok(ListingResult::Tree(ExplorerTree {
                        paths: files.into_keys().collect(),
                        metadata,
                    }));
                }
                return Ok(ListingResult::Rows(files.into_keys().collect()));
            };
            let literal = offset.map(|_| Literal::new(&query)).transpose()?;
            let lower = query.to_lowercase();
            let mut page = RemotePage::default();
            let mut hits = Vec::new();
            while let Some((name, snapshot)) = files.pop_first() {
                check()?;
                let start_line = take(&mut line);
                let mut at = take(&mut byte);
                if resumed && !name.starts_with("draft:") && saved_file(&root, &name).is_err() {
                    continue;
                }
                let text = if let Some(text) = snapshot {
                    text
                } else {
                    let path = root.join(&name);
                    if !valid_file(&path) {
                        continue;
                    }
                    let Ok(contents) = fs::read_to_string(path) else {
                        continue;
                    };
                    Arc::new(contents)
                };
                if at == 0 && check_text(&text).is_err() {
                    continue;
                }
                for (i, raw) in text[at..].split_inclusive('\n').enumerate() {
                    if i % 256 == 0 {
                        check()?;
                    }
                    let line = start_line + i;
                    let byte = at;
                    at += raw.len();
                    let excerpt = raw.lines().next().unwrap();
                    if let (Some(literal), Some(skip)) = (&literal, &mut offset) {
                        let Some(range) = literal.find(excerpt) else { continue };
                        if *skip > 0 {
                            *skip -= 1;
                            continue;
                        }
                        if page.hits.len() == PAGE {
                            page.more = true;
                            if let Some(slot) = slot.as_ref().and_then(Weak::upgrade) {
                                files.insert(name, Some(text.clone()));
                                let _ = slot.set(SearchCursor {
                                    root,
                                    query,
                                    offset: requested + PAGE,
                                    files,
                                    line,
                                    byte,
                                });
                            }
                            return Ok(ListingResult::Page(page));
                        }
                        let hit = Hit::matched(Path::new(&name).into(), line, excerpt, range);
                        let (preview, focus) = search_preview(&text, byte, &hit.snippet);
                        page.hits.push(RemoteHit {
                            path: name.clone(),
                            line,
                            column: hit.column,
                            snippet: hit.snippet,
                            highlight: hit.highlight,
                            preview,
                            focus,
                        });
                    } else if excerpt.to_lowercase().contains(&lower) {
                        hits.push(format!(
                            "{name}:{}:{}",
                            line + 1,
                            excerpt.trim().chars().take(240).collect::<String>()
                        ));
                        if hits.len() == 200 {
                            return Ok(ListingResult::Rows(hits));
                        }
                    }
                }
            }
            Ok(if offset.is_some() { ListingResult::Page(page) } else { ListingResult::Rows(hits) })
        })
    }

    fn select_owner_document(&mut self, root: &Path, name: &str) -> Result<()> {
        if let Some(index) = self.tabs.iter().position(|e| draft_id(e).as_deref() == Some(name)) {
            self.panes.select(index);
        } else {
            let path = saved_file(root, name)?;
            self.add(Some(path))?;
            self.active().sync_with_disk(false)?;
        }
        Ok(())
    }

    // Never let a supplied UUID attach to Scratch, an archived document, a
    // different project, or a draft already promoted to a file.
    fn new_draft_id(&self, name: &str, expected: &str) -> Result<Uuid> {
        let id = name
            .strip_prefix("draft:")
            .and_then(|s| s.strip_suffix(".md"))
            .and_then(|s| Uuid::parse_str(s).ok())
            .filter(|id| !id.is_nil() && name == format!("draft:{id}.md"))
            .ok_or_else(|| Error::other("Invalid project draft"))?;
        let db = self.sqlite_history.as_deref().unwrap();
        let key = id.to_string();
        if !expected.is_empty()
            || self.all_tabs().any(|e| e.persistent_document_id() == Some(&key))
            || Document::exists(db, &key)?
        {
            return Err(Error::other("Project draft unavailable"));
        }
        Ok(id)
    }

    fn draft_index(&self, source: &DraftBase, history: &History) -> Result<Option<usize>> {
        let name = source.path.as_str();
        let Some(index) = self.tabs.iter().position(|e| draft_id(e).as_deref() == Some(name))
        else {
            return Ok(None);
        };
        let e = &self.tabs[index];
        if source.base != base(e, name) {
            // An acknowledgement can be lost, or a save can overtake it. Only
            // accept a retry that includes the owner's current immutable edit.
            let known = e
                .buffer
                .undo
                .back()
                .is_some_and(|r| history.node_ids().any(|id| id == r.uuid));
            if !known || !e.buffer.redo.is_empty() {
                return Err(Error::other("Stale project draft"));
            }
        }
        Ok(Some(index))
    }

    fn sync_draft(
        &mut self,
        source: &DraftBase,
        history: History,
        text: &str,
    ) -> Result<HistoryAck> {
        let name = source.path.as_str();
        check_text(text)?;
        let mut new = Editor::default();
        let existing = self.draft_index(source, &history)?;
        let editor = if let Some(index) = existing {
            &mut self.tabs[index]
        } else {
            let id = self.new_draft_id(name, &source.base)?;
            new.set_journal(Some(super::Journal::scratch(
                self.sqlite_history.as_deref().unwrap(),
                id,
            )));
            &mut new
        };
        let heads = editor.adopt_peer_history(history, text)?;
        let response = Draft { base: base(editor, name), heads };
        if existing.is_none() {
            self.add_recovered_tab(new);
        }
        Ok(response)
    }

    pub(super) fn owner_history(
        &mut self,
        args: untitled_workspace::History,
    ) -> Result<HistoryAck> {
        let root = self.document_root(&args.file.project.project)?;
        let history = args.history.inline()?;
        let source = DraftBase { path: args.file.path, base: args.base };
        let value = self.with_owner_project(&root, |s| {
            if let Some(text) = args.draft_text {
                return s.sync_draft(&source, history, &text);
            }
            let name = source.path.as_str();
            s.select_owner_document(&root, name)?;
            let editor = s.active();
            if source.base != base(editor, name) {
                return Err(Error::other("Stale project document"));
            }
            let (_, heads) = editor.retain_peer_history(history)?;
            Ok(HistoryAck::File(heads))
        })?;
        self.persist(self.sqlite_history.as_deref().unwrap())?;
        Ok(value)
    }

    pub(super) fn prepare_owner_read(
        &mut self,
        args: ReadRequest,
        peer: Option<&str>,
    ) -> Result<impl FnOnce() -> Result<Option<Snapshot<ReadResult>>> + Send + 'static + use<>>
    {
        let root = self.document_root(&args.project)?;
        self.with_owner_project(&root, |s| s.prepare_read(&root, args, peer))
    }

    fn prepare_read(
        &mut self,
        root: &Path,
        args: ReadRequest,
        peer: Option<&str>,
    ) -> Result<impl FnOnce() -> Result<Option<Snapshot<ReadResult>>> + Send + 'static + use<>>
    {
        let name = args.path.as_str();
        self.select_owner_document(root, name)?;
        let editor = self.active();
        check_text(editor.buffer.text())?;
        let current = base(editor, name);
        let skip = args
            .known
            .as_deref()
            .is_some_and(|known| known == current || editor.buffer.dirty || editor.disk_conflict);
        let text = editor.buffer.snapshot();
        let history = if skip || args.text_only == Some(true) {
            None
        } else {
            Some(editor.prepare_revision_snapshot(args.heads.unwrap_or_default())?)
        };
        let receipt = peer
            .map(|p| self.read_receipt(p, &args.project, name, &current))
            .transpose()?
            .flatten();
        let transfer = peer.map(|p| (self.network.pages.clone(), p.to_owned()));
        Ok(move || {
            if skip {
                return Ok(None);
            }
            let result = ReadResult {
                text,
                base: current,
                history: history.map(|h| h()).transpose()?,
                receipt,
            };
            if let Some((pages, peer)) = transfer
                && result.history.is_some()
            {
                return pages.snapshot(&peer, result).map(Some);
            }
            Ok(Some(Snapshot::Inline(result)))
        })
    }
}

#[cfg(test)]
mod tests {
    #[cfg(all(test, unix))]
    use std::os::unix::fs::symlink;

    #[cfg(test)]
    use untitled_workspace::Search;

    use super::*;
    use crate::{editor::Journal, test_support::temp_project};

    #[test]
    fn peer_read_freezes_history_before_the_next_edit() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let db = root.join("session.sqlite");
        let path = root.join("chapter.md");
        fs::write(&path, "base")?;
        let mut s = Session::open_locked(&db, vec![root.into(), path], |_| {})?;
        s.persist(&db)?;
        let mut args = json!({"project":project_id(root),"path":"chapter.md"});
        let full = s.serve_project("read", &args)?;
        args["heads"] = json!([full["history"]["current"]]);
        s.active().apply_format("before");
        let read = s.prepare_owner_read(ReadRequest::deserialize(&args)?, Some("peer"))?;
        s.active().apply_format("after");
        let result = json!(std::thread::spawn(read).join().unwrap()?);
        assert_eq!(result["text"], "before");
        assert_eq!(result["history"]["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(result["history"]["nodes"][0]["parent"], full["history"]["current"]);
        assert_eq!(s.active().buffer.text(), "after");
        Ok(())
    }

    #[test]
    fn picker_continues_the_same_snapshot_only_for_its_caller() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let mut session = Session::default();
        session.open_folder(root)?;
        let path = root.join("a.md");
        fs::write(&path, format!("{}猫末尾", "猫\r\n".repeat(PAGE)))?;
        fs::write(root.join("b.md"), "猫別紙")?;
        let mut args = json!({"project":project_id(root),"query":"猫","offset":0});
        let stale =
            session.prepare_peer_listing("a", Request::Search(Search::deserialize(&args)?))?;
        let first =
            session.prepare_peer_listing("a", Request::Search(Search::deserialize(&args)?))?;
        assert_eq!(stale().unwrap_err().to_string(), "Search superseded");
        let ListingResult::Page(first) = first()? else { panic!() };
        assert!(first.more);
        fs::write(path, "changed")?;
        fs::write(root.join(".ignore"), "b.md\n")?;
        args["offset"] = json!(PAGE);
        let other =
            session.prepare_peer_listing("b", Request::Search(Search::deserialize(&args)?))?();
        let ListingResult::Page(other) = other? else { panic!() };
        assert!(other.hits.is_empty());
        let next =
            session.prepare_peer_listing("a", Request::Search(Search::deserialize(&args)?))?()?;
        let ListingResult::Page(next) = next else { panic!() };
        assert_eq!(next.hits.len(), 1);
        assert_eq!(next.hits[0].line, PAGE);
        assert_eq!(next.hits[0].preview, format!("{}猫末尾", "猫\n".repeat(8)));
        assert!(!next.more);
        Ok(())
    }

    #[test]
    fn picker_clips_long_context_at_character_boundaries_and_keeps_the_match() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let mut session = Session::default();
        session.open_folder(root)?;
        let long = "犬".repeat(200);
        fs::write(root.join("a.md"), format!("{long}\r\n{long}猫\r\n\r\n末尾"))?;
        let page = session.serve_project(
            "search",
            &json!({"project":project_id(root),"query":"猫","offset":0}),
        )?;
        let hit = &page["hits"][0];
        assert_eq!(hit["focus"], 2);
        assert_eq!(hit["preview"], format!("{}\n{}猫\n\n末尾", "犬".repeat(170), "犬".repeat(16)));
        Ok(())
    }

    #[test]
    fn worker_search_uses_live_snapshots_but_walks_disk_after_dispatch() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let mut session = Session::default();
        session.open_folder(root)?;
        fs::write(root.join("a.md"), "disk")?;
        session.add(Some(root.join("a.md")))?;
        session.active().apply_format("match disk");
        session.new_scratch();
        session.active().replace(0, 0, "match draft");
        let draft = draft_id(session.active()).unwrap();
        let args = json!({"project":project_id(root),"query":"match"});
        let worker = session.prepare_listing("search", &args)?;
        session.active().replace(0, 0, "later ");
        fs::write(root.join("b.md"), "match late file")?;
        let results = std::thread::spawn(worker).join().unwrap()?;
        assert_eq!(
            results,
            json!([
                "a.md:1:match disk",
                "b.md:1:match late file",
                format!("{draft}:1:match draft")
            ])
        );
        Ok(())
    }

    #[test]
    fn recent_restores_project_drafts_without_exposing_private_scratch_or_moving_focus()
    -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        fs::create_dir(root.join("book"))?;
        fs::write(root.join("book/page.MD"), "title\nNeedle\n")?;
        let mut session =
            Session::open_locked(&root.join("session.sqlite"), vec![root.into()], |_| {})?;
        session.new_scratch();
        session.active().replace(0, 0, "project draft");
        session.close_folder()?;
        session.active().replace(0, 0, "private draft");
        let focus = session.active().buffer.document_id().clone();
        let projects = session.serve_project("projects", &json!({}))?;
        assert_eq!(projects.as_array().unwrap().len(), 1);
        assert_eq!(projects[0]["recent"], true);
        let mut args = json!({"project": projects[0]["id"]});
        let files = session.serve_project("files", &args)?;
        assert_eq!(files.as_array().unwrap().len(), 2);
        assert_eq!(files[0], "book/page.MD");
        args["query"] = json!("needle");
        assert_eq!(session.serve_project("search", &args)?, json!(["book/page.MD:2:Needle"]));
        let page = session.serve_project(
            "search",
            &json!({"project": projects[0]["id"], "query": "draft", "offset": 0}),
        )?;
        assert_eq!(page["hits"].as_array().unwrap().len(), 1);
        assert_eq!(page["hits"][0]["path"], files[1]);
        assert_eq!(page["hits"][0]["preview"], "project draft");
        args["path"] = files[1].clone();
        assert!(
            session
                .review_target(&untitled_workspace::File::deserialize(&args)?)
                .is_err()
        );
        let draft = session.serve_project("read", &args)?;
        assert_eq!(draft["text"], "project draft");
        assert!(draft.get("history").is_some());
        let mut scan = args.clone();
        scan["text_only"] = json!(true);
        assert_eq!(
            session.serve_project("read", &scan)?,
            json!({"text": draft["text"], "base": draft["base"]})
        );
        args["base"] = draft["base"].clone();
        args["text"] = json!("updated");
        session.serve_project("save", &args)?;
        assert_eq!(session.serve_project("read", &args)?["text"], "updated");
        assert_eq!(session.workspace_id(), &WorkspaceId::Scratch);
        assert!(session.active().buffer.document_id() == &focus);
        assert_eq!(session.active().buffer.text(), "private draft");
        Ok(())
    }

    #[test]
    fn saves_survive_restart_and_reject_conflicts_and_removal() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let db = root.join("session.sqlite");
        let path = root.join("page.md");
        let mut session = Session::open_locked(&db, vec![root.into()], |_| {})?;
        let mut args =
            json!({"project":project_id(root),"path":"page.md","text":"one\n","base":null});
        let first = session.serve_project("save", &args)?;
        assert!(session.serve_project("save", &args).is_err());
        assert_eq!(
            session.review_target(&untitled_workspace::File::deserialize(&args)?)?,
            (root.to_owned(), path.clone())
        );
        args["base"] = first["base"].clone();
        args["text"] = json!("two\n");
        args["history"] = first["history"].clone();
        assert!(session.serve_project("save", &args).is_err());
        assert_eq!(session.active().buffer.text(), "one\n");
        assert_eq!(fs::read_to_string(&path)?, "one\n");
        let mut peer = Editor::default();
        peer.set_journal(Some(Journal::new(&db)));
        peer.merge_revisions(first["history"].clone())?;
        peer.apply_format("two\n");
        args["history"] = peer.revision_snapshot()?;
        let heads = json!([args["history"]["current"]]);
        assert_eq!(session.serve_project("history", &args)?, heads);
        assert_eq!(session.serve_project("history", &args)?, heads);
        let retained = session.serve_project("read", &args)?;
        assert_eq!(retained["base"], first["base"]);
        assert_eq!(retained["text"], "one\n");
        assert_eq!(retained["history"]["nodes"], args["history"]["nodes"]);
        assert_eq!(fs::read_to_string(&path)?, "one\n");
        let second = session.serve_project("save", &args)?;
        assert_ne!(first["base"], second["base"]);
        assert_eq!(session.serve_project("save", &args)?["base"], second["base"]);
        let mut session = Session::open_locked(&db, vec![], |_| {})?;
        assert_eq!(session.serve_project("read", &args)?["base"], second["base"]);
        args.as_object_mut().unwrap().remove("history");
        args["text"] = json!("three\n");
        assert!(session.serve_project("save", &args).is_err());
        args["base"] = second["base"].clone();
        fs::write(&path, "external\n")?;
        assert!(session.serve_project("save", &args).is_err());
        session.active().apply_format("unsaved external\n");
        let live = session.serve_project("read", &args)?;
        assert_eq!(live["text"], "unsaved external\n");
        args["base"] = live["base"].clone();
        assert!(session.serve_project("save", &args).is_err());
        assert!(
            session
                .review_target(&untitled_workspace::File::deserialize(&args)?)
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path)?, "external\n");
        fs::remove_file(&path)?;
        assert!(session.serve_project("save", &args).is_err());
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn explorer_preview_reads_only_a_saved_prefix_without_opening_a_tab() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        fs::write(root.join("note.md"), "x".repeat(9000))?;
        let mut session = Session::open_locked(&root.join("db"), vec![root.into()], |_| {})?;
        let count = session.tabs.len();
        let args = json!({"project":project_id(root),"path":"note.md","preview":true});
        assert_eq!(session.serve_project("read", &args)?, json!({"text":"x".repeat(8192)}));
        assert_eq!(session.tabs.len(), count);
        Ok(())
    }

    #[test]
    fn only_visible_local_markdown_is_addressable() -> Result<()> {
        let dir = temp_project()?;
        let root = dir.path();
        let outside = temp_project()?;
        fs::write(root.join(".gitignore"), "ignored*.md\n")?;
        fs::write(root.join("ignored.md"), "no")?;
        fs::write(outside.path().join("private.md"), "private")?;
        #[cfg(unix)]
        {
            symlink(outside.path(), root.join("link"))?;
            symlink(outside.path().join("private.md"), root.join("link.md"))?;
        }
        let mut session =
            Session::open_locked(&root.join("session.sqlite"), vec![root.into()], |_| {})?;
        assert!(
            session
                .serve_project("files", &json!({"project":outside.path()}))
                .is_err()
        );
        let mut args = json!({"project":project_id(root),"base":null,"text":"overwrite"});
        assert_eq!(session.serve_project("files", &args)?, json!([]));
        for name in [
            "ignored.md",
            "ignored-new.md",
            "../escape.md",
            "/abs.md",
            "a\\b.md",
            ".hidden.md",
            "other.txt",
            "bad//file.md",
            #[cfg(unix)]
            "link.md",
            #[cfg(unix)]
            "link/private.md",
            #[cfg(unix)]
            "link/new.md",
        ] {
            args["path"] = json!(name);
            assert!(session.serve_project("read", &args).is_err(), "{name}");
            assert!(
                session.prepare_preview(ReadRequest::deserialize(&args)?)?().is_err(),
                "{name}"
            );
            assert!(session.serve_project("save", &args).is_err(), "{name}");
            assert!(
                session
                    .review_target(&untitled_workspace::File::deserialize(&args)?)
                    .is_err(),
                "{name}"
            );
        }
        assert_eq!(fs::read_to_string(outside.path().join("private.md"))?, "private");
        assert!(!outside.path().join("new.md").exists());
        Ok(())
    }
}
