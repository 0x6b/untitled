//! Session checkpoints and persistent revision history.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashSet, VecDeque},
    io::{Error, Result},
    mem::replace,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering::Relaxed},
    },
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::from_slice;
use sha1::{Digest, Sha1};
#[cfg(test)]
use untitled_store::inspection::closed_documents;
use untitled_store::{
    self as store, Checkpoint, Document, Graph, bound_document, has_binding, invalid_graph, load,
    save,
};
use untitled_sync::path_to;
use untitled_workspace::local_document;
use uuid::Uuid;

use super::{
    Buffer, Editor, HistoryDirection, InputState, InsertState, Mode, Revision, TextVersion,
    session::{CheckpointKind, CheckpointView, Session, TabPosition},
};

#[derive(Serialize, Deserialize)]
struct Workspace {
    #[serde(flatten)]
    session: Session<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    positions: BTreeMap<String, TabPosition>,
}

// Keep the version identity, not the text Arc: retaining the latter would force
// the next keystroke to copy the entire buffer.
struct PreparedTab {
    version: TextVersion,
    view: Arc<CheckpointView>,
    position: TabPosition,
    committed: Arc<AtomicBool>,
}

pub(super) struct Journal {
    database: PathBuf,
    document: String,
    pub(super) current: i64,
    // A published Insert group must not grow under an already shared UUID.
    pub(super) published: Cell<i64>,
    disk: i64,
    disk_undo_len: usize,
    pub(super) last: i64,
    saved: Arc<AtomicI64>,
    prepared: RefCell<Option<PreparedTab>>,
    discarded: Arc<Mutex<Vec<Revision>>>,
    pending_blobs: Arc<Mutex<Vec<Arc<store::SavedBlob>>>>,
}
impl Journal {
    // A speculative save must not mutate the live branch queues or capture
    // PreparedTab's UI-only identity. The SQLite watermark remains shared.
    pub(super) fn save_snapshot(&self) -> impl FnOnce() -> Self + Send + 'static + use<> {
        let database = self.database.clone();
        let document = self.document.clone();
        let current = self.current;
        let published = self.published.clone();
        let disk = self.disk;
        let disk_undo_len = self.disk_undo_len;
        let last = self.last;
        let saved = self.saved.clone();
        let discarded = self.discarded.lock().unwrap().clone();
        let pending_blobs = self.pending_blobs.lock().unwrap().clone();
        move || Self {
            database,
            document,
            current,
            published,
            disk,
            disk_undo_len,
            last,
            saved,
            prepared: RefCell::default(),
            discarded: Arc::new(Mutex::new(discarded)),
            pending_blobs: Arc::new(Mutex::new(pending_blobs)),
        }
    }

    pub(super) fn new(database: &Path) -> Self {
        Self {
            database: database.to_owned(),
            document: Uuid::new_v4().to_string(),
            current: 0,
            published: Cell::new(0),
            disk: 0,
            disk_undo_len: 0,
            last: 0,
            saved: Default::default(),
            prepared: RefCell::default(),
            discarded: Default::default(),
            pending_blobs: Default::default(),
        }
    }

    pub(super) fn record_write(&self, path: &Path, bytes: &[u8]) {
        let blob_id = Sha1::new()
            .chain_update(format!("blob {}\0", bytes.len()))
            .chain_update(bytes)
            .finalize()
            .into();
        self.pending_blobs.lock().unwrap().push(Arc::new(store::SavedBlob {
            revision: self.disk,
            path: path.to_owned(),
            saved_at: Timestamp::now().as_millisecond(),
            blob_id,
        }));
    }

    pub(super) fn check_new_path(&self, path: &Path) -> Result<()> {
        if self.database.try_exists()? && has_binding(&self.database, path)? {
            return Err(Error::other("File already has SQLite history; open it separately"));
        }
        Ok(())
    }

    pub(super) fn fork(&self, buffer: &Buffer) -> Result<Self> {
        // The command checkpoints the source first, including branches outside live Undo.
        let mut revisions = store::revisions(&self.database, &self.document)?;
        for revision in buffer.undo.iter().chain(&buffer.redo) {
            revisions.remove(&revision.ids.0);
        }
        Ok(Self {
            current: self.current,
            last: self.last,
            discarded: Arc::new(Mutex::new(revisions.into_values().collect())),
            ..Self::new(&self.database)
        })
    }

    pub(super) fn advance(&mut self) -> (i64, i64) {
        self.last += 1;
        (self.last, replace(&mut self.current, self.last))
    }

    pub(super) fn scratch(database: &Path, document: Uuid) -> Self {
        Self {
            document: document.to_string(),
            ..Self::new(database)
        }
    }

    pub(super) fn prepare_graph(
        &self,
        buffer: &Buffer,
    ) -> impl FnOnce() -> Result<Graph> + Send + 'static + use<> {
        // An autosave drains discarded only after committing. Read that queue
        // first so a concurrent commit cannot hide a branch from both reads.
        let mut live = self.discarded.lock().unwrap().clone();
        live.extend(buffer.undo.iter().chain(&buffer.redo).cloned());
        let saved = self.saved.load(Relaxed);
        let database = self.database.clone();
        let document = self.document.clone();
        move || {
            let mut graph = if saved == 0 {
                Graph::new()
            } else {
                let mut graph = store::revisions(&database, &document)?;
                // A later checkpoint might have landed while the job waited.
                graph.retain(|&id, _| id <= saved);
                graph
            };
            graph.extend(live.into_iter().map(|r| (r.ids.0, r)));
            Ok(graph)
        }
    }

    pub(super) fn replace_branch(&mut self, last: i64, inactive: Graph) {
        self.invalidate_checkpoint();
        self.last = last;
        let saved = self.saved.load(Relaxed);
        *self.discarded.lock().unwrap() =
            inactive.into_values().filter(|r| r.ids.0 >= saved).collect();
    }

    pub(super) fn import(&mut self, last: i64, archived: Vec<Revision>, redo: &VecDeque<Revision>) {
        self.invalidate_checkpoint();
        let mut discarded = self.discarded.lock().unwrap();
        // A branch received before a checkpoint can later become part of the
        // live stack. Save those revisions only once.
        if !discarded.is_empty() && redo.iter().any(|r| r.ids.0 <= self.last) {
            let live = redo.iter().map(|r| r.ids.0).collect::<HashSet<_>>();
            discarded.retain(|r| !live.contains(&r.ids.0));
        }
        self.last = last;
        discarded.extend(archived);
    }

    pub(super) fn invalidate_checkpoint(&mut self) {
        self.prepared.get_mut().take();
    }

    pub(super) fn retain(&mut self, revision: Revision) {
        self.invalidate_checkpoint();
        // The last checkpoint's newest group can still have grown in Insert mode.
        if revision.ids.0 >= self.saved.load(Relaxed) {
            self.discarded.lock().unwrap().push(revision);
        }
    }
}

impl Editor {
    pub fn persistent_document_id(&self) -> Option<&str> {
        document_id(self)
    }

    pub fn current_revision(&self) -> Option<i64> {
        self.buffer.journal.as_ref().map(|journal| journal.current)
    }

    pub(super) fn mark_disk_revision(&mut self) {
        if (!self.path.as_os_str().is_empty() || self.remote.is_some())
            && let Some(journal) = &mut self.buffer.journal
        {
            // A write to the source file seals its revision; a SQLite checkpoint does not.
            if let InputState::Insert(state @ InsertState::Grouped) = &mut self.input {
                *state = InsertState::Fresh;
            }
            journal.disk = journal.current;
            journal.disk_undo_len = self.buffer.undo.len();
            journal.invalidate_checkpoint();
        }
    }

    // A new disk baseline is a snapshot off the empty root, outside live Undo.
    pub(super) fn start_disk_history(&mut self, mut journal: Journal) {
        let baseline = self.buffer.baseline.clone();
        journal.current = 0;
        self.buffer = Buffer { journal: Some(journal), ..Default::default() };
        if let Some(text) = &baseline {
            self.replace_with_origin(0, 0, text, None);
        }
        for revision in self.buffer.undo.drain(..) {
            self.buffer.journal.as_mut().unwrap().retain(revision);
        }
        self.buffer.history_bytes = 0;
        self.buffer.baseline = baseline.map(|_| self.buffer.text.clone());
        self.buffer.dirty = false;
        self.buffer.spans = Default::default();
        self.mark_disk_revision();
        self.buffer.normalize();
    }
}

pub(super) fn is_database(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "sqlite")
}

#[derive(Clone, Copy)]
pub(super) enum ClosedTab<'a> {
    Archive(&'a Editor),
    Discard(&'a str),
}

impl<'a> ClosedTab<'a> {
    pub(super) fn new(editor: &'a Editor) -> Self {
        if editor.path.as_os_str().is_empty()
            && !editor.ghosttext_connected
            && editor.ghosttext_source.is_none()
            && editor.buffer.text.is_empty()
            && let Some(journal) = &editor.buffer.journal
            && journal.last == 0
            // If chat.sqlite is unavailable, keep the scratch rather than orphan a conversation.
            && matches!(store::chat::has_conversation(&journal.database, &journal.document), Ok(false))
        {
            Self::Discard(&journal.document)
        } else {
            Self::Archive(editor)
        }
    }
}

pub(super) fn save_session(
    session: &Session,
    path: &Path,
    closed: Option<ClosedTab<'_>>,
) -> Result<()> {
    prepare_session(session, path, closed)?()
}

pub(super) fn prepare_session(
    session: &Session,
    path: &Path,
    closed: Option<ClosedTab<'_>>,
) -> Result<impl FnOnce() -> Result<()> + Send + use<>> {
    if session.sqlite_history.as_deref() != Some(path) {
        return Err(Error::other("Checkpoint to the same SQLite path used by Session::restore"));
    }
    let (closed, discard) = match closed {
        Some(ClosedTab::Archive(editor)) => (Some(editor), None),
        Some(ClosedTab::Discard(id)) => (None, Some(id.to_owned())),
        None => (None, None),
    };
    let documents = session
        .all_tabs()
        .chain(closed)
        .map(|editor| {
            editor
                .buffer
                .journal
                .as_ref()
                .map(|journal| (editor, journal))
                .ok_or_else(|| Error::other("Tab has no SQLite revision history"))
        })
        .collect::<Result<Vec<_>>>()?;
    let count = documents.len() - usize::from(closed.is_some());
    let tabs = documents[..count].iter().map(|(_, j)| j.document.clone()).collect();
    let mut workspace = Workspace {
        session: session.with_tabs(tabs),
        positions: BTreeMap::new(),
    };
    for w in &mut workspace.session.parked {
        if !w.saved.is_empty() {
            w.tabs.clear();
        }
    }
    let committed = Arc::new(AtomicBool::new(false));
    let mut archived = Vec::new();
    let mut written = Vec::new();
    let documents = documents
        .into_iter()
        .enumerate()
        .filter_map(|(index, (e, j))| {
            let b = &e.buffer;
            let closed = index >= count;
            let state = CheckpointKind::Sqlite.capture(e);
            let mut prepared = j.prepared.borrow_mut();
            if !closed
                && let Some(previous) = prepared.as_ref()
                && previous.committed.load(Relaxed)
                && previous.version == b.text_version
                && previous.view == state.view
            {
                // Compare with the position in the document, not the last workspace.
                // Moving back to that position removes the override automatically.
                if previous.position != state.position {
                    workspace.positions.insert(j.document.clone(), state.position);
                }
                return None;
            }
            // An in-flight document may still fail or be superseded by this save.
            *prepared = (!closed).then(|| PreparedTab {
                version: b.text_version.clone(),
                view: state.view.clone(),
                position: state.position.clone(),
                committed: committed.clone(),
            });
            let discarded = j.discarded.lock().unwrap();
            let saved = j.saved.load(Relaxed);
            if let Some(through) = discarded.iter().map(|r| r.ids.0).max() {
                archived.push((j.discarded.clone(), through));
            }
            let saved_blobs = j.pending_blobs.lock().unwrap().clone();
            if let Some(last) = saved_blobs.last() {
                written.push((j.pending_blobs.clone(), last.clone()));
            }
            let revisions = b
                .undo
                .iter()
                .chain(&b.redo)
                .chain(discarded.iter())
                .filter(|r| r.ids.0 >= saved)
                .cloned()
                .collect::<Vec<_>>();
            Some(Checkpoint {
                document: j.document.clone(),
                current: j.current,
                disk: j.disk,
                disk_undo_len: j.disk_undo_len,
                last: j.last,
                watermark: j.saved.clone(),
                active_tip: b.redo.front().map_or(j.current, |r| r.ids.0),
                undo_len: b.undo.len(),
                closed,
                path: e.path.clone(),
                state,
                revisions,
                saved_blobs,
            })
        })
        .collect::<Vec<_>>();
    let path = path.to_owned();
    let (sequence, writer) = &session.sqlite_writer;
    let ticket = sequence.get() + 1;
    sequence.set(ticket);
    let writer = writer.clone();
    // The ticket identifies this one immutable snapshot. Keep native paths,
    // shared text and commit watermarks in the worker rather than copying them into JSON.
    let checkpoint = move || -> Result<()> {
        let mut latest = writer
            .lock()
            .map_err(|_| Error::other("SQLite checkpoint worker stopped"))?;
        if ticket <= *latest {
            return Ok(());
        }
        // A late autosave must not overwrite a newer close, quit, or save-as checkpoint.
        *latest = ticket;
        save(&path, &workspace, documents, discard)?;
        // Discarded revisions are sealed, including the full initial file. The
        // newest live group may still grow and be discarded during this write.
        for (discarded, through) in archived {
            discarded.lock().unwrap().retain(|r| r.ids.0 > through);
        }
        // Saves can revisit older revisions. Drain only this snapshot's prefix,
        // unless an overlapping checkpoint already committed it.
        for (pending, last) in written {
            let mut pending = pending.lock().unwrap();
            if let Some(end) = pending.iter().position(|entry| Arc::ptr_eq(entry, &last)) {
                pending.drain(..=end);
            }
        }
        committed.store(true, Relaxed);
        Ok(())
    };
    Ok(move || {
        let args = untitled_workspace::LocalHistory::Checkpoint { ticket };
        local_document("history", args, |input| {
            if !matches!(input, untitled_workspace::Request::LocalHistory(untitled_workspace::LocalHistory::Checkpoint { ticket: id }) if id == ticket)
            {
                return Err(Error::other("Wrong checkpoint ticket"));
            }
            checkpoint()?;
            Ok(true)
        })?;
        Ok(())
    })
}

pub(super) fn decode_editor(state: &[u8]) -> Result<Editor> {
    #[derive(Deserialize)]
    struct StoredEditor {
        #[serde(default)]
        baseline_is_text: bool,
        #[serde(flatten)]
        editor: Editor,
    }
    let StoredEditor { baseline_is_text, mut editor } = from_slice(state)?;
    if baseline_is_text {
        // A disconnected GhostText tab can share its browser baseline without a file path.
        if editor.buffer.baseline.is_some() {
            return Err(invalid_graph());
        }
        editor.buffer.baseline = Some(editor.buffer.text.clone());
    }
    Ok(editor)
}

fn restore_editor(doc: Document, graph: &Graph, database: &Path) -> Result<Editor> {
    let mut e = decode_editor(&doc.state)?;
    e.attach_history(doc, graph, database)?;
    Ok(e)
}

impl Editor {
    fn attach_history(&mut self, doc: Document, graph: &Graph, database: &Path) -> Result<()> {
        // Preserve the live memory cap; the database still holds older steps.
        let mut undo = VecDeque::new();
        let mut head = doc.current;
        for _ in 0..doc.undo_len {
            let revision = graph.get(&head).ok_or_else(invalid_graph)?;
            undo.push_front(revision.clone());
            head = revision.ids.1;
        }
        self.buffer.undo = undo;
        self.buffer.redo = path_to(graph, doc.active_tip, doc.current)?;
        // Reopening an archived tab must clear its closed flag even without edits.
        let prepared = (!doc.closed).then(|| {
            let state = CheckpointKind::Sqlite.capture(self);
            PreparedTab {
                version: self.buffer.text_version.clone(),
                view: state.view,
                position: state.position,
                committed: Arc::new(AtomicBool::new(true)),
            }
        });
        self.buffer.journal = Some(Journal {
            database: database.to_owned(),
            document: doc.id,
            current: doc.current,
            published: Cell::new(0),
            disk: doc.disk,
            disk_undo_len: doc.disk_undo_len as usize,
            last: doc.last,
            saved: Arc::new(AtomicI64::new(doc.last)),
            prepared: RefCell::new(prepared),
            discarded: Default::default(),
            pending_blobs: Default::default(),
        });
        Ok(())
    }
}

pub(super) fn reopen_file(path: &Path, mut editor: Editor) -> Result<Editor> {
    if path.try_exists()?
        && let Some((mut doc, graph)) = bound_document(path, &editor.path)?
    {
        let mut previous = decode_editor(&doc.state)?;
        let same_disk = previous.buffer.baseline == editor.buffer.baseline;
        doc.current = doc.disk;
        doc.active_tip = doc.disk;
        doc.undo_len = if same_disk { doc.disk_undo_len } else { 0 };
        previous.attach_history(doc, &graph, path)?;
        let journal = previous.buffer.journal.take().unwrap();
        if same_disk {
            editor.buffer.journal = Some(journal);
            editor.buffer.undo = previous.buffer.undo;
            if !editor.validate_history() {
                return Err(invalid_graph());
            }
            editor.buffer.normalize();
        } else {
            editor.start_disk_history(journal);
        }
        return Ok(editor);
    }
    editor.start_disk_history(Journal::new(path));
    Ok(editor)
}

pub(super) fn load_recent(path: &Path, ids: Vec<String>) -> Result<Vec<Editor>> {
    // Use the live session's tab list, not the last autosave's. As on startup,
    // read only the active undo branches, in one consistent transaction.
    load(path, |_: &mut IgnoredAny| ids, restore_editor)?
        .map(|(_, editors)| editors)
        .ok_or_else(|| Error::other("Missing project checkpoint"))
}

pub(super) fn logout(path: &Path) -> Result<()> {
    if path.try_exists()? {
        store::logout(path, |w: &mut Workspace| w.session.detach_identity())?;
    }
    Ok(())
}

pub(super) fn load_session(path: &Path) -> Result<Session> {
    let loaded =
        load(path, |w: &mut Workspace| w.session.all_tabs().cloned().collect(), restore_editor)?;
    let mut session = loaded.map_or_else(Session::default, |(mut w, mut editors)| {
        for editor in &mut editors {
            if let Some(position) = w.positions.remove(document_id(editor).unwrap()) {
                position.restore(editor);
            }
        }
        w.session.with_tabs(editors)
    });
    session.sqlite_history = Some(path.to_owned());
    Ok(session)
}

/// The document identity persists across checkpoints and explicit scratch recovery.
pub(super) fn document_id(editor: &Editor) -> Option<&str> {
    editor.buffer.journal.as_ref().map(|j| j.document.as_str())
}

/// Recover a closed tab out of band, without reopening or writing its source file.
pub(super) fn recover_document(path: &Path, id: &str) -> Result<Editor> {
    if !path.try_exists()? {
        return Err(Error::other("No SQLite history to recover"));
    }
    let (doc, graph) = store::document(path, id)?;
    if !doc.closed {
        return Err(Error::other("Document is not closed"));
    }
    let current = doc.current;
    let mut editor = restore_editor(doc, &graph, path)?;
    if editor.path.as_os_str().is_empty() {
        // Scratch and detached GhostText start from the empty root. Use the
        // saved head: a newer revision number may belong to another branch.
        let mut redo = path_to(&graph, current, 0)?;
        editor.buffer.text =
            Revision::replay(redo.make_contiguous(), String::new(), HistoryDirection::Redo)
                .ok_or_else(invalid_graph)?
                .into();
    }
    if !editor.validate_history() {
        return Err(invalid_graph());
    }
    editor.set_mode(Mode::Normal);
    editor.buffer.normalize();
    Ok(editor)
}

/// List revision IDs and parent IDs for manual inspection (root is 0).
#[cfg(test)]
fn revision_parents(path: &Path, document: &str) -> Result<Vec<(i64, i64)>> {
    Ok(store::revisions(path, document)?
        .into_values()
        .map(|r| r.ids)
        .collect())
}

/// Read the text of an archived revision without changing ordinary Redo.
pub fn read(path: &Path, id: &str, target: i64) -> Result<String> {
    let (doc, graph) = store::document(path, id)?;
    let editor = decode_editor(&doc.state)?;
    let mut undo = path_to(&graph, doc.current, 0)?;
    let mut redo = path_to(&graph, target, 0)?;
    // Drop the shared tail; walk only back to the common ancestor.
    while undo.back().zip(redo.back()).is_some_and(|(a, b)| a.ids == b.ids) {
        undo.pop_back();
        redo.pop_back();
    }
    let undo = undo.make_contiguous();
    undo.reverse();
    let ancestor =
        Revision::replay(undo, editor.buffer.text.as_str().to_owned(), HistoryDirection::Undo)
            .ok_or_else(invalid_graph)?;
    Revision::replay(redo.make_contiguous(), ancestor, HistoryDirection::Redo)
        .ok_or_else(invalid_graph)
}

#[cfg(test)]
mod tests;
