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
fn skills_follow_the_request_across_streaming_saves_and_reopening() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("chat.sqlite");
    let mut store = Store::open(&db)?;
    let mut thread = Thread::default();
    for automatic in [false, true] {
        let at = thread.messages.len();
        thread.messages.push(Message::new(Role::User, "依頼"));
        store.save(&mut thread)?;
        thread.messages.push(Message::new(Role::Assistant, "返答"));
        store.save(&mut thread)?;
        thread.messages[at].skill = Some(SkillUse {
            name: "tighten".into(),
            automatic,
            resources: vec!["references/例.md".into()],
        });
        store.save(&mut thread)?;
    }
    drop(store);
    assert_eq!(Store::open(&db)?.load(thread.id)?, thread);
    Ok(())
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
fn side_chat_search_returns_only_the_branch_within_document_scope() -> Result<()> {
    let dir = tempdir()?;
    let session = dir.path().join("session.sqlite");
    let mut store = Store::open(&path(&session))?;
    let mut main = Thread {
        document: Some("港".into()),
        messages: vec![Message::new(Role::User, "手帳")],
        targets: HashMap::from([(0, "港.md".into())]),
        ..Default::default()
    };
    store.save(&mut main)?;
    store.execute("ALTER TABLE threads DROP COLUMN btw_parent")?;
    store.execute("ALTER TABLE threads DROP COLUMN btw_snapshot")?;
    store.execute("PRAGMA user_version=7")?;
    drop(store);
    let mut store = Store::open(&path(&session))?;
    assert_eq!(store.load(main.id)?, main);
    let mut side = Thread {
        document: Some("別の原稿".into()),
        btw: Some(Aside::fork(&main)),
        messages: vec![Message::new(Role::User, "伏線")],
        ..Default::default()
    };
    assert!(store.save(&mut side).is_err());
    assert_eq!(store.summaries()?.len(), 1);
    side.document.clone_from(&main.document);
    store.save(&mut side)?;
    assert_eq!(store.load(side.id)?, side);
    assert_eq!(store.side_chats(main.id)?[0].1, 1);
    let find = |doc: &str, query| search(&session, main.id, &[doc.to_owned()], query, 0, 10);
    assert!(find("別の原稿", "伏線")?.is_empty());
    assert!(find("港", "手帳")?.is_empty());
    let hits = find("港", "伏線")?;
    assert_eq!(hits.len(), 1);
    assert!(hits[0].side_conversation);
    assert!(context(&session, None, side.id, 0, 0, 0, 100)?[0].side_conversation);
    assert!(search_lineage(&session, main.id, "伏線", 0, 10)?.is_empty());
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
fn handoff_is_atomic_and_rejects_stale_parents() -> Result<()> {
    let mut store = Store::open(Path::new(":memory:"))?;
    let mut parent = Thread {
        document: Some("doc".into()),
        draft: "下書き".into(),
        messages: vec![Message::new(Role::User, "雨")],
        ..Default::default()
    };
    store.save(&mut parent)?;
    store.set_title(parent.id, "仮題", false)?;
    store.execute(
        "CREATE TRIGGER fail BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'full'); END;",
    )?;
    let publish =
        |store: &mut Store, parent: &Thread| store.handoff(parent, "親", "子\n\n概要".into());
    assert!(publish(&mut store, &parent).is_err());
    store.execute("DROP TRIGGER fail")?;
    assert_eq!(store.summaries()?[0].title, "仮題");
    assert_eq!(store.load(parent.id)?, parent);
    let stale = store.load(parent.id)?;
    parent.messages[0].content.push('音');
    store.save(&mut parent)?;
    assert!(publish(&mut store, &stale).is_err());
    assert_eq!(store.summaries()?.len(), 1);
    let child = publish(&mut store, &parent)?;
    assert_eq!(child, store.latest(Some("doc"))?.unwrap());
    assert!(!store.claim_initial_title(child.id)?);
    let rows = store.summaries()?;
    assert_eq!(rows[0].title, "子");
    assert_eq!(rows[1].title, "親");
    assert_eq!(rows[0].parent, Some(Branch { thread: parent.id, count: 1 }));
    store.set_title(parent.id, "確定", true)?;
    parent.messages.push(Message::new(Role::Assistant, "後日"));
    store.save(&mut parent)?;
    publish(&mut store, &parent)?;
    assert_eq!(store.summaries()?[1].title, "確定");
    assert_eq!(store.load(parent.id)?, parent);
    let edges = store.branches(parent.id)?;
    assert_eq!((edges[0].1.count, edges[1].1.count), (1, 2));
    Ok(())
}

#[test]
fn review_migration_does_not_infer_decisions_or_rewrite_briefs() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("chat.sqlite");
    let mut store = Store::open(&db)?;
    let mut parent = Thread {
        document: Some("doc".into()),
        messages: vec![Message::new(Role::Assistant, "Sent suggestions to Review.")],
        ..Default::default()
    };
    store.save(&mut parent)?;
    let child = store.handoff(&parent, "原稿", "旧版\n概要".into())?;
    let edges = store.branches(parent.id)?;
    store.execute("ALTER TABLE threads DROP COLUMN btw_parent")?;
    store.execute("ALTER TABLE threads DROP COLUMN btw_snapshot")?;
    store.execute("DROP TABLE skill_uses")?;
    store.execute("DROP TABLE review_items")?;
    store.execute("ALTER TABLE threads DROP COLUMN parent_decisions")?;
    store.execute("PRAGMA user_version=4")?;
    drop(store);
    for _ in 0..2 {
        let store = Store::open(&db)?;
        assert_eq!(store.load(parent.id)?, parent);
        assert_eq!(store.load(child.id)?, child);
        assert_eq!(store.branches(parent.id)?, edges);
    }
    Ok(())
}

#[test]
fn review_and_receipt_commit_together_and_survive_stream_replacement() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("chat.sqlite");
    let mut store = Store::open(&db)?;
    let mut reply = Message::new(Role::Assistant, "Sent suggestions to Review.");
    reply.review = vec![
        ReviewItem {
            edits: vec![Edit { original: "雨".into(), replacement: "雪".into() }],
            accepted: None
        };
        2
    ];
    let mut thread = Thread {
        document: Some("A".into()),
        messages: vec![reply],
        ..Default::default()
    };
    store.execute("CREATE TRIGGER fail BEFORE INSERT ON review_items WHEN NEW.item = 1 BEGIN SELECT RAISE(ABORT, 'full'); END;")?;
    assert!(store.save(&mut thread).is_err());
    assert!(store.latest(Some("A"))?.is_none());
    store.execute("DROP TRIGGER fail")?;
    store.save(&mut thread)?;
    thread.messages[0].content = "提案しました".into();
    store.save(&mut thread)?;
    store.execute("ALTER TABLE threads DROP COLUMN btw_parent")?;
    store.execute("ALTER TABLE threads DROP COLUMN btw_snapshot")?;
    store.execute("DROP TABLE skill_uses")?;
    store.execute("PRAGMA user_version=5")?;
    drop(store);
    let mut store = Store::open(&db)?;
    assert_eq!(store.load(thread.id)?, thread);
    thread.document = Some("B".into());
    assert!(store.save(&mut thread).is_err());
    assert!(store.latest(Some("B"))?.is_none());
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
