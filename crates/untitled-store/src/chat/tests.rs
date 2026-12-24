use sql::{query, statement};
#[cfg(test)]
use tempfile::Builder;
#[cfg(test)]
use tempfile::tempdir;

use super::*;

#[test]
fn manuscript_history_excludes_drafts_other_documents_and_duplicate_handles() -> Result<()> {
    let dir = tempdir()?;
    let mut store = Store::open(&dir.path().join("chat.sqlite"))?;
    let mut thread = Thread {
        document: Some("manuscript:a".into()),
        draft: "秘密".into(),
        ..Default::default()
    };
    for n in 0..22 {
        thread.messages.push(Message::new(Role::User, format!("質問{n}")));
        thread
            .messages
            .push(Message::new(Role::Assistant, format!("答え{n}")));
        store.save_turn(&mut thread, &n.to_string(), "A", "{}")?;
    }
    let selected = Some([thread.id, 1]);
    assert!(
        store
            .manuscript_turn("manuscript:b", "fresh", "B", true, selected)?
            .is_none()
    );
    assert_eq!(
        store
            .manuscript_turn("manuscript:a", "fresh", "B", true, selected)?
            .unwrap()
            .1,
        1
    );
    assert!(
        store
            .manuscript_turn("manuscript:a", "fresh", "B", true, Some([thread.id, 3]))?
            .is_none()
    );
    assert!(store.manuscript_history("manuscript:b", "", 0)?.is_empty());
    assert!(store.manuscript_history("manuscript:a", "秘密", 0)?.is_empty());
    assert_eq!(store.manuscript_history("manuscript:a", "質問21", 0)?[0].1, 43);
    assert_eq!(store.manuscript_history("manuscript:a", "答え0", 0)?.len(), 1);
    assert_eq!(store.manuscript_history("manuscript:a", "", 1)?.len(), 2);
    assert!(store.manuscript_title_context("manuscript:b", thread.id).is_err());
    thread.messages.push(Message::new(Role::User, "未完"));
    store.save(&mut thread)?;
    let (title, context) = store.manuscript_title_context("manuscript:a", thread.id)?;
    assert_eq!(title, "質問21");
    assert!(context.draft.is_empty());
    assert_eq!(context.messages.len(), 8);
    assert_eq!(context.messages[0].content, "質問18");
    assert_eq!(context.messages[7].content, "答え21");
    store.rename_manuscript_thread("manuscript:a", thread.id, "春")?;
    assert_eq!(store.manuscript_title_context("manuscript:a", thread.id)?.0, "春");
    Ok(())
}

impl Store {
    fn drop_research_schema(&self) -> Result<()> {
        self.execute("DROP TABLE manuscript_turns")?;
        self.execute("DROP TABLE research")?;
        self.execute("ALTER TABLE threads DROP COLUMN parent_research")
    }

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

fn report(attempt: usize) -> ResearchRecord {
    ResearchRecord {
        attempt,
        id: format!("agent-{attempt}"),
        task: "private task".into(),
        web: true,
        forked: false,
        start: 1234,
        finish: Some(5678),
        sources: vec!["source".into()],
        citations: vec![Citation {
            url: "https://example.org".into(),
            title: "資料".into(),
        }],
        outcome: ResearchOutcome::Report("private report".into()),
        delivered: true,
    }
}

#[test]
fn research_saves_are_atomic_selective_and_separate_from_messages() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("chat.sqlite");
    let mut store = Store::open(&db)?;
    let mut thread = Thread {
        messages: vec![Message::new(Role::User, "prompt"), Message::new(Role::Assistant, "reply")],
        research: HashMap::from([(0, vec![report(1)]), (1, vec![report(2)])]),
        ..Default::default()
    };
    assert!(store.save_with_research(&mut thread, &[0, 1]).is_err());
    assert!(store.summaries()?.is_empty());
    thread.research.remove(&1);
    thread.messages.push(Message::new(Role::User, "next"));
    thread.research.insert(
        2,
        vec![ResearchRecord {
            outcome: ResearchOutcome::Running,
            finish: None,
            delivered: false,
            ..report(3)
        }],
    );
    store.save_with_research(&mut thread, &[0, 2])?;
    drop(store);
    let mut store = Store::open(&db)?;
    let changes = store.changes()?;
    let restored = store.load(thread.id)?;
    assert_eq!(restored.research[&2][0].outcome, ResearchOutcome::Interrupted);
    assert_eq!(restored.research[&0], vec![report(1)]);
    assert_eq!(store.changes()?, changes);
    assert!(store.find("private")?.is_empty());
    assert!(search_lineage(&db, thread.id, "private", 0, 10)?.is_empty());
    assert!(!to_string(&Aside::fork(&restored))?.contains("private"));
    thread.research.clear();
    store.save(&mut thread)?;
    assert_eq!(store.load(thread.id)?, restored);
    store.save_with_research(&mut thread, &[0])?;
    let remaining = store.load(thread.id)?.research;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[&2], restored.research[&2]);
    Ok(())
}

#[test]
fn deleting_first_research_record_keeps_surviving_handoff_ids() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("chat.sqlite");
    let mut store = Store::open(&db)?;
    let mut parent = Thread {
        messages: vec![Message::new(Role::User, "prompt")],
        research: HashMap::from([(
            0,
            vec![report(1), ResearchRecord { id: "other".into(), ..report(1) }, report(2)],
        )]),
        ..Default::default()
    };
    store.save_with_research(&mut parent, &[0])?;
    let child = store.handoff(&parent, "parent", "child".into())?;
    let ids = || -> Result<Vec<_>> {
        Ok(list_research(&db, child.id, None, 0, 10)?
            .into_iter()
            .map(|r| r.research_id)
            .collect())
    };
    let before = ids()?;
    assert_eq!(before.len(), 3);
    parent.research.get_mut(&0).unwrap().remove(0);
    store.save_with_research(&mut parent, &[0])?;
    assert_eq!(store.load(parent.id)?, parent);
    assert_eq!(ids()?, before[..2]);
    for (index, id) in before.into_iter().enumerate() {
        assert_eq!(read_research(&db, child.id, None, id, 0, 100)?.is_some(), index < 2);
    }
    Ok(())
}

#[test]
fn research_visibility_stops_at_each_handoff_even_for_late_delivery_and_retries() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("chat.sqlite");
    let mut store = Store::open(&db)?;
    let mut root = Thread {
        document: Some("doc".into()),
        messages: vec![Message::new(Role::User, "prompt")],
        research: HashMap::from([(
            0,
            vec![
                report(1),
                ResearchRecord { delivered: false, ..report(2) },
                ResearchRecord {
                    outcome: ResearchOutcome::Failed("error".into()),
                    ..report(3)
                },
            ],
        )]),
        ..Default::default()
    };
    let list = |id| list_research(&db, id, Some("doc"), 0, 10);
    let read = |id, key| read_research(&db, id, Some("doc"), key, 0, 100);
    store.save_with_research(&mut root, &[0])?;
    let mut child = store.handoff(&root, "root", "child".into())?;
    assert_eq!(list(root.id)?.len(), 1);
    let key = list(root.id)?[0].research_id;
    assert!(read(root.id, key + 1)?.is_none());
    assert!(read(root.id, key + 2)?.is_none());
    let records = root.research.get_mut(&0).unwrap();
    records[1].delivered = true;
    records.push(report(4));
    root.messages.push(Message::new(Role::User, "later"));
    root.research.insert(1, vec![report(5)]);
    store.save_with_research(&mut root, &[0, 1])?;
    child.messages.push(Message::new(Role::User, "child prompt"));
    child.research.insert(1, vec![report(6)]);
    store.save_with_research(&mut child, &[1])?;
    let leaf = store.handoff(&child, "child", "leaf".into())?;
    let visible = list(leaf.id)?;
    assert_eq!(
        visible.iter().map(|r| (r.generation, r.attempt)).collect::<Vec<_>>(),
        [(1, 6), (2, 1)]
    );
    assert!(read(leaf.id, key)?.is_some());
    assert!(read_research(&db, leaf.id, Some("other"), key, 0, 100)?.is_none());
    assert_eq!(list(root.id)?.len(), 4);
    for record in list(root.id)? {
        assert_eq!(read(leaf.id, record.research_id)?.is_some(), record.research_id == key);
    }
    store.execute(&format!("UPDATE threads SET document = 'other' WHERE id = {}", child.id))?;
    assert!(list(leaf.id)?.is_empty());
    assert!(read(leaf.id, key)?.is_none());
    Ok(())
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
    store.execute("ALTER TABLE review_items DROP COLUMN path")?;
    store.drop_research_schema()?;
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
    store.drop_research_schema()?;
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
fn streamed_project_reviews_append_without_overwriting_decisions() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("chat.sqlite");
    let mut store = Store::open(&db)?;
    let change = |path: &str, replacement: &str| ReviewItem {
        path: Some(path.into()),
        edits: vec![Edit {
            original: "雨".into(),
            replacement: replacement.into(),
        }],
        accepted: None,
    };
    let mut reply = Message::new(Role::Assistant, "Suggestions");
    reply.review.push(change("one.md", "雪"));
    let mut thread = Thread { messages: vec![reply], ..Default::default() };
    store.save(&mut thread)?;
    assert_eq!(store.load(thread.id)?, thread);
    store.decide(Decision {
        thread: thread.id,
        position: 0,
        item: 0,
        accepted: true,
    })?;
    thread.messages[0].review.push(change("draft/two.md", "霧"));
    store.save(&mut thread)?;
    drop(store);

    thread.messages[0].review[0].accepted = Some(true);
    assert_eq!(Store::open(&db)?.load(thread.id)?, thread);
    let hits = search_lineage(&db, thread.id, "霧", 0, 10)?;
    assert_eq!(hits[0].review_item, Some(2));
    let detail = review_detail(&db, thread.id, thread.id, 0, 1, 0, 1024)?;
    assert_eq!(detail[0].decision.as_deref(), Some("accepted"));
    assert_eq!(detail[0].text, to_string(&thread.messages[0].review[0].edits)?);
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
            path: None,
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
    store.execute("ALTER TABLE review_items DROP COLUMN path")?;
    store.drop_research_schema()?;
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
