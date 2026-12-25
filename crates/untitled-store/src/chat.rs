//! Conversation history, kept separate from session checkpoints.
use std::{
    collections::HashMap,
    io::{Error, Result},
    path::{Path, PathBuf, absolute},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{from_str, to_string};
use toasty::{
    Db, Model, models,
    schema::{Load, db::Type},
    sql,
    sql::Query,
    stmt::Value,
};
use toasty_driver_sqlite::Sqlite;
use tokio::runtime::{Builder, Runtime};
use url::Url;

use super::{
    schema::{backup_before_workspace, migrate_wal, scalar},
    session::run,
};

#[cfg(test)]
mod tests;

pub fn path(session: &Path) -> PathBuf {
    session.with_file_name("chat.sqlite")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, toasty::Embed)]
#[serde(rename_all = "lowercase")]
#[column(type = text)]
pub enum Role {
    User,
    Assistant,
}

/// Local provenance only. Neither skill instructions nor resource bodies belong in chat.sqlite.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillUse {
    pub name: String,
    pub automatic: bool,
    pub resources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    pub review: Vec<ReviewItem>,
    pub skill: Option<SkillUse>,
    /// Unix seconds when the message began. Older conversations have no timestamps.
    pub created_at: Option<i64>,
}

impl Message {
    pub fn target<'a>(
        &self,
        position: usize,
        targets: &'a HashMap<usize, String>,
    ) -> Option<&'a str> {
        let request = if self.review.is_empty() { position } else { position.checked_sub(1)? };
        targets.get(&request).map(String::as_str)
    }

    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            review: Vec::new(),
            skill: None,
            created_at: Some(Timestamp::now().as_second()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub original: String,
    pub replacement: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItem {
    /// Project-relative file, absent for single-document reviews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub edits: Vec<Edit>,
    pub accepted: Option<bool>,
}

#[derive(Clone, Copy, Debug)]
pub struct Decision {
    pub thread: i64,
    pub position: usize,
    pub item: usize,
    pub accepted: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Citation {
    pub url: String,
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ResearchOutcome {
    Running,
    Report(String),
    Failed(String),
    Stopped,
    Interrupted,
}

/// Local agent activity. Both timestamps are Unix milliseconds.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResearchRecord {
    pub attempt: usize,
    pub id: String,
    pub task: String,
    pub web: bool,
    pub forked: bool,
    pub start: i64,
    pub finish: Option<i64>,
    pub sources: Vec<String>,
    pub citations: Vec<Citation>,
    pub outcome: ResearchOutcome,
    pub delivered: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Thread {
    pub id: i64,
    pub document: Option<String>,
    pub draft: String,
    pub messages: Vec<Message>,
    /// Project-relative document names keyed by request position, separate from copied text.
    pub targets: HashMap<usize, String>,
    /// Agent attempts keyed by the initiating user message position.
    pub research: HashMap<usize, Vec<ResearchRecord>>,
    pub btw: Option<Aside>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Aside {
    #[serde(skip)]
    pub parent: i64,
    pub snapshot: Vec<Message>,
    pub targets: HashMap<usize, String>,
}

impl Aside {
    pub fn fork(thread: &Thread) -> Self {
        Self {
            parent: thread.id,
            snapshot: thread.messages.clone(),
            targets: thread.targets.clone(),
        }
    }
}

impl Thread {
    pub fn target(&self, position: usize) -> Option<&str> {
        self.messages.get(position)?.target(position, &self.targets)
    }

    pub fn decision_count(&self) -> usize {
        self.messages
            .iter()
            .flat_map(|m| &m.review)
            .filter(|i| i.accepted.is_some())
            .count()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Branch {
    pub thread: i64,
    pub count: usize,
}

#[derive(Clone)]
pub struct ThreadSummary {
    pub id: i64,
    pub parent: Option<Branch>,
    pub btw_parent: Option<i64>,
    pub document: Option<String>,
    pub title: String,
    pub title_source: Option<String>,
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
    title: Option<String>,
    title_source: Option<String>,
    parent_thread_id: Option<i64>,
    parent_message_count: Option<i64>,
    btw_parent: Option<i64>,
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
        let mut messages: Vec<_> = MessageRow::filter(MessageRow::fields().thread_id().eq(self.id))
            .order_by(MessageRow::fields().position().asc())
            .exec(&mut *db)
            .await?
            .into_iter()
            .map(|m| Message {
                role: m.role,
                content: m.body,
                review: Vec::new(),
                skill: None,
                created_at: m.created_at,
            })
            .collect();
        let rows = sql::query(
            "SELECT position, item, path, edits, accepted FROM review_items
             WHERE thread_id = ?1 ORDER BY position, item",
        )
        .bind(self.id)
        .exec(&mut *db)
        .await?;
        for row in rows {
            let (position, item, path, edits, accepted) =
                <(i64, i64, Option<String>, String, Option<i64>)>::load(row)?;
            let message = messages
                .get_mut(position as usize)
                .filter(|m| m.role == Role::Assistant && m.review.len() == item as usize)
                .ok_or_else(|| toasty::Error::invalid_statement("Invalid review position"))?;
            message.review.push(ReviewItem {
                path,
                edits: from_str(&edits)
                    .map_err(|_| toasty::Error::invalid_statement("Invalid review edits"))?,
                accepted: accepted.map(|v| v != 0),
            });
        }
        let mut research = HashMap::<usize, Vec<ResearchRecord>>::new();
        for row in sql::query(
            "SELECT position, record FROM research WHERE thread_id = ?1 ORDER BY position, item",
        )
        .bind(self.id)
        .exec(&mut *db)
        .await?
        {
            let (position, json) = <(i64, String)>::load(row)?;
            let mut record: ResearchRecord = from_str(&json)
                .map_err(|_| toasty::Error::invalid_statement("Invalid research record"))?;
            if record.outcome == ResearchOutcome::Running {
                record.outcome = ResearchOutcome::Interrupted;
            }
            research.entry(position as usize).or_default().push(record);
        }
        let mut targets = HashMap::new();
        for row in sql::query("SELECT position, name FROM message_targets WHERE thread_id = ?1")
            .bind(self.id)
            .exec(&mut *db)
            .await?
        {
            let (position, name) = <(i64, String)>::load(row)?;
            targets.insert(position as usize, name);
        }
        let btw = if let Some(parent) = self.btw_parent {
            let rows = sql::query("SELECT btw_snapshot FROM threads WHERE id = ?1")
                .bind(self.id)
                .exec(&mut *db)
                .await?;
            let json: String = scalar(rows)?;
            let snapshot: Aside = from_str(&json)
                .map_err(|_| toasty::Error::invalid_statement("Invalid side chat snapshot"))?;
            Some(Aside { parent, ..snapshot })
        } else {
            None
        };
        for row in sql::query("SELECT position, metadata FROM skill_uses WHERE thread_id = ?1")
            .bind(self.id)
            .exec(db)
            .await?
        {
            let (position, metadata) = <(i64, String)>::load(row)?;
            if let Some(message) = messages.get_mut(position as usize) {
                message.skill = from_str(&metadata).ok();
            }
        }
        Ok(Thread {
            id: self.id,
            btw,
            document: self.document,
            draft: self.draft,
            messages,
            targets,
            research,
        })
    }
}

pub struct Store {
    db: Db,
    runtime: Runtime,
}

const REVIEWS: &str = "CREATE TABLE review_items (
    thread_id INTEGER NOT NULL, position INTEGER NOT NULL, item INTEGER NOT NULL,
    edits TEXT NOT NULL, accepted INTEGER CHECK (accepted IN (0,1)), sequence INTEGER,
    CHECK ((accepted IS NULL) = (sequence IS NULL)), UNIQUE(thread_id, sequence),
    PRIMARY KEY (thread_id, position, item),
    FOREIGN KEY (thread_id, position) REFERENCES messages(thread_id, position)
)";
const REVIEW_PATH: &str = "ALTER TABLE review_items ADD COLUMN path TEXT";

// Never reuse a deleted report's sequence: handoffs retain their original cutoff.
const RESEARCH: &str = "CREATE TABLE research (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id INTEGER NOT NULL, position INTEGER NOT NULL, item INTEGER NOT NULL,
    attempt INTEGER NOT NULL, agent_id TEXT NOT NULL, record TEXT NOT NULL,
    UNIQUE(thread_id, position, attempt, agent_id),
    FOREIGN KEY (thread_id, position) REFERENCES messages(thread_id, position) ON DELETE CASCADE
)";

const SKILL_USES: &str = "CREATE TABLE skill_uses (
    thread_id INTEGER NOT NULL, position INTEGER NOT NULL, metadata TEXT NOT NULL,
    PRIMARY KEY (thread_id, position),
    FOREIGN KEY (thread_id, position) REFERENCES messages(thread_id, position) ON DELETE CASCADE
)";

const MESSAGE_TARGETS: &str = "CREATE TABLE IF NOT EXISTS message_targets (
    thread_id INTEGER NOT NULL, position INTEGER NOT NULL, name TEXT NOT NULL,
    PRIMARY KEY (thread_id, position),
    FOREIGN KEY (thread_id, position) REFERENCES messages(thread_id, position) ON DELETE CASCADE
)";

const TURNS: &str = "CREATE TABLE manuscript_turns (
    turn TEXT PRIMARY KEY, peer TEXT NOT NULL, thread_id INTEGER NOT NULL, position INTEGER NOT NULL,
    metadata TEXT,
    FOREIGN KEY (thread_id, position) REFERENCES messages(thread_id, position) ON DELETE CASCADE
)";

// Preserve the existing constraints for new and pre-Toasty databases.
const CREATE: &[&str] = &[
    "CREATE TABLE threads (
        id INTEGER PRIMARY KEY, document TEXT, draft TEXT NOT NULL,
        updated INTEGER NOT NULL UNIQUE, title TEXT,
        title_source TEXT CHECK (title_source IN ('auto', 'manual')),
        replied INTEGER NOT NULL DEFAULT 0,
        parent_thread_id INTEGER REFERENCES threads(id),
        btw_parent INTEGER REFERENCES threads(id), btw_snapshot TEXT,
        parent_decisions INTEGER NOT NULL DEFAULT 0,
        parent_research INTEGER NOT NULL DEFAULT 0,
        parent_message_count INTEGER CHECK ((parent_thread_id IS NULL) = (parent_message_count IS NULL) AND parent_message_count > 0)
    )",
    "CREATE TABLE messages (
        thread_id INTEGER NOT NULL REFERENCES threads(id), position INTEGER NOT NULL,
        role TEXT NOT NULL CHECK (role IN ('user', 'assistant')), body TEXT NOT NULL,
        created_at INTEGER,
        PRIMARY KEY (thread_id, position)
    )",
    REVIEWS,
    REVIEW_PATH,
    RESEARCH,
    SKILL_USES,
    MESSAGE_TARGETS,
    TURNS,
];
const MIGRATIONS: &[&[&str]] = &[
    &[
        "SELECT id, document, draft, updated FROM threads LIMIT 0",
        "SELECT thread_id, position, role, body FROM messages LIMIT 0",
    ],
    &["ALTER TABLE messages ADD COLUMN created_at INTEGER"],
    &[
        "ALTER TABLE threads ADD COLUMN title TEXT",
        "ALTER TABLE threads ADD COLUMN title_source TEXT CHECK (title_source IN ('auto', 'manual'))",
        "ALTER TABLE threads ADD COLUMN replied INTEGER NOT NULL DEFAULT 0",
        "UPDATE threads SET replied = 1 WHERE id IN (SELECT thread_id FROM messages WHERE role = 'assistant')",
    ],
    &[
        "ALTER TABLE threads ADD COLUMN parent_thread_id INTEGER REFERENCES threads(id)",
        "ALTER TABLE threads ADD COLUMN parent_message_count INTEGER CHECK ((parent_thread_id IS NULL) = (parent_message_count IS NULL) AND parent_message_count > 0)",
    ],
    &[REVIEWS, "ALTER TABLE threads ADD COLUMN parent_decisions INTEGER NOT NULL DEFAULT 0"],
    &[SKILL_USES],
    &[MESSAGE_TARGETS],
    &[
        "ALTER TABLE threads ADD COLUMN btw_parent INTEGER REFERENCES threads(id)",
        "ALTER TABLE threads ADD COLUMN btw_snapshot TEXT",
    ],
    &[RESEARCH, "ALTER TABLE threads ADD COLUMN parent_research INTEGER NOT NULL DEFAULT 0"],
    &[REVIEW_PATH],
    &[TURNS],
];

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let db = runtime.block_on(async {
            let mut db = Db::builder()
                .models(models!(ThreadRow, MessageRow))
                .max_pool_size(1)
                .build(Sqlite::open(path))
                .await
                .map_err(Error::other)?;
            let backup = path.with_file_name("chat.pre-workspace.sqlite");
            backup_before_workspace(&mut db, &backup, 10).await?;
            migrate_wal(&mut db, "chat", CREATE, MIGRATIONS)
                .await
                .map_err(Error::other)?;
            Ok::<_, Error>(db)
        })?;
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

    /// An interrupted stream can leave an assistant message. Only a completed
    /// reply consumes the one automatic naming attempt, even across restarts.
    pub fn claim_initial_title(&mut self, id: i64) -> Result<bool> {
        let query = sql::query(
            "UPDATE threads SET replied = 1 WHERE id = ?1 AND replied = 0 AND title IS NULL RETURNING id",
        )
        .bind(id);
        self.runtime
            .block_on(query.exec(&mut self.db))
            .map(|rows| !rows.is_empty())
            .map_err(Error::other)
    }

    /// Keep names independent of draft saves and the conversation's recency.
    pub fn set_title(&mut self, id: i64, title: &str, manual: bool) -> Result<bool> {
        self.update_title(id, title, manual, None)
    }

    pub fn rename_manuscript_thread(&mut self, scope: &str, id: i64, title: &str) -> Result<bool> {
        self.update_title(id, title, true, Some(scope))
    }

    /// Match the history label and include only the last four completed exchanges.
    pub fn manuscript_title_context(&self, scope: &str, id: i64) -> Result<(String, Thread)> {
        let query = sql::query(
            "SELECT coalesce(t.title, substr(q.body, 1, 80)), q.body, a.body
             FROM manuscript_turns m JOIN threads t ON t.id = m.thread_id
             JOIN messages q ON q.thread_id = m.thread_id AND q.position = m.position - 1
             JOIN messages a ON a.thread_id = m.thread_id AND a.position = m.position
             WHERE t.document = ?1 AND t.id = ?2 AND m.metadata IS NOT NULL
             ORDER BY m.position DESC LIMIT 4",
        )
        .bind(scope)
        .bind(id);
        let rows = self
            .runtime
            .block_on(query.exec(&mut self.db.clone()))
            .map_err(Error::other)?;
        let mut thread = Thread::default();
        let mut current = None;
        for row in rows.into_iter().rev() {
            let (title, question, answer) =
                <(String, String, String)>::load(row).map_err(Error::other)?;
            current = Some(title);
            thread.messages.push(Message::new(Role::User, question));
            thread.messages.push(Message::new(Role::Assistant, answer));
        }
        Ok((current.ok_or_else(|| Error::other("Conversation unavailable"))?, thread))
    }

    fn update_title(
        &mut self,
        id: i64,
        title: &str,
        manual: bool,
        scope: Option<&str>,
    ) -> Result<bool> {
        let title = title.trim();
        if title.is_empty() || title.contains(['\r', '\n']) {
            return Err(Error::other("Expected a single-line title"));
        }
        let query = if let Some(scope) = scope {
            sql::query(
                "UPDATE threads SET title = ?2, title_source = 'manual'
                 WHERE id = ?1 AND document = ?3 AND EXISTS (
                     SELECT 1 FROM manuscript_turns WHERE thread_id = ?1 AND metadata IS NOT NULL
                 ) RETURNING id",
            )
            .bind(id)
            .bind(title)
            .bind(scope)
        } else {
            sql::query(
                "UPDATE threads SET title = ?2, title_source = ?3
                 WHERE id = ?1 AND (?3 = 'manual' OR title IS NULL) RETURNING id",
            )
            .bind(id)
            .bind(title)
            .bind(if manual { "manual" } else { "auto" })
        };
        self.runtime
            .block_on(query.exec(&mut self.db))
            .map(|rows| !rows.is_empty())
            .map_err(Error::other)
    }

    /// Publish the branch, both titles and the brief together. Only the tail
    /// can change without the message count changing (a streaming reply).
    pub fn handoff(
        &mut self,
        parent: &Thread,
        parent_title: &str,
        content: String,
    ) -> Result<Thread> {
        let last = parent
            .messages
            .last()
            .ok_or_else(|| Error::other("Empty conversation"))?;
        let title = content
            .lines()
            .next()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| Error::other("Missing title"))?;
        let now = Timestamp::now().as_second();
        let id =
            self.runtime
                .block_on(async {
                    let mut tx = self.db.transaction().await?;
                    let rows = sql::query(
                "INSERT INTO threads (document, draft, updated, title, title_source, replied,
                                      parent_thread_id, parent_message_count, parent_decisions, parent_research)
                 SELECT document, '', (SELECT MAX(updated)+1 FROM threads), ?1, 'auto', 1, id, ?2, ?8,
                        (SELECT COALESCE(MAX(sequence), 0) FROM research)
                 FROM threads WHERE id = ?3 AND document IS ?4 AND draft = ?5
                 AND (SELECT COUNT(sequence) FROM review_items WHERE thread_id = ?3) = ?8
                 AND (SELECT COUNT(*) FROM messages WHERE thread_id = ?3) = ?2
                 AND EXISTS (SELECT 1 FROM messages WHERE thread_id = ?3
                             AND position = ?2-1 AND body = ?6 AND role = ?7)
                 RETURNING id",
            )
            .bind(title)
            .bind(parent.messages.len() as i64)
            .bind(parent.id)
            .bind_typed(parent.document.as_deref(), Type::Text)
            .bind(&parent.draft)
            .bind(&last.content)
            .bind(match last.role { Role::User => "user", Role::Assistant => "assistant" })
            .bind(parent.decision_count() as i64)
            .exec(&mut tx).await?;
                    let id: i64 = scalar(rows)?;
                    sql::query(
                        "UPDATE threads SET title = ?1, title_source = 'auto'
                        WHERE id = ?2 AND title_source IS NOT 'manual'",
                    )
                    .bind(parent_title)
                    .bind(parent.id)
                    .exec(&mut tx)
                    .await?;
                    MessageRow::create()
                        .thread_id(id)
                        .position(0_i64)
                        .role(Role::Assistant)
                        .body(&content)
                        .created_at(Some(now))
                        .exec(&mut tx)
                        .await?;
                    tx.commit().await?;
                    Ok::<_, toasty::Error>(id)
                })
                .map_err(Error::other)?;
        Ok(Thread {
            id,
            btw: None,
            document: parent.document.clone(),
            draft: String::new(),
            targets: HashMap::new(),
            research: HashMap::new(),
            messages: vec![Message {
                role: Role::Assistant,
                content,
                review: Vec::new(),
                skill: None,
                created_at: Some(now),
            }],
        })
    }

    /// Transcript navigation needs only the adjacent edges, never message bodies.
    pub fn branches(&self, id: i64) -> Result<Vec<(i64, Branch, String)>> {
        self.runtime
            .block_on(async {
                sql::query(
                    "SELECT id, parent_thread_id, parent_message_count, title FROM threads
                        WHERE parent_thread_id IS NOT NULL AND (id = ?1 OR parent_thread_id = ?1)
                        ORDER BY parent_message_count, id",
                )
                .bind(id)
                .exec(&mut self.db.clone())
                .await?
                .into_iter()
                .map(|row| {
                    let (child, thread, count, title) = <(i64, i64, i64, String)>::load(row)?;
                    Ok((child, Branch { thread, count: count as usize }, title))
                })
                .collect::<toasty::Result<_>>()
            })
            .map_err(Error::other)
    }

    /// Only the expanded side conversation needs a full transcript.
    pub fn side_chats(&self, parent: i64) -> Result<Vec<(i64, usize, String, usize)>> {
        let query = sql::query(
            "SELECT t.id, json_array_length(t.btw_snapshot, '$.snapshot'),
                    substr(coalesce(t.title, m.body, t.draft), 1, 120),
                    (SELECT count(*) FROM messages WHERE thread_id = t.id AND role = 'assistant')
             FROM threads t LEFT JOIN messages m ON m.thread_id = t.id AND m.position = 0
             WHERE t.btw_parent = ?1 ORDER BY t.id",
        )
        .bind(parent);
        self.runtime
            .block_on(query.exec(&mut self.db.clone()))
            .map_err(Error::other)?
            .into_iter()
            .map(|row| {
                let (id, at, title, replies) =
                    <(i64, i64, String, i64)>::load(row).map_err(Error::other)?;
                Ok((id, at as usize, title, replies as usize))
            })
            .collect()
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
                                btw_parent: t.btw_parent,
                                parent: t.parent_thread_id.zip(t.parent_message_count).map(
                                    |(thread, count)| Branch { thread, count: count as usize },
                                ),
                                document: t.document,
                                title: t.title.unwrap_or_else(|| title.to_owned()),
                                title_source: t.title_source,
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
            ) SELECT thread_id, position, CASE WHEN btw_parent IS NULL THEN preview ELSE 'BTW · ' || preview END
              FROM hits JOIN threads ON id = thread_id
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

    /// Decisions are immutable. Retrying a failed write never replays the editor operation.
    pub fn decide(&mut self, decision: Decision) -> Result<()> {
        let query = sql::query("UPDATE review_items SET accepted = ?4,
            sequence = COALESCE(sequence, (SELECT COALESCE(MAX(sequence), 0)+1 FROM review_items WHERE thread_id = ?1))
            WHERE thread_id = ?1 AND position = ?2 AND item = ?3 AND (accepted IS NULL OR accepted = ?4)
            RETURNING sequence")
            .bind(decision.thread)
            .bind(decision.position as i64)
            .bind(decision.item as i64)
            .bind(i64::from(decision.accepted));
        self.runtime
            .block_on(query.exec(&mut self.db))
            .and_then(scalar::<i64>)
            .map(|_| ())
            .map_err(Error::other)
    }

    pub fn save(&mut self, thread: &mut Thread) -> Result<()> {
        self.save_with_research(thread, &[])
    }

    /// Update an existing conversation without loading its last reply.
    pub fn save_draft(&mut self, thread: &Thread) -> Result<()> {
        let query = sql::query(
            "UPDATE threads SET draft = ?3, updated = (SELECT COALESCE(MAX(updated), 0) + 1 FROM threads)
             WHERE id = ?1 AND document IS ?2 RETURNING id",
        )
        .bind(thread.id)
        .bind_typed(thread.document.as_deref(), Type::Text)
        .bind(&thread.draft);
        self.runtime
            .block_on(query.exec(&mut self.db))
            .and_then(scalar::<i64>)
            .map(|_| ())
            .map_err(Error::other)
    }

    /// Save the transcript and replace only the indicated prompts' research.
    /// A missing or empty entry deletes that prompt's records.
    pub fn save_with_research(&mut self, thread: &mut Thread, positions: &[usize]) -> Result<()> {
        self.save_transcript(thread, positions, None)
    }

    pub fn save_turn(
        &mut self,
        thread: &mut Thread,
        turn: &str,
        peer: &str,
        metadata: &str,
    ) -> Result<()> {
        self.save_transcript(thread, &[], Some((turn, peer, metadata)))
    }

    /// Only completed owner turns, never resume handles, drafts or local sidebar chats.
    pub fn manuscript_history(
        &self,
        scope: &str,
        query: &str,
        page: u32,
    ) -> Result<Vec<(i64, i64, String, String)>> {
        self.manuscript_page(scope, query, page, None, false)
    }

    pub fn manuscript_page(
        &self,
        scope: &str,
        query: &str,
        page: u32,
        thread: Option<i64>,
        latest_only: bool,
    ) -> Result<Vec<(i64, i64, String, String)>> {
        let rows = sql::query(
            "SELECT m.thread_id, m.position,
                CASE WHEN ?5 AND t.title IS NOT NULL THEN t.title
                     ELSE substr(q.body, max(1, instr(q.body, ?2)), 80) END,
                substr(a.body, max(1, instr(a.body, ?2)), 100)
            FROM manuscript_turns m JOIN threads t ON t.id = m.thread_id
            JOIN messages q ON q.thread_id = m.thread_id AND q.position = m.position - 1
            JOIN messages a ON a.thread_id = m.thread_id AND a.position = m.position
            WHERE t.document = ?1 AND m.metadata IS NOT NULL
              AND (?4 = 0 OR m.thread_id = ?4)
              AND (?5 = 0 OR m.position = (SELECT max(position) FROM manuscript_turns
                    WHERE thread_id = m.thread_id AND metadata IS NOT NULL))
              AND (instr(q.body, ?2) OR instr(a.body, ?2))
            ORDER BY t.updated DESC, m.position DESC LIMIT 21 OFFSET ?3",
        )
        .bind(scope)
        .bind(query)
        .bind(i64::from(page) * 20)
        .bind(thread.unwrap_or_default())
        .bind(i64::from(latest_only));
        self.runtime
            .block_on(rows.exec(&mut self.db.clone()))
            .map_err(Error::other)?
            .into_iter()
            .map(|row| <(i64, i64, String, String)>::load(row).map_err(Error::other))
            .collect()
    }

    /// Explicit resume binds a fresh handle to a completed answer in this manuscript.
    /// Normal reads and feedback always require the handle's original caller.
    pub fn manuscript_turn(
        &mut self,
        scope: &str,
        turn: &str,
        peer: &str,
        resume: bool,
        selected: Option<[i64; 2]>,
    ) -> Result<Option<(i64, usize, String)>> {
        self.runtime.block_on(async {
            let [thread, position] = selected.unwrap_or_default();
            if resume {
                sql::query("INSERT INTO manuscript_turns(turn, peer, thread_id, position)
                    SELECT ?1, ?2, m.thread_id, m.position FROM manuscript_turns m
                    JOIN threads t ON t.id = m.thread_id WHERE t.document = ?3 AND m.metadata IS NOT NULL
                    AND (?4 = 0 OR (m.thread_id = ?4 AND m.position = ?5))
                    ORDER BY t.updated DESC, m.position DESC LIMIT 1 ON CONFLICT(turn) DO NOTHING")
                    .bind(turn).bind(peer).bind(scope).bind(thread).bind(position).exec(&mut self.db).await?;
            }
            let rows = sql::query("SELECT h.thread_id, h.position, m.metadata FROM manuscript_turns h
                JOIN threads t ON t.id = h.thread_id
                JOIN manuscript_turns m ON m.thread_id = h.thread_id AND m.position = h.position
                WHERE h.turn = ?1 AND h.peer = ?2 AND t.document = ?3 AND m.metadata IS NOT NULL
                AND (?4 = 0 OR (m.thread_id = ?4 AND m.position = ?5))")
                .bind(turn).bind(peer).bind(scope).bind(thread).bind(position).exec(&mut self.db).await?;
            rows.into_iter().next().map(|row| {
                let (id, position, metadata) = <(i64,i64,String)>::load(row)?;
                Ok::<_,toasty::Error>((id, position as usize, metadata))
            }).transpose()
        }).map_err(Error::other)
    }

    fn save_transcript(
        &mut self,
        thread: &mut Thread,
        positions: &[usize],
        turn: Option<(&str, &str, &str)>,
    ) -> Result<()> {
        // A streaming tail and Review decisions can change after the fork. Keep the
        // snapshot out of searchable messages and only serialize it on creation.
        let snapshot = thread
            .btw
            .as_ref()
            .filter(|_| thread.id == 0)
            .map(to_string)
            .transpose()?;
        thread.id = self
            .runtime
            .block_on(async {
                let mut tx = self.db.transaction().await?;
                // Allocate the save sequence and acquire SQLite's write lock in the same statement.
                let rows = sql::query(
                    "INSERT INTO threads (id, document, draft, updated)
                VALUES (NULLIF(?1, 0), ?2, ?3, (SELECT COALESCE(MAX(updated), 0) + 1 FROM threads))
                ON CONFLICT(id) DO UPDATE SET draft = excluded.draft, updated = excluded.updated
                    WHERE threads.document IS excluded.document RETURNING id",
                )
                .bind(thread.id)
                .bind_typed(thread.document.as_deref(), Type::Text)
                .bind(&thread.draft)
                .exec(&mut tx)
                .await?;
                let id: i64 = scalar(rows)?;
                if let (Some(aside), Some(snapshot)) = (&thread.btw, snapshot) {
                    let rows = sql::query(
                        "UPDATE threads SET btw_parent = ?1, btw_snapshot = ?2, replied = 1
                         WHERE id = ?3 AND EXISTS (SELECT 1 FROM threads p WHERE p.id = ?1
                         AND p.document IS threads.document AND p.btw_parent IS NULL AND p.id != ?3)
                         RETURNING id",
                    ).bind(aside.parent).bind(snapshot).bind(id).exec(&mut tx).await?;
                    let _: i64 = scalar(rows)?;
                }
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
                    if let Some(target) = thread.targets.get(&position) {
                        sql::query("INSERT INTO message_targets (thread_id, position, name) VALUES (?1, ?2, ?3)")
                            .bind(id).bind(position as i64).bind(target)
                            .exec(&mut tx).await?;
                    }
                }
                for &position in positions {
                    let records = thread.research.get(&position).map_or_default(Vec::as_slice);
                    if !records.is_empty()
                        && !thread.messages.get(position).is_some_and(|m| m.role == Role::User)
                    {
                        return Err(toasty::Error::invalid_statement("Expected a user prompt"));
                    }
                    let keys: Vec<_> = records.iter().map(|r| (r.attempt, &r.id)).collect();
                    sql::query("DELETE FROM research WHERE thread_id = ?1 AND position = ?2
                        AND (attempt, agent_id) NOT IN (SELECT value ->> 0, value ->> 1 FROM json_each(?3))")
                        .bind(id).bind(position as i64).bind(to_string(&keys).unwrap())
                        .exec(&mut tx).await?;
                    // Item is display order only. Moving a report must not move it
                    // past a handoff cutoff, but changing its contents must.
                    for (item, record) in records.iter().enumerate() {
                        sql::query("INSERT INTO research(thread_id, position, item, attempt, agent_id, record)
                            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                            ON CONFLICT(thread_id, position, attempt, agent_id) DO UPDATE SET
                                sequence = CASE WHEN research.record = excluded.record
                                    THEN research.sequence ELSE excluded.sequence END,
                                item = excluded.item, record = excluded.record
                            WHERE research.item != excluded.item OR research.record != excluded.record")
                            .bind(id).bind(position as i64).bind(item as i64)
                            .bind(record.attempt as i64).bind(&record.id)
                            .bind(to_string(record).unwrap()).exec(&mut tx).await?;
                    }
                }
                // Streaming tool calls append batches. Never rewrite earlier decisions.
                for (position, m) in thread.messages.iter().enumerate().skip(start.saturating_sub(1)) {
                    if m.review.is_empty() {
                        continue;
                    }
                    let saved = if position < start {
                        let rows = sql::query(
                            "SELECT COUNT(*) FROM review_items WHERE thread_id = ?1 AND position = ?2",
                        )
                        .bind(id).bind(position as i64).exec(&mut tx).await?;
                        scalar::<i64>(rows)? as usize
                    } else {
                        0
                    };
                    for (item, change) in m.review.iter().enumerate().skip(saved) {
                        sql::query("INSERT INTO review_items(thread_id, position, item, edits, path)
                                    VALUES (?1, ?2, ?3, ?4, ?5)")
                            .bind(id)
                            .bind(position as i64)
                            .bind(item as i64)
                            .bind(to_string(&change.edits).unwrap())
                            .bind_typed(change.path.as_deref(), Type::Text)
                            .exec(&mut tx)
                            .await?;
                    }
                }
                // A tool can finish after the first reply delta. Its provenance belongs to
                // the preceding user message even when the streaming tail is an assistant.
                for (position, message) in thread.messages.iter().enumerate().skip(start.saturating_sub(2)) {
                    if let Some(skill) = &message.skill {
                        sql::query("INSERT INTO skill_uses (thread_id, position, metadata) VALUES (?1, ?2, ?3)
                            ON CONFLICT(thread_id, position) DO UPDATE SET metadata = excluded.metadata
                            WHERE metadata != excluded.metadata")
                            .bind(id).bind(position as i64).bind(to_string(skill).unwrap())
                            .exec(&mut tx).await?;
                    }
                }
                if let Some((turn, peer, metadata)) = turn {
                    sql::query("INSERT INTO manuscript_turns(turn, peer, thread_id, position, metadata) VALUES (?1, ?2, ?3, ?4, ?5)")
                        .bind(turn).bind(peer).bind(id).bind(thread.messages.len() as i64 - 1).bind(metadata)
                        .exec(&mut tx).await?;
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
    pub side_conversation: bool,
    pub generation: Option<i64>,
    pub review_item: Option<i64>,
    pub decision: Option<String>,
    pub position: i64,
    pub role: Role,
    pub text: String,
    pub truncated: bool,
}

fn read_rows(session: &Path, query: Query) -> Result<Vec<Value>> {
    let mut uri = Url::from_file_path(absolute(path(session))?)
        .map_err(|()| Error::other("Invalid chat database path"))?;
    uri.set_query(Some("mode=ro"));
    run(async {
        let mut db = Db::builder()
            .build(Sqlite::open(uri.as_str()))
            .await
            .map_err(Error::other)?;
        query.exec(&mut db).await.map_err(Error::other)
    })
}

pub fn link_title(session: &Path, id: i64) -> Result<String> {
    let query = sql::query(
        "SELECT title, (SELECT body FROM messages WHERE thread_id = t.id AND role = 'user'
                        ORDER BY position LIMIT 1) FROM threads t WHERE id = ?1",
    )
    .bind(id);
    let row = read_rows(session, query)?
        .pop()
        .ok_or_else(|| Error::other("Chat not found"))?;
    let (title, first) = <(Option<String>, Option<String>)>::load(row).map_err(Error::other)?;
    Ok(title
        .or_else(|| first?.trim().lines().next().map(str::to_owned))
        .unwrap_or_else(|| format!("Chat {id}")))
}

pub fn has_conversation(session: &Path, document: &str) -> Result<bool> {
    if !path(session).try_exists()? {
        return Ok(false);
    }
    let query = sql::query(
        "SELECT 1 FROM threads t WHERE document = ?1 AND
        (draft != '' OR EXISTS (SELECT 1 FROM messages WHERE thread_id = t.id)) LIMIT 1",
    )
    .bind(document);
    Ok(!read_rows(session, query)?.is_empty())
}

// Keep the size limit in SQLite so a page never loads entire long replies.
fn excerpts(session: &Path, query: Query) -> Result<Vec<Excerpt>> {
    read_rows(session, query)?
        .into_iter()
        .map(|row| {
            let (conversation_id, position, role, text, more, generation, review_item, decision, aside) =
                <(i64, i64, Role, String, i64, Option<i64>, Option<i64>, Option<String>, i64)>::load(
                    row,
                )
                .map_err(Error::other)?;
            Ok(Excerpt {
                conversation_id,
                side_conversation: aside != 0,
                generation,
                review_item,
                decision,
                position,
                role,
                text,
                truncated: more != 0,
            })
        })
        .collect()
}

// Each edge supplies its own exclusive end. Position zero in a child is
// a generated brief, not evidence of the writer's original words.
const LINEAGE: &str = "WITH RECURSIVE chain(id, stop, decisions, cutoff, generation, seen) AS (
    SELECT ?1, NULL, NULL, NULL, 0, printf(',%d,', ?1)
    UNION ALL
    SELECT t.parent_thread_id, t.parent_message_count, t.parent_decisions, t.parent_research, c.generation + 1,
           c.seen || t.parent_thread_id || ','
    FROM chain c JOIN threads t ON t.id = c.id
    JOIN threads parent ON parent.id = t.parent_thread_id AND parent.document IS t.document
    WHERE t.parent_thread_id IS NOT NULL AND instr(c.seen, printf(',%d,', t.parent_thread_id)) = 0
), prior AS (
    SELECT m.*, c.generation, c.decisions, c.cutoff FROM chain c JOIN threads t ON t.id = c.id
    JOIN messages m ON m.thread_id = c.id
    WHERE (c.stop IS NULL OR m.position < c.stop) AND (t.parent_thread_id IS NULL OR m.position > 0)
), proposals AS (
    SELECT p.thread_id, p.position, p.role, p.generation, r.item+1 AS review_item, r.edits,
        CASE WHEN r.sequence IS NULL OR r.sequence > p.decisions THEN 'unrecorded'
             WHEN r.accepted THEN 'accepted' ELSE 'declined' END AS decision
    FROM prior p JOIN review_items r USING (thread_id, position)
)";

// Both listing and direct lookup check the captured workspace and every handoff
// in the same read-only statement. A report ID alone grants no access.
const REPORTS: &str = ", reports AS (
    SELECT r.*, p.generation FROM prior p JOIN research r USING (thread_id, position)
    WHERE EXISTS (SELECT 1 FROM threads WHERE id = ?1 AND document IS ?2)
      AND p.role = 'user' AND (p.cutoff IS NULL OR r.sequence <= p.cutoff)
      AND r.record ->> 'delivered' = 1 AND json_type(r.record, '$.outcome.Report') = 'text'
)";

pub struct ResearchSummary {
    pub research_id: i64,
    pub generation: i64,
    pub position: i64,
    pub attempt: i64,
    pub task: String,
    pub start: i64,
}

pub fn list_research(
    session: &Path,
    current: i64,
    document: Option<&str>,
    cursor: i64,
    limit: i64,
) -> Result<Vec<ResearchSummary>> {
    let query = sql::query(format!(
        "{LINEAGE}{REPORTS}
         SELECT sequence, generation, position, record ->> 'attempt',
                substr(record ->> 'task', 1, 400), record ->> 'start'
         FROM reports ORDER BY generation, sequence DESC LIMIT ?4 OFFSET ?3"
    ))
    .bind(current)
    .bind_typed(document, Type::Text)
    .bind(cursor)
    .bind(limit);
    read_rows(session, query)?
        .into_iter()
        .map(|row| {
            let (research_id, generation, position, attempt, task, start) =
                <(i64, i64, i64, i64, String, i64)>::load(row).map_err(Error::other)?;
            Ok(ResearchSummary {
                research_id,
                generation,
                position,
                attempt,
                task,
                start,
            })
        })
        .collect()
}

pub struct ResearchPage {
    pub task: String,
    pub report: String,
    pub sources: Vec<String>,
    pub citations: Vec<Citation>,
    pub truncated: bool,
}

pub fn read_research(
    session: &Path,
    current: i64,
    document: Option<&str>,
    research_id: i64,
    cursor: i64,
    size: i64,
) -> Result<Option<ResearchPage>> {
    let query = sql::query(format!(
        "{LINEAGE}{REPORTS}
         SELECT record ->> 'task', substr(record ->> '$.outcome.Report', ?4 + 1, ?5),
                record -> 'sources', record -> 'citations', length(record ->> '$.outcome.Report') - ?4 > ?5
         FROM reports WHERE sequence = ?3"
    ))
    .bind(current)
    .bind_typed(document, Type::Text)
    .bind(research_id)
    .bind(cursor)
    .bind(size);
    let Some(row) = read_rows(session, query)?.pop() else { return Ok(None) };
    let (task, report, sources, citations, more) =
        <(String, String, String, String, i64)>::load(row).map_err(Error::other)?;
    Ok(Some(ResearchPage {
        task,
        report,
        sources: from_str(&sources)?,
        citations: from_str(&citations)?,
        truncated: more != 0,
    }))
}

pub fn search_lineage(
    session: &Path,
    current: i64,
    query: &str,
    cursor: i64,
    limit: i64,
) -> Result<Vec<Excerpt>> {
    excerpts(
        session,
        sql::query(format!(
            "{LINEAGE}
        SELECT thread_id, position, role,
            substr(body, max(1, min(length(body) - 399, instr(body, ?2) - 120)), 400),
            length(body) > 400, generation, NULL AS review_item, NULL, 0 FROM prior WHERE instr(body, ?2) > 0
        UNION ALL
        SELECT thread_id, position, role, '', 0, generation, review_item, decision, 0 FROM proposals
        WHERE EXISTS (SELECT 1 FROM json_each(edits) WHERE instr(value ->> 'original', ?2) > 0
            OR instr(value ->> 'replacement', ?2) > 0)
        ORDER BY generation, position DESC, review_item LIMIT ?4 OFFSET ?3"
        ))
        .bind(current)
        .bind(query)
        .bind(cursor)
        .bind(limit),
    )
}

pub fn review_detail(
    session: &Path,
    current: i64,
    id: i64,
    position: i64,
    item: i64,
    cursor: i64,
    size: i64,
) -> Result<Vec<Excerpt>> {
    excerpts(
        session,
        sql::query(format!(
            "{LINEAGE}
        SELECT thread_id, position, role, substr(edits, ?5 + 1, ?6), length(edits) - ?5 > ?6,
            generation, review_item, decision, 0 FROM proposals
        WHERE thread_id = ?2 AND position = ?3 AND review_item = ?4"
        ))
        .bind(current)
        .bind(id)
        .bind(position)
        .bind(item)
        .bind(cursor)
        .bind(size),
    )
}

pub fn context(
    session: &Path,
    lineage: Option<i64>,
    id: i64,
    position: i64,
    radius: i64,
    cursor: i64,
    size: i64,
) -> Result<Vec<Excerpt>> {
    let (prefix, table, generation) =
        if lineage.is_some() { (LINEAGE, "prior", "generation") } else { ("", "messages", "NULL") };
    excerpts(
        session,
        sql::query(format!(
            "{prefix} SELECT thread_id, position, role, substr(body, ?5 + 1, ?6), length(body) - ?5 > ?6, {generation}, NULL, NULL,
            EXISTS (SELECT 1 FROM threads WHERE id = ?2 AND btw_parent IS NOT NULL)
         FROM {table} WHERE thread_id = ?2 AND position BETWEEN ?3 AND ?4 ORDER BY position",
        ))
        .bind(lineage.unwrap_or_default())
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
            length(m.body) > 400, NULL, NULL, NULL, t.btw_parent IS NOT NULL
         FROM threads t JOIN messages m ON m.thread_id = t.id
         WHERE t.id != ?2 AND t.document IN (SELECT value FROM json_each(?3)) AND instr(m.body, ?1) > 0
         ORDER BY t.updated DESC, m.position DESC LIMIT ?5 OFFSET ?4"
    ).bind(query).bind(exclude).bind(to_string(documents)?).bind(cursor).bind(limit))
}
