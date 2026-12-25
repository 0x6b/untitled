use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    future::Future,
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering::Relaxed},
    },
};

use jiff::Timestamp;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{from_slice, to_string, to_vec};
use tempfile::{NamedTempFile, TempPath};
use toasty::{
    Db, Executor, Model, models,
    schema::Load,
    sql::{query, statement},
};
use toasty_driver_sqlite::Sqlite;
use tokio::runtime::Builder;
use untitled_history::Revision;
use uuid::Uuid;

use super::schema::{backup_before_workspace, migrate, scalar};

#[derive(Model)]
struct Workspace {
    #[key]
    id: i64,
    state: Vec<u8>,
    created_at: i64,
    updated_at: i64,
}

#[derive(Model)]
pub struct Document {
    #[key]
    pub id: String,
    pub current: i64,
    pub active_tip: i64,
    pub undo_len: i64,
    pub disk: i64,
    pub disk_undo_len: i64,
    pub last: i64,
    pub closed: bool,
    pub state: Vec<u8>,
    pub created_at: i64,
    pub updated_at: i64,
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
    FileBinding::filter_by_path(to_string(path)?)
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
    uuid: Vec<u8>,
    parent: i64,
    delta: Vec<u8>,
    created_at: i64,
    updated_at: i64,
}

pub(super) fn run<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    Builder::new_current_thread().enable_all().build()?.block_on(future)
}

const SESSION_MIGRATIONS: &[&[&str]] = &[
    &[
        "SELECT id, state, created_at, updated_at FROM workspaces LIMIT 0",
        "SELECT id, current, active_tip, undo_len, disk, disk_undo_len, last, closed, state,
        created_at, updated_at FROM documents LIMIT 0",
        "SELECT document, id, parent, delta, created_at, updated_at FROM nodes LIMIT 0",
        "SELECT path, document, created_at, updated_at FROM file_bindings LIMIT 0",
    ],
    // Older writers would drop inactive tabs when reserializing the workspace JSON.
    &[],
    // A checkpoint cannot tell us which bytes were written by earlier saves.
    &["CREATE TABLE saved_blobs (
        document TEXT NOT NULL, revision INTEGER NOT NULL, path TEXT NOT NULL,
        saved_at INTEGER NOT NULL, hash_kind TEXT NOT NULL, blob_id BLOB NOT NULL,
        PRIMARY KEY (document, path, hash_kind, blob_id, revision)
    ) WITHOUT ROWID"],
    // Backfill all branches in one pass without loading deltas into the editor.
    // UUIDv7: 48-bit migration time, version 7, RFC variant 10 and 74 random bits.
    &[
        "CREATE TABLE nodes_v4 (
            document TEXT NOT NULL, id INTEGER NOT NULL, parent INTEGER NOT NULL,
            delta BLOB NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
            uuid BLOB NOT NULL CHECK(typeof(uuid) = 'blob' AND length(uuid) = 16),
            PRIMARY KEY (document, id), UNIQUE (document, uuid)
        )",
        "INSERT INTO nodes_v4 SELECT document, id, parent, delta, created_at, updated_at,
            unhex(printf('%012x', unixepoch('subsec') * 1000) || '7' || substr(hex(randomblob(2)), 2)
                || substr('89ab', 1 + (random() & 3), 1) || substr(hex(randomblob(8)), 2))
         FROM nodes",
        "DROP TABLE nodes",
        "ALTER TABLE nodes_v4 RENAME TO nodes",
    ],
    &["CREATE TABLE device_identity (
        id INTEGER PRIMARY KEY CHECK(id = 1), state BLOB NOT NULL
    )"],
];

async fn connect(path: &Path) -> Result<Db> {
    if !path.try_exists()? {
        return Err(Error::new(ErrorKind::NotFound, "Session database is missing"));
    }
    let mut db = open_database(path).await?;
    backup_before_workspace(&mut db, &path.with_file_name("session.pre-workspace.sqlite"), 1)
        .await?;
    backup_before_workspace(&mut db, &path.with_file_name("session.pre-uuid.sqlite"), 3).await?;
    migrate(&mut db, "session", &[], SESSION_MIGRATIONS)
        .await
        .map_err(Error::other)?;
    Ok(db)
}

pub(super) async fn open_database(path: &Path) -> Result<Db> {
    Db::builder()
        .models(models!(Workspace, Document, Node, FileBinding))
        .build(Sqlite::open(path))
        .await
        .map_err(Error::other)
}

pub type Graph = BTreeMap<i64, Revision>;

impl Node {
    fn revision(&self) -> Result<Revision> {
        if self.parent < 0 || self.parent >= self.id {
            return Err(invalid_graph());
        }
        let mut revision: Revision = from_slice(&self.delta)?;
        revision.uuid = Uuid::from_slice(&self.uuid).map_err(|_| invalid_graph())?;
        revision.ids = (self.id, self.parent);
        revision.timestamps = (self.created_at, self.updated_at);
        Ok(revision)
    }
}

async fn graph(db: &mut dyn Executor, document: &str) -> Result<Graph> {
    let rows = Node::filter(Node::fields().document().eq(document))
        .exec(db)
        .await
        .map_err(Error::other)?;
    rows.into_iter().map(|n| Ok((n.id, n.revision()?))).collect()
}

// Parents always have smaller IDs. In descending order we can follow Redo to
// the current revision and then retain only the live Undo window. Still validate
// archived branches so opening a corrupt database fails as before.
async fn active_graph(
    db: &mut dyn Executor,
    document: &str,
    mut tip: i64,
    current: i64,
    mut undo: i64,
) -> Result<Graph> {
    const PAGE: usize = 1024;
    let mut graph = Graph::new();
    let mut before = None;
    loop {
        let mut filter = Node::fields().document().eq(document);
        if let Some(id) = before {
            filter = filter.and(Node::fields().id().lt(id));
        }
        let rows = Node::filter(filter)
            .order_by(Node::fields().id().desc())
            .limit(PAGE)
            .exec(db)
            .await
            .map_err(Error::other)?;
        let done = rows.len() < PAGE;
        before = rows.last().map(|n| n.id);
        for node in rows {
            let revision = node.revision()?;
            if node.id == tip && (tip > current || undo > 0) {
                if tip <= current {
                    undo -= 1;
                }
                graph.insert(tip, revision);
                tip = node.parent;
            }
        }
        if done {
            return Ok(graph);
        }
    }
}

pub fn invalid_graph() -> Error {
    Error::other("Invalid SQLite revision path")
}

pub struct SavedBlob {
    pub revision: i64,
    pub path: PathBuf,
    pub saved_at: i64,
    pub blob_id: [u8; 20],
}

pub struct Checkpoint<T> {
    pub document: String,
    pub current: i64,
    pub disk: i64,
    pub disk_undo_len: usize,
    pub last: i64,
    pub watermark: Arc<AtomicI64>,
    pub active_tip: i64,
    pub undo_len: usize,
    pub closed: bool,
    pub path: PathBuf,
    pub state: T,
    pub revisions: Vec<Revision>,
    pub saved_blobs: Vec<Arc<SavedBlob>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct HistoryRow {
    pub revision: i64,
    pub parent: i64,
    /// Last edit in Unix milliseconds. Saving again does not move an edit to a later session.
    pub time: i64,
    /// Raw Git SHA-1 only when this revision was written to the requested path.
    pub blob: Option<Vec<u8>>,
}

fn blob_path(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::other("Expected a UTF-8 file path"))
}

/// List all branches without fetching document text or revision deltas.
pub fn history_rows(database: &Path, document: &str, path: &Path) -> Result<Vec<HistoryRow>> {
    run(async {
        let mut db = connect(database).await?;
        let rows = query(
            "WITH saves AS (
                SELECT revision, blob_id, max(saved_at) AS saved_at FROM saved_blobs
                WHERE document = ?1 AND path = ?2 AND hash_kind = 'sha1' GROUP BY revision
             )
             SELECT n.id, n.parent, n.updated_at, s.blob_id FROM nodes n
             LEFT JOIN saves s ON s.revision = n.id WHERE n.document = ?1
             UNION ALL SELECT 0, 0, saved_at, blob_id FROM saves WHERE revision = 0
             ORDER BY 3 DESC, 1 DESC",
        )
        .bind(document)
        .bind(blob_path(path)?)
        .exec(&mut db)
        .await
        .map_err(Error::other)?;
        rows.into_iter()
            .map(|row| {
                let (revision, parent, time, blob) =
                    <(i64, i64, i64, Option<Vec<u8>>)>::load(row).map_err(Error::other)?;
                Ok(HistoryRow { revision, parent, time, blob })
            })
            .collect()
    })
}

pub fn has_binding(database: &Path, path: &Path) -> Result<bool> {
    run(async {
        let mut db = connect(database).await?;
        Ok(file_binding(&mut db, path).await?.is_some())
    })
}

/// Opaque Tailscale state belongs to this installation, never to a workspace.
pub fn device_identity(database: &Path) -> Result<Option<Vec<u8>>> {
    run(async {
        let mut db = connect(database).await?;
        let rows = query("SELECT state FROM device_identity WHERE id = 1")
            .exec(&mut db)
            .await
            .map_err(Error::other)?;
        if rows.is_empty() {
            return Ok(None);
        }
        scalar(rows).map(Some).map_err(Error::other)
    })
}

pub fn save_device_identity(database: &Path, state: Option<Vec<u8>>) -> Result<()> {
    run(async {
        let mut db = connect(database).await?;
        if let Some(state) = state {
            statement(
                "INSERT INTO device_identity VALUES (1, ?1)
                       ON CONFLICT(id) DO UPDATE SET state = excluded.state",
            )
            .bind(state)
            .exec(&mut db)
            .await
        } else {
            statement("DELETE FROM device_identity").exec(&mut db).await
        }
        .map_err(Error::other)?;
        Ok(())
    })
}

/// With the editor stopped, revoke the identity and its queued operations together.
pub fn logout<W: DeserializeOwned + Serialize>(
    database: &Path,
    detach: impl FnOnce(&mut W),
) -> Result<()> {
    run(async {
        let mut db = connect(database).await?;
        let mut tx = db.transaction().await.map_err(Error::other)?;
        statement("DELETE FROM device_identity")
            .exec(&mut tx)
            .await
            .map_err(Error::other)?;
        if let Some(row) = Workspace::filter_by_id(0)
            .first()
            .exec(&mut tx)
            .await
            .map_err(Error::other)?
        {
            let mut workspace = from_slice(&row.state)?;
            detach(&mut workspace);
            statement("UPDATE workspaces SET state = ?1, updated_at = ?2 WHERE id = 0")
                .bind(to_vec(&workspace)?)
                .bind(Timestamp::now().as_millisecond())
                .exec(&mut tx)
                .await
                .map_err(Error::other)?;
        }
        tx.commit().await.map_err(Error::other)
    })
}

pub fn revision_uuid(database: &Path, document: &str, id: i64) -> Result<Uuid> {
    run(async {
        let mut db = connect(database).await?;
        let rows = query("SELECT uuid FROM nodes WHERE document = ?1 AND id = ?2")
            .bind(document)
            .bind(id)
            .exec(&mut db)
            .await
            .map_err(Error::other)?;
        let bytes: Vec<u8> = scalar(rows).map_err(Error::other)?;
        Uuid::from_slice(&bytes).map_err(|_| invalid_graph())
    })
}

pub fn revision_id(database: &Path, document: &str, uuid: Uuid) -> Result<i64> {
    run(async {
        let mut db = connect(database).await?;
        let rows = query("SELECT id FROM nodes WHERE document = ?1 AND uuid = ?2")
            .bind(document)
            .bind(uuid.as_bytes().to_vec())
            .exec(&mut db)
            .await
            .map_err(Error::other)?;
        scalar(rows).map_err(Error::other)
    })
}

pub fn revisions(database: &Path, id: &str) -> Result<Graph> {
    run(async {
        let mut db = connect(database).await?;
        graph(&mut db, id).await
    })
}

/// Fill archived branches only up to the checkpoint captured by the caller.
/// Live revisions may contain newer edits and cursor state absent from SQLite.
pub fn complete_revisions(database: &Path, id: &str, saved: i64, mut live: Graph) -> Result<Graph> {
    let mut through = saved;
    for (&key, _) in live.range(..=saved).rev() {
        if key != through {
            break;
        }
        through -= 1;
    }
    if through == 0 {
        return Ok(live);
    }
    run(async {
        let mut db = connect(database).await?;
        let rows =
            Node::filter(Node::fields().document().eq(id).and(Node::fields().id().le(through)))
                .exec(&mut db)
                .await
                .map_err(Error::other)?;
        for row in rows {
            if let std::collections::btree_map::Entry::Vacant(slot) = live.entry(row.id) {
                slot.insert(row.revision()?);
            }
        }
        Ok(live)
    })
}

/// Project checkpoint metadata in batches so listing the archive doesn't keep
/// every document's text and disk baseline in memory at once.
pub fn documents<T>(path: &Path, mut project: impl FnMut(Document) -> Result<T>) -> Result<Vec<T>> {
    run(async {
        let mut db = connect(path).await?;
        let mut tx = db.transaction().await.map_err(Error::other)?;
        let mut entries = Vec::new();
        let mut after = String::new();
        loop {
            let rows = Document::filter(Document::fields().id().gt(&after))
                .order_by(Document::fields().id().asc())
                .limit(32)
                .exec(&mut tx)
                .await
                .map_err(Error::other)?;
            let Some(last) = rows.last() else { break };
            after.clone_from(&last.id);
            for row in rows {
                entries.push(project(row)?);
            }
        }
        tx.commit().await.map_err(Error::other)?;
        Ok(entries)
    })
}

pub fn checkpoint(path: &Path, id: &str) -> Result<Document> {
    run(async {
        let mut db = connect(path).await?;
        Document::get_by_id(&mut db, id).await.map_err(Error::other)
    })
}

impl Document {
    /// Check for an existing identity, including closed and unloaded documents.
    pub fn exists(path: &Path, id: &str) -> Result<bool> {
        run(async {
            let mut db = connect(path).await?;
            let rows = query("SELECT count(*) FROM documents WHERE id = ?1")
                .bind(id)
                .exec(&mut db)
                .await
                .map_err(Error::other)?;
            let count: i64 = scalar(rows).map_err(Error::other)?;
            Ok(count != 0)
        })
    }
}

pub fn document(path: &Path, id: &str) -> Result<(Document, Graph)> {
    run(async {
        let mut db = connect(path).await?;
        let mut tx = db.transaction().await.map_err(Error::other)?;
        let doc = Document::get_by_id(&mut tx, id).await.map_err(Error::other)?;
        let graph = graph(&mut tx, id).await?;
        tx.commit().await.map_err(Error::other)?;
        Ok((doc, graph))
    })
}

pub fn bound_document(database: &Path, path: &Path) -> Result<Option<(Document, Graph)>> {
    run(async {
        let mut db = connect(database).await?;
        let mut tx = db.transaction().await.map_err(Error::other)?;
        let Some(binding) = file_binding(&mut tx, path).await? else { return Ok(None) };
        let doc = Document::get_by_id(&mut tx, &binding.document)
            .await
            .map_err(Error::other)?;
        let graph = active_graph(&mut tx, &doc.id, doc.disk, doc.disk, doc.disk_undo_len).await?;
        tx.commit().await.map_err(Error::other)?;
        Ok(Some((doc, graph)))
    })
}

/// Update the archived editor as well as the lookup used on the next open.
/// An unopened file may have no history yet.
pub fn move_binding(
    database: &Path,
    from: &Path,
    to: &Path,
    relocate: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    run(async {
        let mut db = connect(database).await?;
        let mut tx = db.transaction().await.map_err(Error::other)?;
        if file_binding(&mut tx, to).await?.is_some() {
            return Err(Error::other("Destination already has SQLite history"));
        }
        if let Some(binding) = file_binding(&mut tx, from).await? {
            let doc = Document::get_by_id(&mut tx, &binding.document)
                .await
                .map_err(Error::other)?;
            Document::filter_by_id(&doc.id)
                .update()
                .state(relocate(&doc.state)?)
                .exec(&mut tx)
                .await
                .map_err(Error::other)?;
            FileBinding::filter_by_path(binding.path)
                .delete()
                .exec(&mut tx)
                .await
                .map_err(Error::other)?;
            FileBinding::create()
                .path(to_string(to)?)
                .document(doc.id)
                .created_at(binding.created_at)
                .updated_at(Timestamp::now().as_millisecond())
                .exec(&mut tx)
                .await
                .map_err(Error::other)?;
        }
        tx.commit().await.map_err(Error::other)
    })
}

pub fn save<T: Serialize>(
    path: &Path,
    workspace: &impl Serialize,
    documents: Vec<Checkpoint<T>>,
    discard: Option<String>,
) -> Result<()> {
    run(async {
        let mut db = connect(path).await?;
        let mut tx = db.transaction().await.map_err(Error::other)?;
        let now = Timestamp::now().as_millisecond();
        for Checkpoint {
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
            saved_blobs,
        } in &documents
        {
            let saved = watermark.load(Relaxed);
            let mut new = Vec::new();
            let mut update = None;
            for r in revisions {
                let (id, parent) = r.ids;
                if id > saved {
                    new.push((id, parent, r.uuid, r.timestamps, to_vec(r)?));
                } else if id == saved && saved != 0 {
                    update = Some((r.timestamps.1, to_vec(r)?));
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
                for (id, parent, uuid, (created_at, updated_at), delta) in new.by_ref().take(128) {
                    batch = batch.item(
                        Node::create()
                            .document(document)
                            .id(id)
                            .uuid(uuid.as_bytes().to_vec())
                            .parent(parent)
                            .delta(delta)
                            .created_at(created_at)
                            .updated_at(updated_at),
                    );
                }
                batch.exec(&mut tx).await.map_err(Error::other)?;
            }
            for blob in saved_blobs {
                statement(
                    "INSERT INTO saved_blobs (document, revision, path, saved_at, hash_kind, blob_id)
                     VALUES (?1, ?2, ?3, ?4, 'sha1', ?5)
                     ON CONFLICT DO UPDATE SET saved_at = excluded.saved_at",
                )
                .bind(document)
                .bind(blob.revision)
                .bind(blob_path(&blob.path)?)
                .bind(blob.saved_at)
                .bind(blob.blob_id.to_vec())
                .exec(&mut tx)
                .await
                .map_err(Error::other)?;
            }
            Document::upsert_by_id(document)
                .current(*current)
                .active_tip(*active_tip)
                .undo_len(*undo_len as i64)
                .disk(*disk)
                .disk_undo_len(*disk_undo_len as i64)
                .last(*last)
                .closed(*closed)
                .state(to_vec(state)?)
                .on_create(|c| c.created_at(now))
                .updated_at(now)
                .exec(&mut tx)
                .await
                .map_err(Error::other)?;
            if !path.as_os_str().is_empty() {
                match file_binding(&mut tx, path).await? {
                    Some(binding) if binding.document == *document => (),
                    Some(_) => {
                        return Err(Error::other("File already has a different SQLite history"));
                    }
                    None => {
                        FileBinding::create()
                            .path(to_string(path)?)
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
            .state(to_vec(workspace)?)
            .on_create(|c| c.created_at(now))
            .updated_at(now)
            .exec(&mut tx)
            .await
            .map_err(Error::other)?;
        tx.commit().await.map_err(Error::other)
    })?;
    for Checkpoint { last, watermark, .. } in documents {
        watermark.store(last, Relaxed);
    }
    Ok(())
}

fn move_legacy_session(path: &Path) -> Result<()> {
    let old = path.with_file_name("session-v3.sqlite");
    if !path.ends_with("session.sqlite") || !old.try_exists()? {
        return Ok(());
    }
    // Under the shared editor lock, fold any WAL into the file before moving it.
    run(async {
        let mut db = connect(&old).await?;
        let rows = query("PRAGMA journal_mode=DELETE")
            .exec(&mut db)
            .await
            .map_err(Error::other)?;
        let mode: String = scalar(rows).map_err(Error::other)?;
        if mode != "delete" {
            return Err(Error::other("Cannot checkpoint session-v3.sqlite"));
        }
        Ok(())
    })?;
    let mut source = TempPath::try_from_path(old)?;
    source.disable_cleanup(true); // A failed move must never delete the original.
    source.persist_noclobber(path).map_err(|err| err.error)
}

pub fn load<W: DeserializeOwned, T>(
    path: &Path,
    tab_ids: impl FnOnce(&mut W) -> Vec<String>,
    restore: impl Fn(Document, &Graph, &Path) -> Result<T>,
) -> Result<Option<(W, Vec<T>)>> {
    if !path.try_exists()? {
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            if Path::new(&sidecar).try_exists()? {
                return Err(Error::other("Found SQLite sidecar without session database"));
            }
        }
        move_legacy_session(path)?;
    }
    if !path.try_exists()? {
        // Publish only a complete schema. Never replace an existing database.
        let temp = NamedTempFile::new_in(path.parent().unwrap())?.into_temp_path();
        run(async {
            let mut db = open_database(&temp).await?;
            db.push_schema().await.map_err(Error::other)?;
            migrate(&mut db, "session", &[], SESSION_MIGRATIONS)
                .await
                .map_err(Error::other)?;
            Ok(())
        })?;
        OpenOptions::new().write(true).open(&temp)?.sync_all()?;
        temp.persist_noclobber(path).map_err(|err| err.error)?;
        return Ok(None);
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
            return Ok(None);
        };
        let mut staged: W = from_slice(&row.state)?;
        let tabs = tab_ids(&mut staged);
        let mut editors = Vec::with_capacity(tabs.len());
        for id in tabs {
            let doc = Document::get_by_id(&mut tx, &id).await.map_err(Error::other)?;
            let graph =
                active_graph(&mut tx, &id, doc.active_tip, doc.current, doc.undo_len).await?;
            editors.push(restore(doc, &graph, path)?);
        }
        tx.commit().await.map_err(Error::other)?;
        Ok(Some((staged, editors)))
    })
}
#[cfg(feature = "inspection")]
pub mod inspection {
    use super::*;
    /// List closed document identities. Scratch numbers are display labels only.
    pub fn closed_documents(path: &Path) -> Result<Vec<String>> {
        run(async {
            let mut db = connect(path).await?;
            let docs = Document::filter(Document::fields().closed().eq(true))
                .exec(&mut db)
                .await
                .map_err(Error::other)?;
            Ok(docs.into_iter().map(|doc| doc.id).collect())
        })
    }

    pub fn timestamps(
        db: &Path,
        id: &str,
        canonical_file: &Path,
        revision: i64,
    ) -> Result<[(i64, i64); 4]> {
        run(async {
            let mut connection = connect(db).await?;
            let ws = Workspace::get_by_id(&mut connection, 0).await.map_err(Error::other)?;
            let doc = Document::get_by_id(&mut connection, id).await.map_err(Error::other)?;
            let binding = file_binding(&mut connection, canonical_file).await?.unwrap();
            let revisions = graph(&mut connection, id).await?;
            Ok([
                revisions[&revision].timestamps,
                (ws.created_at, ws.updated_at),
                (doc.created_at, doc.updated_at),
                (binding.created_at, binding.updated_at),
            ])
        })
    }
    pub fn contains(db: &Path, id: &str) -> Result<bool> {
        run(async {
            let mut connection = connect(db).await?;
            let doc = Document::filter_by_id(id)
                .first()
                .exec(&mut connection)
                .await
                .map_err(Error::other)?;
            Ok(doc.is_some())
        })
    }
}
