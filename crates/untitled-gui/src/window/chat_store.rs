use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, Result, Row, params};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::json;
use untitled_openai::{Message, Role};

#[derive(Serialize, JsonSchema)]
pub(super) struct ConversationPage {
    conversation_id: i64,
    messages: Vec<PastMessage>,
}

#[derive(Serialize, JsonSchema)]
struct PastMessage {
    position: i64,
    #[schemars(with = "String")]
    role: Role,
    text: String,
    next_cursor: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ConversationHit {
    conversation_id: i64,
    position: i64,
    #[schemars(with = "String")]
    role: Role,
    excerpt: String,
    truncated: bool,
}

pub struct Store(Connection);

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

fn read_role(role: &str) -> Result<Role> {
    match role {
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        _ => Err(rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            "invalid message role".into(),
        )),
    }
}

impl Store {
    pub fn context(path: &Path, id: i64, position: i64, radius: i64, cursor: i64) -> Result<ConversationPage> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut statement = db.prepare(
            "SELECT position, role, substr(body, ?4 + 1, 8192), length(body) - ?4 > 8192
             FROM messages WHERE thread_id = ?1 AND position BETWEEN ?2 AND ?3 ORDER BY position",
        )?;
        let radius = if cursor == 0 { radius } else { 0 };
        let messages = statement
            .query_map(params![id, position - radius, position.saturating_add(radius), cursor], |row| {
                let more = row.get::<_, bool>(3)?;
                Ok(PastMessage {
                    position: row.get(0)?,
                    role: read_role(row.get_ref(1)?.as_str()?)?,
                    text: row.get(2)?,
                    next_cursor: more.then(|| cursor + 8192),
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        if !messages.iter().any(|m| m.position == position) {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(ConversationPage { conversation_id: id, messages })
    }

    pub fn search(
        path: &Path,
        exclude: i64,
        documents: &[String],
        query: &str,
        cursor: i64,
    ) -> Result<Vec<ConversationHit>> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut statement = db.prepare(
            "SELECT t.id, m.position, m.role,
                    substr(m.body, max(1, min(length(m.body) - 399, instr(m.body, ?1) - 120)), 400),
                    length(m.body) > 400
             FROM threads t JOIN messages m ON m.thread_id = t.id
             WHERE t.id != ?2 AND t.document IN (SELECT value FROM json_each(?3)) AND instr(m.body, ?1) > 0
             ORDER BY t.updated DESC, m.position DESC LIMIT 11 OFFSET ?4",
        )?;
        statement
            .query_map(params![query, exclude, json!(documents).to_string(), cursor], |row| {
                Ok(ConversationHit {
                    conversation_id: row.get(0)?,
                    position: row.get(1)?,
                    role: read_role(row.get_ref(2)?.as_str()?)?,
                    excerpt: row.get(3)?,
                    truncated: row.get(4)?,
                })
            })?
            .collect()
    }

    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
            CREATE TABLE IF NOT EXISTS threads (
                id INTEGER PRIMARY KEY,
                document TEXT,
                draft TEXT NOT NULL,
                updated INTEGER NOT NULL UNIQUE
            );
            CREATE TABLE IF NOT EXISTS messages (
                thread_id INTEGER NOT NULL REFERENCES threads(id),
                position INTEGER NOT NULL,
                role TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
                body TEXT NOT NULL,
                PRIMARY KEY (thread_id, position)
            );",
        )?;
        Ok(Self(db))
    }

    pub fn latest(&self, document: Option<&str>) -> Result<Option<Thread>> {
        self.0
            .query_row(
                "SELECT id, document, draft FROM threads WHERE document IS ? ORDER BY updated DESC LIMIT 1",
                [document],
                |row| self.read_thread(row),
            )
            .optional()
    }

    pub fn load(&self, id: i64) -> Result<Thread> {
        self.0.query_row(
            "SELECT id, document, draft FROM threads WHERE id = ?",
            [id],
            |row| self.read_thread(row),
        )
    }

    fn read_thread(&self, row: &Row<'_>) -> Result<Thread> {
        let id = row.get(0)?;
        let messages = self
            .0
            .prepare("SELECT role, body FROM messages WHERE thread_id = ? ORDER BY position")?
            .query_map([id], |row| {
                Ok(Message {
                    role: read_role(row.get_ref(0)?.as_str()?)?,
                    content: row.get(1)?,
                })
            })?
            .collect::<Result<_>>()?;
        Ok(Thread {
            id,
            document: row.get(1)?,
            draft: row.get(2)?,
            messages,
        })
    }

    pub fn summaries(&self) -> Result<Vec<ThreadSummary>> {
        self.0
            .prepare(
                "SELECT m.role, t.id, t.document, COALESCE(m.body, t.draft), t.draft != ''
             FROM threads t LEFT JOIN messages m ON m.thread_id = t.id AND m.position = 0
             ORDER BY t.updated DESC",
            )?
            .query_map([], |row| {
                if let Some(role) = row.get_ref(0)?.as_str_or_null()? {
                    read_role(role)?;
                }
                let first = row.get_ref(3)?.as_str()?.trim();
                let title = first
                    .lines()
                    .find(|line| !line.is_empty() && !line.starts_with("> "))
                    .or_else(|| first.lines().next())
                    .unwrap_or("Untitled");
                Ok(ThreadSummary {
                    id: row.get(1)?,
                    document: row.get(2)?,
                    title: title.to_owned(),
                    has_draft: row.get(4)?,
                })
            })?
            .collect()
    }

    pub fn save(&mut self, thread: &mut Thread) -> Result<()> {
        let tx = self.0.transaction()?;
        // A sequence keeps rapid saves ordered even within a single clock tick.
        let id: i64 = tx.query_row(
            "INSERT INTO threads (id, document, draft, updated)
             VALUES (NULLIF(?, 0), ?, ?, (SELECT COALESCE(MAX(updated), 0) + 1 FROM threads))
             ON CONFLICT(id) DO UPDATE SET document = excluded.document,
                 draft = excluded.draft, updated = excluded.updated
             RETURNING id",
            params![thread.id, thread.document, thread.draft],
            |row| row.get(0),
        )?;

        // History is append-only except for the last, possibly streaming message.
        let last: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position), 0) FROM messages WHERE thread_id = ?",
            [id],
            |row| row.get(0),
        )?;
        {
            let mut write = tx.prepare(
                "INSERT INTO messages (thread_id, position, role, body) VALUES (?, ?, ?, ?)
                 ON CONFLICT(thread_id, position) DO UPDATE SET role = excluded.role,
                     body = excluded.body
                 WHERE role != excluded.role OR body != excluded.body",
            )?;
            for (position, message) in thread.messages.iter().enumerate().skip(last as usize) {
                let role = match message.role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                };
                write.execute(params![id, position as i64, role, message.content])?;
            }
        }
        tx.commit()?;
        thread.id = id;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumes_stream_and_draft_in_save_order() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.sqlite");
        let mut store = Store::open(&path)?;
        let mut chat = Thread {
            document: Some("日本語.md".into()),
            messages: vec![
                Message {
                    role: Role::User,
                    content: "こんにちは🌍".into(),
                },
                Message {
                    role: Role::Assistant,
                    content: "返".into(),
                },
            ],
            ..Thread::default()
        };
        store.save(&mut chat)?;
        let id = chat.id;
        assert_ne!(id, 0);
        let mut other = Thread {
            draft: "未送信\n📝".into(),
            ..Thread::default()
        };
        store.save(&mut other)?;
        drop(store);

        let mut store = Store::open(&path)?;
        let loaded = store.summaries()?;
        assert_eq!(loaded[0].title, "未送信");
        assert!(loaded[0].has_draft);
        assert_eq!(loaded[1].title, "こんにちは🌍");
        assert!(!loaded[1].has_draft);
        assert_eq!(store.load(loaded[1].id)?, chat);
        assert_eq!(store.latest(None)?.as_ref(), Some(&other));
        assert_eq!(store.latest(Some("日本語.md"))?.as_ref(), Some(&chat));
        assert!(store.latest(Some("unknown"))?.is_none());
        chat.messages[1].content.push_str("事");
        chat.messages.push(Message {
            role: Role::User,
            content: "続けて".into(),
        });
        let before = store.0.total_changes();
        store.save(&mut chat)?;
        assert_eq!(store.0.total_changes() - before, 3);
        assert_eq!(chat.id, id);
        assert_eq!(store.latest(Some("日本語.md"))?.as_ref(), Some(&chat));
        let loaded = store.summaries()?;
        assert_eq!(store.load(loaded[0].id)?, chat);
        assert_eq!(store.load(loaded[1].id)?, other);
        Ok(())
    }

    #[test]
    fn failed_message_write_rolls_back_new_thread() -> Result<()> {
        let mut store = Store::open(Path::new(":memory:"))?;
        store.0.execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON messages
            BEGIN SELECT RAISE(ABORT, 'write failed'); END;",
        )?;
        let mut chat = Thread {
            messages: vec![Message {
                role: Role::User,
                content: "hello".into(),
            }],
            ..Thread::default()
        };
        assert!(store.save(&mut chat).is_err());
        assert_eq!(chat.id, 0);
        assert!(store.latest(None)?.is_none());
        Ok(())
    }

    #[test]
    fn latest_skips_unrelated_messages_but_history_validates_roles() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        store.0.execute_batch(
            "PRAGMA ignore_check_constraints = ON;
            INSERT INTO threads VALUES (1, NULL, '', 1), (2, NULL, 'new', 2);
            INSERT INTO messages VALUES (1, 0, 'invalid', 'old');",
        )?;
        assert_eq!(store.latest(None)?.unwrap().draft, "new");
        assert!(store.summaries().is_err());
        store.0.execute_batch(
            "UPDATE messages SET role = 'user';
             INSERT INTO messages VALUES (1, 1, 'invalid', 'unread reply');",
        )?;
        assert_eq!(store.summaries()?[1].title, "old");
        assert!(store.load(1).is_err());
        Ok(())
    }
}
