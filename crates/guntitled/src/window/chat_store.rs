use std::path::Path;

use rusqlite::{Connection, Result, params};

pub struct Store(Connection);

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Thread {
    pub id: i64,
    pub document: Option<String>,
    pub draft: String,
    pub messages: Vec<(String, String)>,
}

impl Store {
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

    pub fn load(&self) -> Result<Vec<Thread>> {
        let mut threads = self
            .0
            .prepare("SELECT id, document, draft FROM threads ORDER BY updated DESC")?;
        let mut messages = self
            .0
            .prepare("SELECT role, body FROM messages WHERE thread_id = ? ORDER BY position")?;
        threads
            .query_map([], |row| {
                let id = row.get(0)?;
                Ok(Thread {
                    id,
                    document: row.get(1)?,
                    draft: row.get(2)?,
                    messages: messages
                        .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
                        .collect::<Result<_>>()?,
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
            for (position, (role, body)) in thread.messages.iter().enumerate().skip(last as usize) {
                write.execute(params![id, position as i64, role, body])?;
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
                ("user".into(), "こんにちは🌍".into()),
                ("assistant".into(), "返".into()),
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
        let loaded = store.load()?;
        assert_eq!(loaded[0], other);
        assert_eq!(loaded[1], chat);
        chat.messages[1].1.push_str("事");
        chat.messages.push(("user".into(), "続けて".into()));
        let before = store.0.total_changes();
        store.save(&mut chat)?;
        assert_eq!(store.0.total_changes() - before, 3);
        assert_eq!(chat.id, id);
        assert_eq!(store.load()?, [chat, other]);
        Ok(())
    }

    #[test]
    fn invalid_role_rolls_back_new_thread() -> Result<()> {
        let mut store = Store::open(Path::new(":memory:"))?;
        let mut chat = Thread {
            messages: vec![("invalid".into(), String::new())],
            ..Thread::default()
        };
        assert!(store.save(&mut chat).is_err());
        assert_eq!(chat.id, 0);
        assert!(store.load()?.is_empty());
        Ok(())
    }
}
