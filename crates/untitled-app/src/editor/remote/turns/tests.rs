#[cfg(test)]
use std::fs::create_dir;
#[cfg(test)]
use std::fs::write;

#[cfg(test)]
use blake3::hash;
#[cfg(test)]
use commits::Review;
#[cfg(test)]
use owner::project_id;

use super::*;
#[cfg(test)]
use crate::test_support::temp_project;

#[test]
fn sidebar_lookups_and_approvals_do_not_cross_workspaces() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir(&root)?;
    write(root.join("a.md"), "春")?;
    let project = project_id(&root);
    let mut owner = Session::open_locked(&dir.path().join("owner.sqlite"), vec![root], |_| {})?;
    let mut client = Session::open_locked(&dir.path().join("client.sqlite"), vec![], |_| {})?;
    client.receive(
        Call::background_for("peer", Op::Projects, Args::Empty {}),
        json!([{"id":project,"name":"book","recent":false}]),
    )?;
    client.remote_read(client.network.projects[0].id.clone(), "a.md", 0)?;
    let read = client.network.queue.pop_front().unwrap();
    let document = owner.serve_project_for(Some("client"), "read", &read.wire()?)?;
    client.receive(read, document)?;
    let old = client.manuscript_lookup(Some(("spring", 0, true)))?;
    let first = client.network.queue.pop_front().unwrap();
    let suggestion = client.suggest_manuscript_title(17)?;
    let suggest = client.network.queue.pop_front().unwrap();
    assert!(matches!(suggest.args.ed().unwrap().request, EdRequest::Suggest { thread: 17 }));
    assert_eq!(suggest.args.path(), "a.md");
    assert!(suggest.wire()?.get("text").is_none());
    let saved = client.rename_manuscript_thread(17, "春", 2)?;
    assert!(!client.finish_manuscript(suggest, Ok(EdReply::Title("late".into()))));
    assert!(suggestion.try_recv().is_err());
    let rename = client.network.queue.pop_front().unwrap();
    assert!(matches!(
        rename.args.ed().unwrap().request,
        EdRequest::Rename { thread: 17, page: 2, .. }
    ));
    assert_eq!(rename.args.path(), "a.md");
    let rows = vec![(17, 1, "春".into(), "reply".into())];
    assert!(client.finish_manuscript(rename, Ok(EdReply::Page(rows))));
    let EdReply::Page(saved) = saved.try_recv().unwrap()? else { panic!() };
    assert_eq!(saved[0].2, "春");
    let empty = client.manuscript_lookup(None)?;
    let skills = client.network.queue.pop_front().unwrap();
    assert!(client.finish_manuscript(skills, Ok(serde_json::from_str("[]")?)));
    assert!(matches!(empty.try_recv().unwrap()?, EdReply::Skills(rows) if rows.is_empty()));
    let current = client.manuscript_lookup(None)?;
    let skills = client.network.queue.pop_front().unwrap();
    assert!(!client.finish_manuscript(first, Ok(EdReply::Page(vec![]))));
    assert!(old.try_recv().is_err());
    let review = client.owner_review("season")?;
    let call = client.network.queue.pop_front().unwrap();
    client.finish_call(
        call,
        Ok(Response::Review(Review {
            display: "changes".into(),
            state: Some("bound".into()),
        })),
    );
    let approval = review.try_recv().unwrap()?;
    client.switch_to_workspace(WorkspaceId::Scratch);
    assert!(!client.finish_manuscript(skills, Ok(EdReply::Skills(vec![]))));
    assert!(current.try_recv().is_err());
    assert!(approval.answer(&mut client, true).is_err());
    assert!(client.network.queue.iter().all(|c| c.tool != Op::AnswerCommit));
    Ok(())
}

#[test]
fn project_approval_stays_in_one_tab_and_feedback_goes_to_the_origin() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir(&root)?;
    for name in ["a.md", "b.md", "c.md", "d.md"] {
        write(root.join(name), "春!")?;
    }
    let project = project_id(&root);
    let mut owner =
        Session::open_locked(&dir.path().join("owner.sqlite"), vec![root.clone()], |_| {})?;
    let mut client = Session::open_locked(&dir.path().join("client.sqlite"), vec![], |_| {})?;
    client.receive(
        Call::background_for("peer", Op::Projects, Args::Empty {}),
        json!([{"id":project,"name":"book","recent":false}]),
    )?;
    let target = client.network.projects[0].id.clone();
    let mut open = |s: &mut Session, path| -> Result<()> {
        s.remote_read(target.clone(), path, 0)?;
        let read = s.network.queue.pop_front().unwrap();
        let document =
            owner.serve_project_for(Some("client"), read.tool.method(), &read.wire()?)?;
        s.receive(read, document)?;
        Ok(())
    };
    open(&mut client, "a.md")?;
    let file = |item: usize, path: &str, text: &str| FileReview {
        item,
        path: path.into(),
        digest: hash(text.as_bytes()).to_string(),
        change: Suggestion {
            item: 0,
            reason: "season".into(),
            edits: vec![(0..3, "夏".into())],
        },
    };
    client.ask_from_sidebar("edit these files")?;
    let call = client.network.queue.pop_front().unwrap();
    let turn = call.args.ed().unwrap().turn.clone();
    client.finish_manuscript(
        call,
        Ok(EdReply::Update(Box::new(Update {
            done: true,
            delta: "review".into(),
            files: Some(vec![
                file(0, "a.md", "春!"),
                file(2, "b.md", "春!"),
                file(3, "c.md", "春?"),
                file(4, "d.md", "春!"),
            ]),
            ..Default::default()
        }))),
    );
    assert_eq!(client.active().buffer.text(), "春!");
    client.proposal_command(Builtin::Accept, "all")?;
    assert_eq!(client.active().buffer.text(), "夏!");
    assert!(client.active().buffer.dirty);
    let accepted = client.network.queue.pop_front().unwrap();
    assert!(matches!(
        accepted.args.ed().unwrap().request,
        EdRequest::Decide { item: 0, accepted: true }
    ));
    assert!(client.network.queue.is_empty());
    open(&mut client, "b.md")?;
    assert!(client.present_manuscript());
    client.proposal_command(Builtin::Decline, "")?;
    assert_eq!(client.active().buffer.text(), "春!");
    let declined = client.network.queue.pop_front().unwrap();
    let declined = declined.args.ed().unwrap();
    assert_eq!(declined.file.path, "a.md");
    assert_eq!(declined.turn, turn);
    assert!(matches!(declined.request, EdRequest::Decide { item: 2, accepted: false }));
    open(&mut client, "c.md")?;
    assert!(client.present_manuscript());
    assert!(client.network.proposal.is_none());
    assert!(client.active().msg.contains("differs"));
    open(&mut client, "d.md")?;
    assert!(client.present_manuscript());
    let (approval, _, _) = client.take_manuscript_review().unwrap();
    assert!(approval.current(&client));
    client.active().replace(3, 4, "?");
    assert!(!approval.current(&client));
    assert!(client.network.queue.is_empty());
    assert_eq!(std::fs::read_to_string(root.join("a.md"))?, "春!");
    Ok(())
}

#[test]
fn only_unconfirmed_review_decisions_retry_after_restart() -> Result<()> {
    let dir = temp_project()?;
    let db = dir.path().join("client.sqlite");
    let root = dir.path().join("book");
    create_dir(&root)?;
    write(root.join("draft.md"), "春")?;
    let project = project_id(&root);
    let mut owner = Session::open_locked(&dir.path().join("owner.sqlite"), vec![root], |_| {})?;
    let mut client = Session::open_locked(&db, vec![], |_| {})?;
    let projects = || Call::background_for("peer", Op::Projects, Args::Empty {});
    let listing = json!([{"id":project,"name":"book","recent":false}]);
    client.receive(projects(), listing.clone())?;
    let target = client.network.projects[0].id.clone();
    client.remote_read(target.clone(), "draft.md", 0)?;
    let read = client.network.queue.pop_front().unwrap();
    let document = owner.serve_project_for(Some("client"), read.tool.method(), &read.wire()?)?;
    client.receive(read, document)?;
    let turn = Uuid::now_v7().to_string();
    client.manuscript_decision(&turn, "draft.md", 1, true);
    client.manuscript_decision(&turn, "draft.md", 3, false);
    let accepted = client.network.queue.pop_front().unwrap();
    let declined = client.network.queue.pop_front().unwrap();
    client.finish_manuscript(accepted, Ok(EdReply::Empty));
    client.finish_call(declined, Err(ErrorKind::TimedOut.into()));
    client.persist(&db)?;
    drop(client);

    let mut client = Session::open_locked(&db, vec![], |_| {})?;
    client.receive(projects(), json!([]))?;
    assert!(client.network.queue.is_empty());
    client.receive(projects(), listing.clone())?;
    assert!(
        client
            .ask_manuscript(target.clone(), "draft.md".into(), "/resume")
            .is_err()
    );
    let retry = client.network.queue.pop_front().unwrap();
    assert_eq!(retry.tool, Op::Ed);
    assert_eq!(retry.peer, "peer");
    assert_eq!(
        retry.wire()?,
        json!({"project":project,"path":"draft.md","turn":turn,
            "operation":"decide","item":3,"accepted":false})
    );
    assert!(client.network.queue.is_empty());
    client.finish_manuscript(retry, Ok(EdReply::Empty));
    client.persist(&db)?;
    drop(client);

    let mut client = Session::open_locked(&db, vec![], |_| {})?;
    client.receive(projects(), listing)?;
    assert!(client.network.queue.is_empty());
    client.ask_manuscript(target, "draft.md".into(), "/resume")?;
    Ok(())
}

#[test]
fn manuscript_accept_maps_selection_and_undoes_one_suggestion_at_a_time() -> Result<()> {
    let dir = temp_project()?;
    let file = dir.path().join("draft.md");
    write(&file, "春夏秋冬!")?;
    let mut s = Session::open_locked(&dir.path().join("client.sqlite"), vec![file], |_| {})?;
    let target = s.workspace_id().clone();
    let ed = s.active();
    let doc = ed.buffer.document();
    ed.buffer.set_selection(&doc, helix_core::Selection::single(2, 1));
    let turn = Stream {
        id: Uuid::now_v7(),
        local_path: ed.path.clone(),
        path: "draft.md".into(),
        target,
        document: ed.persistent_document_id().unwrap().into(),
        original: ed.buffer.snapshot(),
        prompt: String::new(),
        reply: String::new(),
        sidebar: true,
        allow_project: false,
    };
    let changes = vec![
        Suggestion {
            item: 1,
            reason: "seasons".into(),
            edits: vec![(6..9, String::new()), (0..0, "初".into())],
        },
        Suggestion {
            item: 3,
            reason: "summer".into(),
            edits: vec![(3..6, "真夏".into())],
        },
        Suggestion {
            item: 4,
            reason: "end".into(),
            edits: vec![(12..13, "。".into())],
        },
    ];
    s.focus_conversation(turn.target.clone(), turn.document.clone(), false);
    s.network.conversations[0].waiting = Some((turn, changes));
    assert!(s.present_manuscript());
    s.proposal_command(Builtin::Accept, "")?;
    s.active().close_picker();
    assert_eq!(s.active().buffer.text(), "初春夏冬!");
    assert_eq!(s.active().buffer.spans.ranges.as_slice(), &[(9, 6)]);
    s.proposal_command(Builtin::Accept, "")?;
    s.active().close_picker();
    assert_eq!(s.active().buffer.text(), "初春真夏冬!");
    assert_eq!(s.active().buffer.spans.ranges.as_slice(), &[(12, 9)]);
    s.active().key(K::Char('u'));
    assert_eq!(s.active().buffer.text(), "初春夏冬!");
    assert!(s.proposal_command(Builtin::Accept, "").is_err());
    s.active().key(K::Char('u'));
    assert_eq!(s.active().buffer.text(), "春夏秋冬!");
    assert_eq!(s.active().buffer.spans.ranges.as_slice(), &[(6, 3)]);
    Ok(())
}

#[test]
fn partial_review_checks_the_entire_draft_and_rebases_interleaved_groups() {
    let review = || PartialReview {
        digest: hash("春夏秋冬!".as_bytes()).to_string(),
        changes: vec![
            Suggestion {
                item: 0,
                reason: "a".into(),
                edits: vec![(0..3, "初春".into()), (6..9, String::new())],
            },
            Suggestion {
                item: 0,
                reason: "b".into(),
                edits: vec![(3..6, "初夏".into()), (9..12, "初冬".into())],
            },
            Suggestion {
                item: 0,
                reason: "c".into(),
                edits: vec![(12..13, "。".into())],
            },
        ],
        decisions: vec![Some(true), None, Some(false)],
        originals: vec!["春".into(), "秋".into()],
    };
    let current = "初春夏冬!";
    let pending = review::pending(review(), current).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].item, 1);
    assert_eq!(pending[0].edits, vec![(6..9, "初夏".into()), (9..12, "初冬".into())]);
    for stale in ["春夏秋冬!", "初春夏冬?", "晩春夏冬!", "初春夏秋冬!"] {
        assert!(review::pending(review(), stale).is_none());
    }
    let mut malformed = review();
    malformed.originals.pop();
    assert!(review::pending(malformed, current).is_none());
    let mut declined = review();
    declined.decisions[0] = Some(false);
    declined.originals.clear();
    assert_eq!(review::pending(declined, "春夏秋冬!").unwrap()[0].item, 1);
}
