//! Conversation history, kept separate from session checkpoints.
use std::{
    collections::HashMap,
    io::{Error, Result},
    path::{Path, PathBuf, absolute},
};

use jiff::Timestamp;
use serde::Serialize;
use serde_json::to_string;
use toasty::{
    Db, Model, models,
    schema::{Load, db::Type},
    sql,
    sql::Query,
};
use toasty_driver_sqlite::Sqlite;
use tokio::runtime::{Builder, Runtime};
use url::Url;

use super::{
    schema::{migrate_wal, scalar},
    session::run,
};

#[cfg(test)]
mod tests;

pub fn path(session: &Path) -> PathBuf {
    session.with_file_name("chat.sqlite")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, toasty::Embed)]
#[serde(rename_all = "lowercase")]
#[column(type = text)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// Unix seconds when the message began. Older conversations have no timestamps.
    pub created_at: Option<i64>,
}

impl Message {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            created_at: Some(Timestamp::now().as_second()),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Thread {
    pub id: i64,
    pub document: Option<String>,
    pub draft: String,
    pub messages: Vec<Message>,
}

pub struct ThreadSummary {
    pub id: i64,
    pub document: Option<String>,
    pub title: String,
    pub has_draft: bool,
}

pub struct SearchHit {
    pub thread: i64,
    /// None for an unsent draft.
    pub position: Option<usize>,
    pub preview: String,
}

#[derive(Model)]
#[table = "threads"]
struct ThreadRow {
    #[key]
    id: i64,
    document: Option<String>,
    draft: String,
    updated: i64,
}

#[derive(Model)]
#[table = "messages"]
#[key(partition = thread_id, local = position)]
struct MessageRow {
    thread_id: i64,
    position: i64,
    role: Role,
    body: String,
    created_at: Option<i64>,
}

impl ThreadRow {
    async fn with_messages(self, db: &mut Db) -> toasty::Result<Thread> {
        let messages = MessageRow::filter(MessageRow::fields().thread_id().eq(self.id))
            .order_by(MessageRow::fields().position().asc())
            .exec(db)
            .await?
            .into_iter()
            .map(|m| Message {
                role: m.role,
                content: m.body,
                created_at: m.created_at,
            })
            .collect();
        Ok(Thread {
            id: self.id,
            document: self.document,
            draft: self.draft,
            messages,
        })
    }
}

pub struct Store {
    db: Db,
    runtime: Runtime,
}

// Preserve the existing constraints for new and pre-Toasty databases.
const CREATE: &[&str] = &[
    "CREATE TABLE threads (
        id INTEGER PRIMARY KEY, document TEXT, draft TEXT NOT NULL,
        updated INTEGER NOT NULL UNIQUE
    )",
    "CREATE TABLE messages (
        thread_id INTEGER NOT NULL REFERENCES threads(id), position INTEGER NOT NULL,
        role TEXT NOT NULL CHECK (role IN ('user', 'assistant')), body TEXT NOT NULL,
        created_at INTEGER,
        PRIMARY KEY (thread_id, position)
    )",
];
const MIGRATIONS: &[&[&str]] = &[
    &[
        "SELECT id, document, draft, updated FROM threads LIMIT 0",
        "SELECT thread_id, position, role, body FROM messages LIMIT 0",
    ],
    &["ALTER TABLE messages ADD COLUMN created_at INTEGER"],
];

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let db = runtime
            .block_on(async {
                let mut db = Db::builder()
                    .models(models!(ThreadRow, MessageRow))
                    .max_pool_size(1)
                    .build(Sqlite::open(path))
                    .await?;
                migrate_wal(&mut db, "chat", CREATE, MIGRATIONS).await?;
                Ok::<_, toasty::Error>(db)
            })
            .map_err(Error::other)?;
        Ok(Self { db, runtime })
    }

    pub fn latest(&self, document: Option<&str>) -> Result<Option<Thread>> {
        let mut db = self.db.clone();
        self.runtime
            .block_on(async {
                let field = ThreadRow::fields().document();
                let filter = match document {
                    Some(id) => field.eq(id),
                    None => field.is_none(),
                };
                let row = ThreadRow::filter(filter)
                    .order_by(ThreadRow::fields().updated().desc())
                    .first()
                    .exec(&mut db)
                    .await?;
                match row {
                    Some(row) => row.with_messages(&mut db).await.map(Some),
                    None => Ok(None),
                }
            })
            .map_err(Error::other)
    }

    pub fn load(&self, id: i64) -> Result<Thread> {
        let mut db = self.db.clone();
        self.runtime
            .block_on(async {
                ThreadRow::get_by_id(&mut db, id).await?.with_messages(&mut db).await
            })
            .map_err(Error::other)
    }

    pub fn summaries(&self) -> Result<Vec<ThreadSummary>> {
        let mut db = self.db.clone();
        self.runtime
            .block_on(async {
                let mut tx = db.transaction().await?;
                let threads = ThreadRow::all()
                    .order_by(ThreadRow::fields().updated().desc())
                    .exec(&mut tx)
                    .await?;
                let first: HashMap<_, _> =
                    MessageRow::filter(MessageRow::fields().position().eq(0_i64))
                        .exec(&mut tx)
                        .await?
                        .into_iter()
                        .map(|m| (m.thread_id, m.body))
                        .collect();
                tx.commit().await?;
                Ok::<_, toasty::Error>(
                    threads
                        .into_iter()
                        .map(|t| {
                            let first = first.get(&t.id).unwrap_or(&t.draft).trim();
                            let title = first
                                .lines()
                                .find(|line| !line.is_empty() && !line.starts_with("> "))
                                .or_else(|| first.lines().next())
                                .unwrap_or("Untitled");
                            ThreadSummary {
                                id: t.id,
                                document: t.document,
                                title: title.to_owned(),
                                has_draft: !t.draft.is_empty(),
                            }
                        })
                        .collect(),
                )
            })
            .map_err(Error::other)
    }

    /// Sidebar-only search. Unlike assistant tools this includes drafts and all documents.
    pub fn find(&self, needle: &str) -> Result<Vec<SearchHit>> {
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let query = sql::query(
            "WITH hits AS (
                SELECT thread_id, position, substr(body, instr(body, ?1), 80) AS preview
                FROM messages WHERE instr(body, ?1) > 0
                UNION ALL
                SELECT id, -1, substr(draft, instr(draft, ?1), 80)
                FROM threads WHERE instr(draft, ?1) > 0
            ) SELECT thread_id, position, preview FROM hits JOIN threads ON id = thread_id
              ORDER BY updated DESC, position",
        )
        .bind(needle);
        self.runtime
            .block_on(query.exec(&mut self.db.clone()))
            .map_err(Error::other)?
            .into_iter()
            .map(|row| {
                let (thread, position, preview) =
                    <(i64, i64, String)>::load(row).map_err(Error::other)?;
                Ok(SearchHit {
                    thread,
                    position: position.try_into().ok(),
                    preview,
                })
            })
            .collect()
    }

    pub fn save(&mut self, thread: &mut Thread) -> Result<()> {
        thread.id = self
            .runtime
            .block_on(async {
                let mut tx = self.db.transaction().await?;
                // Allocate the save sequence and acquire SQLite's write lock in the same statement.
                let rows = sql::query(
                    "INSERT INTO threads (id, document, draft, updated)
                VALUES (NULLIF(?1, 0), ?2, ?3, (SELECT COALESCE(MAX(updated), 0) + 1 FROM threads))
                ON CONFLICT(id) DO UPDATE SET document = excluded.document,
                    draft = excluded.draft, updated = excluded.updated RETURNING id",
                )
                .bind(thread.id)
                .bind_typed(thread.document.as_deref(), Type::Text)
                .bind(&thread.draft)
                .exec(&mut tx)
                .await?;
                let id: i64 = scalar(rows)?;
                // Only the tail can still be streaming. Earlier messages are immutable.
                let fields = MessageRow::fields();
                let last = MessageRow::filter(fields.thread_id().eq(id))
                    .order_by(fields.position().desc())
                    .first()
                    .exec(&mut tx)
                    .await?;
                let mut start = 0;
                if let Some(last) = last {
                    start = last.position as usize + 1;
                    if let Some(m) = thread.messages.get(start - 1)
                        && (last.role != m.role || last.body != m.content)
                    {
                        MessageRow::filter(
                            fields.thread_id().eq(id).and(fields.position().eq(last.position)),
                        )
                        .update()
                        .role(m.role)
                        .body(&m.content)
                        .exec(&mut tx)
                        .await?;
                    }
                }
                for (position, m) in thread.messages.iter().enumerate().skip(start) {
                    MessageRow::create()
                        .thread_id(id)
                        .position(position as i64)
                        .role(m.role)
                        .body(&m.content)
                        .created_at(m.created_at)
                        .exec(&mut tx)
                        .await?;
                }
                tx.commit().await?;
                Ok::<_, toasty::Error>(id)
            })
            .map_err(Error::other)?;
        Ok(())
    }
}

pub struct Excerpt {
    pub conversation_id: i64,
    pub position: i64,
    pub role: Role,
    pub text: String,
    pub truncated: bool,
}

// Keep the size limit in SQLite so a page never loads entire long replies.
fn excerpts(session: &Path, query: Query) -> Result<Vec<Excerpt>> {
    let mut uri = Url::from_file_path(absolute(path(session))?)
        .map_err(|()| Error::other("Invalid chat database path"))?;
    uri.set_query(Some("mode=ro"));
    run(async {
        let mut db = Db::builder()
            .build(Sqlite::open(uri.as_str()))
            .await
            .map_err(Error::other)?;
        let rows = query.exec(&mut db).await.map_err(Error::other)?;
        rows.into_iter()
            .map(|row| {
                let (conversation_id, position, role, text, more) =
                    <(i64, i64, Role, String, i64)>::load(row).map_err(Error::other)?;
                Ok(Excerpt {
                    conversation_id,
                    position,
                    role,
                    text,
                    truncated: more != 0,
                })
            })
            .collect()
    })
}

pub fn context(
    session: &Path,
    id: i64,
    position: i64,
    radius: i64,
    cursor: i64,
    size: i64,
) -> Result<Vec<Excerpt>> {
    excerpts(
        session,
        sql::query(
            "SELECT thread_id, position, role, substr(body, ?4 + 1, ?5), length(body) - ?4 > ?5
         FROM messages WHERE thread_id = ?1 AND position BETWEEN ?2 AND ?3 ORDER BY position",
        )
        .bind(id)
        .bind(position - radius)
        .bind(position.saturating_add(radius))
        .bind(cursor)
        .bind(size),
    )
}

pub fn search(
    session: &Path,
    exclude: i64,
    documents: &[String],
    query: &str,
    cursor: i64,
    limit: i64,
) -> Result<Vec<Excerpt>> {
    excerpts(session, sql::query(
        "SELECT t.id, m.position, m.role,
            substr(m.body, max(1, min(length(m.body) - 399, instr(m.body, ?1) - 120)), 400),
            length(m.body) > 400
         FROM threads t JOIN messages m ON m.thread_id = t.id
         WHERE t.id != ?2 AND t.document IN (SELECT value FROM json_each(?3)) AND instr(m.body, ?1) > 0
         ORDER BY t.updated DESC, m.position DESC LIMIT ?5 OFFSET ?4"
    ).bind(query).bind(exclude).bind(to_string(documents)?).bind(cursor).bind(limit))
}
