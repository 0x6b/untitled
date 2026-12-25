//! Session checkpoints and persistent revision history.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    io::{Error, Result},
    path::{Path, PathBuf},
    slice::from_mut,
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
#[cfg(test)]
use untitled_sync::path_to;
use untitled_workspace::local_document;
use uuid::Uuid;

use super::{
    Buffer, Editor, HistoryDirection, Mode, Revision, Revisions, TextVersion,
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
    generation: u64,
    view: Arc<CheckpointView>,
    position: TabPosition,
    committed: Arc<AtomicBool>,
}

pub(super) struct Journal {
    database: PathBuf,
    document: String,
    disk: i64,
    disk_undo_len: usize,
    prepared: RefCell<Option<PreparedTab>>,
    pending_blobs: Arc<Mutex<Vec<Arc<store::SavedBlob>>>>,
}
impl Journal {
    // A speculative save must not mutate the live branch queues or capture
    // PreparedTab's UI-only identity. The SQLite watermark remains shared.
    pub(super) fn save_snapshot(&self) -> impl FnOnce() -> Self + Send + 'static + use<> {
        let database = self.database.clone();
        let document = self.document.clone();
        let disk = self.disk;
        let disk_undo_len = self.disk_undo_len;
        let pending_blobs = self.pending_blobs.lock().unwrap().clone();
        move || Self {
            database,
            document,
            disk,
            disk_undo_len,
            prepared: RefCell::default(),
            pending_blobs: Arc::new(Mutex::new(pending_blobs)),
        }
    }

    pub(super) fn new(database: &Path) -> Self {
        Self {
            database: database.to_owned(),
            document: Uuid::new_v4().to_string(),
            disk: 0,
            disk_undo_len: 0,
            prepared: RefCell::default(),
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

    pub(super) fn fork(&self, buffer: &Buffer) -> Result<(Self, Revisions)> {
        // The command checkpoints the source first, including branches outside live Undo.
        let mut revisions = store::revisions(&self.database, &self.document)?;
        for revision in buffer.undo.iter().chain(&buffer.redo) {
            revisions.remove(&revision.ids.0);
        }
        let state = buffer.revisions.as_ref().unwrap();
        Ok((
            Self::new(&self.database),
            Revisions {
                current: state.current,
                last: state.last,
                discarded: Arc::new(Mutex::new(revisions.into_values().collect())),
                ..Default::default()
            },
        ))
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
        let state = buffer.revisions.as_ref().unwrap();
        let discarded = state.discarded.lock().unwrap();
        let mut live = Vec::with_capacity(discarded.len() + buffer.undo.len() + buffer.redo.len());
        live.extend_from_slice(&discarded);
        let saved = state.saved.load(Relaxed);
        drop(discarded);
        live.extend(buffer.undo.iter().chain(&buffer.redo).cloned());
        let database = self.database.clone();
        let document = self.document.clone();
        move || {
            let graph = live.into_iter().map(|r| (r.ids.0, r)).collect();
            store::complete_revisions(&database, &document, saved, graph)
        }
    }
}

impl Editor {
    pub(super) fn set_journal(&mut self, journal: Option<Journal>) {
        self.buffer.revisions = journal.as_ref().map(|_| Revisions::default());
        self.journal = journal;
    }

    pub fn persistent_document_id(&self) -> Option<&str> {
        document_id(self)
    }

    pub fn current_revision(&self) -> Option<i64> {
        self.buffer.revisions.as_ref().map(|journal| journal.current)
    }

    pub(super) fn mark_disk_revision(&mut self) {
        if (!self.path.as_os_str().is_empty() || self.context.remote.is_some())
            && let Some(journal) = &mut self.journal
        {
            // A write to the source file seals its revision; a SQLite checkpoint does not.
            self.interaction.finish_group();
            journal.disk = self.buffer.revisions.as_ref().unwrap().current;
            journal.disk_undo_len = self.buffer.undo.len();
            journal.prepared.get_mut().take();
        }
    }

    // A new disk baseline is a snapshot off the empty root, outside live Undo.
    pub(super) fn start_disk_history(&mut self, journal: Journal, mut revisions: Revisions) {
        let baseline = self.buffer.baseline.clone();
        revisions.current = 0;
        self.journal = Some(journal);
        self.buffer = Buffer::with_revisions(revisions);
        if let Some(text) = &baseline {
            self.replace_with_origin(0, 0, text, None);
        }
        for revision in self.buffer.undo.drain(..) {
            self.buffer.revisions.as_mut().unwrap().retain(revision);
        }
        self.buffer.history_bytes = 0;
        self.buffer.baseline = baseline.map(|_| self.buffer.snapshot());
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
            && editor.buffer.text().is_empty()
            && let Some(journal) = &editor.journal
            && editor.buffer.revisions.as_ref().unwrap().last == 0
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
            let r = b.revisions.as_ref().unwrap();
            let mut prepared = j.prepared.borrow_mut();
            if !closed
                && let Some(previous) = prepared.as_ref()
                && previous.committed.load(Relaxed)
                && &previous.version == b.text_version()
                && previous.generation == r.generation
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
                version: b.text_version().clone(),
                generation: r.generation,
                view: state.view.clone(),
                position: state.position.clone(),
                committed: committed.clone(),
            });
            let discarded = r.discarded.lock().unwrap();
            let saved = r.saved.load(Relaxed);
            if let Some(through) = discarded.iter().map(|r| r.ids.0).max() {
                archived.push((r.discarded.clone(), through));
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
                current: r.current,
                disk: j.disk,
                disk_undo_len: j.disk_undo_len,
                last: r.last,
                watermark: r.saved.clone(),
                active_tip: b.redo.front().map_or(r.current, |r| r.ids.0),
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
        editor.buffer.baseline = Some(editor.buffer.snapshot());
    }
    Ok(editor)
}

fn restore_editor(doc: Document, graph: Graph, database: &Path) -> Result<Editor> {
    let mut e = decode_editor(&doc.state)?;
    e.attach_history(doc, graph, database)?;
    Ok(e)
}

impl Editor {
    fn attach_history(&mut self, doc: Document, mut graph: Graph, database: &Path) -> Result<()> {
        // Preserve the live memory cap; the database still holds older steps.
        let mut undo = VecDeque::with_capacity(graph.len().min(doc.undo_len.max(0) as usize));
        let mut head = doc.current;
        for _ in 0..doc.undo_len {
            let revision = graph.remove(&head).ok_or_else(invalid_graph)?;
            head = revision.ids.1;
            undo.push_front(revision);
        }
        let mut redo = VecDeque::new();
        let mut tip = doc.active_tip;
        while tip != doc.current {
            let revision = graph.remove(&tip).ok_or_else(invalid_graph)?;
            tip = revision.ids.1;
            redo.push_back(revision);
        }
        self.buffer.undo = undo;
        self.buffer.redo = redo;
        // Reopening an archived tab must clear its closed flag even without edits.
        let prepared = (!doc.closed).then(|| {
            let state = CheckpointKind::Sqlite.capture(self);
            PreparedTab {
                version: self.buffer.text_version().clone(),
                generation: 0,
                view: state.view,
                position: state.position,
                committed: Arc::new(AtomicBool::new(true)),
            }
        });
        self.buffer.revisions = Some(Revisions {
            current: doc.current,
            last: doc.last,
            saved: Arc::new(AtomicI64::new(doc.last)),
            ..Default::default()
        });
        self.journal = Some(Journal {
            database: database.to_owned(),
            document: doc.id,
            disk: doc.disk,
            disk_undo_len: doc.disk_undo_len as usize,
            prepared: RefCell::new(prepared),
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
        previous.attach_history(doc, graph, path)?;
        let journal = previous.journal.take().unwrap();
        if same_disk {
            editor.journal = Some(journal);
            editor.buffer.revisions = previous.buffer.revisions;
            editor.buffer.undo = previous.buffer.undo;
            if !editor.buffer.validate_history() {
                return Err(invalid_graph());
            }
            editor.buffer.normalize();
        } else {
            editor.start_disk_history(journal, previous.buffer.revisions.unwrap());
        }
        return Ok(editor);
    }
    editor.start_disk_history(Journal::new(path), Revisions::default());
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
    editor.journal.as_ref().map(|j| j.document.as_str())
}

/// Recover a closed tab out of band, without reopening or writing its source file.
pub(super) fn recover_document(path: &Path, id: &str) -> Result<Editor> {
    if !path.try_exists()? {
        return Err(Error::other("No SQLite history to recover"));
    }
    let (doc, mut graph) = store::document(path, id)?;
    if !doc.closed {
        return Err(Error::other("Document is not closed"));
    }
    let mut editor = decode_editor(&doc.state)?;
    if editor.path.as_os_str().is_empty() {
        // Scratch and detached GhostText start from the empty root. Use the
        // saved head: a newer revision number may belong to another branch.
        let steps = route(&graph, 0, doc.current)?;
        editor.buffer.restore_text(replay(&mut graph, &steps, String::new())?.into());
    }
    editor.attach_history(doc, graph, path)?;
    if !editor.buffer.validate_history() {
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

type Step = (i64, HistoryDirection);

fn route(graph: &Graph, mut current: i64, mut target: i64) -> Result<Vec<Step>> {
    let parent = |id| graph.get(&id).map(|r| r.ids.1).ok_or_else(invalid_graph);
    let mut steps = Vec::new();
    let mut redo = Vec::new();
    // SQLite validates parent < child, so the larger ID cannot be the common ancestor.
    while current != target {
        if current > target {
            steps.push((current, HistoryDirection::Undo));
            current = parent(current)?;
        } else {
            redo.push((target, HistoryDirection::Redo));
            target = parent(target)?;
        }
    }
    // Even a read of the checkpoint itself must reject a missing ancestor.
    while current != 0 {
        current = parent(current)?;
    }
    steps.extend(redo.into_iter().rev());
    Ok(steps)
}

fn replay(graph: &mut Graph, steps: &[Step], mut text: String) -> Result<String> {
    for &(id, direction) in steps {
        let revision = graph.get_mut(&id).ok_or_else(invalid_graph)?;
        text = Revision::replay(from_mut(revision), text, direction).ok_or_else(invalid_graph)?;
    }
    Ok(text)
}

/// Read a version and its comparison base (0 for an empty base) from one checkpoint.
pub(super) fn read(path: &Path, id: &str, parent: i64, target: i64) -> Result<(String, String)> {
    let (doc, mut graph) = store::document(path, id)?;
    let snapshot = decode_editor(&doc.state)?.buffer.snapshot();
    let text = Arc::unwrap_or_clone(snapshot);
    let after = route(&graph, doc.current, target)?;
    if parent == 0 {
        return Ok((String::new(), replay(&mut graph, &after, text)?));
    }
    // Grouped rows can span several revisions. Replay their common steps once,
    // splitting the text only where the two routes diverge.
    let before = route(&graph, doc.current, parent)?;
    let shared = before.iter().zip(&after).take_while(|(a, b)| a == b).count();
    let text = replay(&mut graph, &after[..shared], text)?;
    Ok((
        replay(&mut graph, &before[shared..], text.clone())?,
        replay(&mut graph, &after[shared..], text)?,
    ))
}

#[cfg(test)]
mod tests;
