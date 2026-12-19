use sql::{query, statement};
#[cfg(test)]
use tempfile::Builder;
#[cfg(test)]
use tempfile::tempdir;

use super::*;

impl Store {
    fn execute(&self, sql: &str) -> Result<()> {
        self.runtime
            .block_on(statement(sql).exec(&mut self.db.clone()))
            .map_err(Error::other)?;
        Ok(())
    }
    fn changes(&self) -> Result<i64> {
        self.runtime
            .block_on(query("SELECT total_changes()").exec(&mut self.db.clone()))
            .and_then(scalar)
            .map_err(Error::other)
    }
}

#[test]
fn searching_never_creates_a_database_and_treats_wildcards_literally() -> Result<()> {
    let dir = Builder::new().prefix("原稿 # %").tempdir()?;
    let session = dir.path().join("session.sqlite");
    let documents = ["doc".to_owned()];
    let find = |query| search(&session, 0, &documents, query, 0, 10);
    assert!(find("雨").is_err());
    assert!(!path(&session).exists());

    let store = Store::open(&path(&session))?;
    store.execute("INSERT INTO threads (id, document, draft, updated) VALUES (1, 'doc', '', 1)")?;
    store.execute(
        "INSERT INTO messages VALUES (1, 0, 'user', '雨%_A', NULL), (1, 1, 'assistant', '雨の日A', NULL)",
    )?;
    let hits = find("雨%_A")?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].text, "雨%_A");
    assert!(find("雨%_a")?.is_empty());
    Ok(())
}

#[test]
fn sidebar_finds_literal_text_in_replies_and_unsent_drafts() -> Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("chat.sqlite"))?;
    store.execute("INSERT INTO threads (id, document, draft, updated) VALUES (1, 'doc', '', 1), (2, NULL, '草稿%_雨', 2)")?;
    store.execute(
        "INSERT INTO messages VALUES (1, 0, 'user', '雨', NULL), (1, 1, 'assistant', '明日%_雨です', NULL)",
    )?;
    let hits = store.find("%_雨")?;
    assert_eq!(hits.len(), 2);
    assert_eq!((hits[0].thread, hits[0].position), (2, None));
    assert_eq!((hits[1].thread, hits[1].position), (1, Some(1)));
    assert_eq!(hits[1].preview, "%_雨です");
    assert!(store.find("")?.is_empty());
    Ok(())
}

#[test]
fn resumes_stream_and_draft_in_save_order() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("chat.sqlite");
    let mut store = Store::open(&path)?;
    let mut chat = Thread {
        document: Some("日本語.md".into()),
        messages: vec![
            Message::new(Role::User, "こんにちは🌍"),
            Message::new(Role::Assistant, "返"),
        ],
        ..Thread::default()
    };
    store.save(&mut chat)?;
    let id = chat.id;
    assert_ne!(id, 0);
    let mut other = Thread {
        draft: "未送信\n📝".into(), ..Thread::default()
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
    chat.messages[1].content.push('事');
    chat.messages.push(Message::new(Role::User, "続けて"));
    let before = store.changes()?;
    store.save(&mut chat)?;
    assert_eq!(store.changes()? - before, 3);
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
    store.execute(
        "CREATE TRIGGER fail BEFORE INSERT ON messages
            BEGIN SELECT RAISE(ABORT, 'write failed'); END;",
    )?;
    let mut chat = Thread {
        messages: vec![Message::new(Role::User, "hello")],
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
    store.execute("PRAGMA ignore_check_constraints = ON")?;
    store.execute("INSERT INTO threads (id, document, draft, updated) VALUES (1, NULL, '', 1), (2, NULL, 'new', 2)")?;
    store.execute("INSERT INTO messages VALUES (1, 0, 'invalid', 'old', NULL)")?;
    assert_eq!(store.latest(None)?.unwrap().draft, "new");
    assert!(store.summaries().is_err());
    store.execute("UPDATE messages SET role = 'user'")?;
    store.execute("INSERT INTO messages VALUES (1, 1, 'invalid', 'unread reply', NULL)")?;
    assert_eq!(store.summaries()?[1].title, "old");
    assert!(store.load(1).is_err());
    Ok(())
}
