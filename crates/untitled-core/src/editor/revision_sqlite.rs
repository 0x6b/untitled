//! Session checkpoints and persistent revision history.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    fs,
    future::Future,
    io::{Error, Result},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering::Relaxed},
    },
};

use toasty::{Db, Executor, Model, models};
use toasty_driver_sqlite::Sqlite;

use super::{
    Editor, HistoryDirection, Mode, Revision,
    session::{CheckpointTab, Session},
};

pub(super) struct Journal {
    database: PathBuf,
    document: String,
    pub(super) current: i64,
    disk: i64,
    disk_undo_len: usize,
    last: i64,
    saved: Arc<AtomicI64>,
    discarded: RefCell<Vec<Revision>>,
}
impl Journal {
    pub(super) fn new(database: &Path) -> Self {
        Self {
            database: database.to_owned(),
            document: uuid::Uuid::new_v4().to_string(),
            current: 0,
            disk: 0,
            disk_undo_len: 0,
            last: 0,
            saved: Default::default(),
            discarded: RefCell::default(),
        }
    }

    pub(super) fn check_new_path(&self, path: &Path) -> Result<()> {
        if self.database.try_exists()? {
            run(async {
                let mut db = connect(&self.database).await?;
                if file_binding(&mut db, path).await?.is_some() {
                    return Err(Error::other(
                        "File already has SQLite history; open it separately",
                    ));
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub(super) fn fork(&self, buffer: &super::Buffer) -> Result<Self> {
        // The command checkpoints the source first, including branches outside live Undo.
        let mut revisions = run(async {
            let mut db = connect(&self.database).await?;
            graph(&mut db, &self.document).await
        })?;
        for revision in buffer.undo.iter().chain(&buffer.redo) {
            revisions.remove(&revision.ids.0);
        }
        Ok(Self {
            current: self.current,
            last: self.last,
            discarded: RefCell::new(revisions.into_values().collect()),
            ..Self::new(&self.database)
        })
    }

    pub(super) fn advance(&mut self) -> (i64, i64) {
        self.last += 1;
        (self.last, std::mem::replace(&mut self.current, self.last))
    }

    pub(super) fn retain(&mut self, revision: Revision) {
        // The last checkpoint's newest group can still have grown in Insert mode.
        if revision.ids.0 >= self.saved.load(Relaxed) {
            self.discarded.get_mut().push(revision);
        }
    }
}

impl Editor {
    pub fn persistent_document_id(&self) -> Option<&str> {
        document_id(self)
    }

    pub(super) fn mark_disk_revision(&mut self) {
        if !self.path.as_os_str().is_empty()
            && let Some(journal) = &mut self.buffer.journal
        {
            // A write to the source file seals its revision; a SQLite checkpoint does not.
            if let super::InputState::Insert(state @ super::InsertState::Grouped) = &mut self.input
            {
                *state = super::InsertState::Fresh;
            }
            journal.disk = journal.current;
            journal.disk_undo_len = self.buffer.undo.len();
        }
    }

    // A new disk baseline is a snapshot off the empty root, outside live Undo.
    pub(super) fn start_disk_history(&mut self, mut journal: Journal) {
        let baseline = self.buffer.baseline.clone();
        journal.current = 0;
        self.buffer = super::Buffer {
            journal: Some(journal),
            ..Default::default()
        };
        if let Some(text) = &baseline {
            self.replace_with_origin(0, 0, text, None);
        }
        for revision in self.buffer.undo.drain(..) {
            self.buffer.journal.as_mut().unwrap().retain(revision);
        }
        self.buffer.history_bytes = 0;
        self.buffer.baseline = baseline;
        self.buffer.dirty = false;
        self.buffer.spans = Default::default();
        self.mark_disk_revision();
        self.buffer.normalize();
    }
}

#[derive(Model)]
struct Workspace {
    #[key]
    id: i64,
    state: Vec<u8>,
    created_at: i64,
    updated_at: i64,
}

#[derive(Model)]
struct Document {
    #[key]
    id: String,
    current: i64,
    active_tip: i64,
    undo_len: i64,
    disk: i64,
    disk_undo_len: i64,
    last: i64,
    closed: bool,
    state: Vec<u8>,
    created_at: i64,
    updated_at: i64,
}

#[derive(Model)]
struct FileBinding {
    #[key]
    path: String,
    document: String,
    created_at: i64,
    updated_at: i64,
}

async fn file_binding(db: &mut dyn Executor, path: &Path) -> Result<Option<FileBinding>> {
    FileBinding::filter_by_path(serde_json::to_string(path)?)
        .first()
        .exec(db)
        .await
        .map_err(Error::other)
}

#[derive(Model)]
#[key(partition = document, local = id)]
struct Node {
    document: String,
    id: i64,
    parent: i64,
    delta: Vec<u8>,
    created_at: i64,
    updated_at: i64,
}

pub(super) fn is_database(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "sqlite")
}

fn run<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(future)
}

async fn connect(path: &Path) -> Result<Db> {
    if !path.try_exists()? {
        return Err(Error::new(std::io::ErrorKind::NotFound, "Session database is missing"));
    }
    open_database(path).await
}

async fn open_database(path: &Path) -> Result<Db> {
    Db::builder()
        .models(models!(Workspace, Document, Node, FileBinding))
        .build(Sqlite::open(path))
        .await
        .map_err(Error::other)
}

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
        return Err(Error::other(
            "Checkpoint to the same SQLite path used by Session::restore",
        ));
    }
    let (closed, discard) = match closed {
        Some(ClosedTab::Archive(editor)) => (Some(editor), None),
        Some(ClosedTab::Discard(id)) => (None, Some(id.to_owned())),
        None => (None, None),
    };
    let documents = session
        .tabs
        .iter()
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
    let tabs = documents[..session.tabs.len()]
        .iter()
        .map(|(_, j)| j.document.clone())
        .collect();
    let workspace = session.with_tabs(tabs);
    let documents = documents
        .into_iter()
        .enumerate()
        .map(|(index, (e, j))| {
            let b = &e.buffer;
            let mut discarded = j.discarded.borrow_mut();
            let saved = j.saved.load(Relaxed);
            discarded.retain(|r| r.ids.0 >= saved);
            let revisions = b
                .undo
                .iter()
                .chain(&b.redo)
                .chain(discarded.iter())
                .filter(|r| r.ids.0 >= saved)
                .cloned()
                .collect::<Vec<_>>();
            (
                j.document.clone(),
                j.current,
                j.disk,
                j.disk_undo_len,
                j.last,
                j.saved.clone(),
                b.redo.front().map_or(j.current, |r| r.ids.0),
                b.undo.len(),
                index >= session.tabs.len(),
                e.path.clone(),
                CheckpointTab::capture(e, false),
                revisions,
            )
        })
        .collect::<Vec<_>>();
    let path = path.to_owned();
    let (sequence, writer) = &session.sqlite_writer;
    let ticket = sequence.get() + 1;
    sequence.set(ticket);
    let writer = writer.clone();
    Ok(move || {
        let mut latest = writer
            .lock()
            .map_err(|_| Error::other("SQLite checkpoint worker stopped"))?;
        if ticket <= *latest {
            return Ok(());
        }
        // A late autosave must not overwrite a newer close, quit, or save-as checkpoint.
        *latest = ticket;
        run(async {
            let mut db = connect(&path).await?;
            let mut tx = db.transaction().await.map_err(Error::other)?;
            let now = jiff::Timestamp::now().as_millisecond();
            for (
                document,
                current,
                disk,
                disk_undo_len,
                last,
                watermark,
                active_tip,
                undo_len,
                closed,
                path,
                state,
                revisions,
            ) in &documents
            {
                let saved = watermark.load(Relaxed);
                let mut new = Vec::new();
                let mut update = None;
                {
                    for r in revisions {
                        let (id, parent) = r.ids;
                        if id > saved {
                            new.push((id, parent, r.timestamps, serde_json::to_vec(r)?));
                        } else if id == saved && saved != 0 {
                            update = Some((r.timestamps.1, serde_json::to_vec(r)?));
                        }
                    }
                }
                if let Some((updated_at, delta)) = update {
                    Node::filter(
                        Node::fields()
                            .document()
                            .eq(document)
                            .and(Node::fields().id().eq(saved)),
                    )
                    .update()
                    .delta(delta)
                    .updated_at(updated_at)
                    .exec(&mut tx)
                    .await
                    .map_err(Error::other)?;
                }
                let mut new = new.into_iter().peekable();
                while new.peek().is_some() {
                    let mut batch = Node::create_many();
                    for (id, parent, (created_at, updated_at), delta) in new.by_ref().take(128) {
                        batch = batch.item(
                            Node::create()
                                .document(document)
                                .id(id)
                                .parent(parent)
                                .delta(delta)
                                .created_at(created_at)
                                .updated_at(updated_at),
                        );
                    }
                    batch.exec(&mut tx).await.map_err(Error::other)?;
                }
                Document::upsert_by_id(document)
                    .current(*current)
                    .active_tip(*active_tip)
                    .undo_len(*undo_len as i64)
                    .disk(*disk)
                    .disk_undo_len(*disk_undo_len as i64)
                    .last(*last)
                    .closed(*closed)
                    .state(serde_json::to_vec(state)?)
                    .on_create(|c| c.created_at(now))
                    .updated_at(now)
                    .exec(&mut tx)
                    .await
                    .map_err(Error::other)?;
                if !path.as_os_str().is_empty() {
                    match file_binding(&mut tx, path).await? {
                        Some(binding) if binding.document == *document => (),
                        Some(_) => {
                            return Err(Error::other(
                                "File already has a different SQLite history",
                            ));
                        }
                        None => {
                            FileBinding::create()
                                .path(serde_json::to_string(path)?)
                                .document(document)
                                .created_at(now)
                                .updated_at(now)
                                .exec(&mut tx)
                                .await
                                .map_err(Error::other)?;
                        }
                    }
                }
            }
            if let Some(id) = discard {
                Document::filter_by_id(id)
                    .delete()
                    .exec(&mut tx)
                    .await
                    .map_err(Error::other)?;
            }
            Workspace::upsert_by_id(0)
                .state(serde_json::to_vec(&workspace)?)
                .on_create(|c| c.created_at(now))
                .updated_at(now)
                .exec(&mut tx)
                .await
                .map_err(Error::other)?;
            tx.commit().await.map_err(Error::other)
        })?;
        for (_, _, _, _, last, watermark, ..) in documents {
            watermark.store(last, Relaxed);
        }
        Ok(())
    })
}

type Graph = BTreeMap<i64, Revision>;

async fn graph(db: &mut dyn Executor, document: &str) -> Result<Graph> {
    let rows = Node::filter(Node::fields().document().eq(document))
        .exec(db)
        .await
        .map_err(Error::other)?;
    rows.into_iter()
        .map(|n| {
            if n.parent < 0 || n.parent >= n.id {
                return Err(invalid_graph());
            }
            let mut revision: Revision = serde_json::from_slice(&n.delta)?;
            revision.ids = (n.id, n.parent);
            revision.timestamps = (n.created_at, n.updated_at);
            Ok((n.id, revision))
        })
        .collect()
}

fn invalid_graph() -> Error {
    Error::other("Invalid SQLite revision path")
}

fn path_to(graph: &Graph, mut from: i64, to: i64) -> Result<VecDeque<Revision>> {
    let mut path = VecDeque::new();
    while from != to {
        let revision = graph.get(&from).ok_or_else(invalid_graph)?;
        path.push_back(revision.clone());
        from = revision.ids.1;
    }
    Ok(path)
}

impl Document {
    fn editor(self, graph: &Graph, database: &Path) -> Result<Editor> {
        let mut e: Editor = serde_json::from_slice(&self.state)?;
        // Preserve the live memory cap; the database still holds older steps.
        let mut undo = VecDeque::new();
        let mut head = self.current;
        for _ in 0..self.undo_len {
            let revision = graph.get(&head).ok_or_else(invalid_graph)?;
            undo.push_front(revision.clone());
            head = revision.ids.1;
        }
        e.buffer.undo = undo;
        e.buffer.redo = path_to(graph, self.active_tip, self.current)?;
        e.buffer.journal = Some(Journal {
            database: database.to_owned(),
            document: self.id,
            current: self.current,
            disk: self.disk,
            disk_undo_len: self.disk_undo_len as usize,
            last: self.last,
            saved: Arc::new(AtomicI64::new(self.last)),
            discarded: RefCell::default(),
        });
        Ok(e)
    }
}

pub(super) fn reopen_file(path: &Path, mut editor: Editor) -> Result<Editor> {
    if path.try_exists()? {
        let reopened = run(async {
            let mut db = connect(path).await?;
            let mut tx = db.transaction().await.map_err(Error::other)?;
            let Some(binding) = file_binding(&mut tx, &editor.path).await? else {
                return Ok(None);
            };
            let mut doc = Document::get_by_id(&mut tx, &binding.document)
                .await
                .map_err(Error::other)?;
            let previous: Editor = serde_json::from_slice(&doc.state)?;
            let graph = graph(&mut tx, &doc.id).await?;
            tx.commit().await.map_err(Error::other)?;
            let same_disk = previous.buffer.baseline == editor.buffer.baseline;
            doc.current = doc.disk;
            doc.active_tip = doc.disk;
            doc.undo_len = if same_disk { doc.disk_undo_len } else { 0 };
            Ok(Some((doc.editor(&graph, path)?, same_disk)))
        })?;
        if let Some((mut previous, same_disk)) = reopened {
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
    }
    editor.start_disk_history(Journal::new(path));
    Ok(editor)
}

pub(super) fn load_session(path: &Path) -> Result<Session> {
    let empty = || Session {
        sqlite_history: Some(path.to_owned()),
        ..Session::default()
    };
    if !path.try_exists()? {
        // Publish only a complete schema. Never replace an existing database.
        let temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?.into_temp_path();
        run(async {
            let db = open_database(&temp).await?;
            db.push_schema().await.map_err(Error::other)
        })?;
        fs::OpenOptions::new().write(true).open(&temp)?.sync_all()?;
        temp.persist_noclobber(path).map_err(|err| err.error)?;
        return Ok(empty());
    }
    run(async {
        let mut db = connect(path).await?;
        let mut tx = db.transaction().await.map_err(Error::other)?;
        let row = Workspace::filter_by_id(0)
            .first()
            .exec(&mut tx)
            .await
            .map_err(Error::other)?;
        let Some(row) = row else {
            return Ok(empty());
        };
        let mut staged: Session<String> = serde_json::from_slice(&row.state)?;
        staged.sqlite_history = Some(path.to_owned());
        let tabs = std::mem::take(&mut staged.tabs);
        let mut editors = Vec::with_capacity(tabs.len());
        for id in tabs {
            let doc = Document::get_by_id(&mut tx, &id)
                .await
                .map_err(Error::other)?;
            editors.push(doc.editor(&graph(&mut tx, &id).await?, path)?);
        }
        tx.commit().await.map_err(Error::other)?;
        Ok(staged.with_tabs(editors))
    })
}

/// List closed document identities. Scratch numbers are display labels only.
#[cfg(test)]
fn closed_documents(path: &Path) -> Result<Vec<String>> {
    run(async {
        let mut db = connect(path).await?;
        let docs = Document::filter(Document::fields().closed().eq(true))
            .exec(&mut db)
            .await
            .map_err(Error::other)?;
        Ok(docs.into_iter().map(|doc| doc.id).collect())
    })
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
    run(async {
        let mut db = connect(path).await?;
        let mut tx = db.transaction().await.map_err(Error::other)?;
        let doc = Document::get_by_id(&mut tx, id)
            .await
            .map_err(Error::other)?;
        if !doc.closed {
            return Err(Error::other("Document is not closed"));
        }
        let graph = graph(&mut tx, id).await?;
        let current = doc.current;
        let mut editor = doc.editor(&graph, path)?;
        if editor.path.as_os_str().is_empty() {
            // Scratch and detached GhostText start from the empty root. Use the
            // saved head: a newer revision number may belong to another branch.
            let mut rebuilt = Editor::default();
            replay_redo(&mut rebuilt, path_to(&graph, current, 0)?)?;
            editor.buffer.text = rebuilt.buffer.text;
        }
        if !editor.validate_history() {
            return Err(invalid_graph());
        }
        editor.set_mode(Mode::Normal);
        editor.buffer.normalize();
        tx.commit().await.map_err(Error::other)?;
        Ok(editor)
    })
}

/// List revision IDs and parent IDs for manual inspection (root is 0).
#[cfg(test)]
fn revision_parents(path: &Path, document: &str) -> Result<Vec<(i64, i64)>> {
    run(async {
        let mut db = connect(path).await?;
        Ok(graph(&mut db, document)
            .await?
            .into_values()
            .map(|r| r.ids)
            .collect())
    })
}

fn replay_redo(editor: &mut Editor, redo: VecDeque<Revision>) -> Result<()> {
    editor.buffer.redo = redo;
    if !Revision::valid_stack(
        editor.buffer.redo.make_contiguous(),
        &editor.buffer.text,
        HistoryDirection::Redo,
    ) {
        return Err(invalid_graph());
    }
    while editor.buffer.history(HistoryDirection::Redo) {}
    Ok(())
}

/// Read the text of an archived revision without changing ordinary Redo.
#[cfg(test)]
fn recover_revision(path: &Path, id: &str, target: i64) -> Result<String> {
    run(async {
        let mut db = connect(path).await?;
        let mut tx = db.transaction().await.map_err(Error::other)?;
        let doc = Document::get_by_id(&mut tx, id)
            .await
            .map_err(Error::other)?;
        let graph = graph(&mut tx, id).await?;
        let mut editor: Editor = serde_json::from_slice(&doc.state)?;
        let mut undo = path_to(&graph, doc.current, 0)?;
        let mut redo = path_to(&graph, target, 0)?;
        // Drop the shared tail; walk only back to the common ancestor.
        while undo
            .back()
            .zip(redo.back())
            .is_some_and(|(a, b)| a.ids == b.ids)
        {
            undo.pop_back();
            redo.pop_back();
        }
        editor.buffer.undo = undo.into_iter().rev().collect();
        if !Revision::valid_stack(
            editor.buffer.undo.make_contiguous(),
            &editor.buffer.text,
            HistoryDirection::Undo,
        ) {
            return Err(invalid_graph());
        }
        while editor.buffer.history(HistoryDirection::Undo) {}
        editor.buffer.undo.clear();
        replay_redo(&mut editor, redo)?;
        tx.commit().await.map_err(Error::other)?;
        Ok(editor.buffer.text.as_str().to_owned())
    })
}

#[cfg(test)]
mod tests;
