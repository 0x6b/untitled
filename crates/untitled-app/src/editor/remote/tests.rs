mod files;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod images;
mod mesh;

use std::{fs, thread::sleep};

#[cfg(test)]
use project_search::PAGE;
#[cfg(test)]
use untitled_store::save_device_identity;
#[cfg(test)]
use untitled_workspace::RepositoryReply;
#[cfg(test)]
use uuid::Uuid;

use super::*;
#[cfg(test)]
use crate::editor::revision_sqlite::logout;
use crate::test_support::temp_project;

fn exchange(a: &mut Session, b: &mut Session, net: &mut (Network, Network)) {
    let start = Instant::now();
    loop {
        a.poll_network(&mut net.0);
        b.poll_network(&mut net.1);
        if [&*a, &*b]
            .iter()
            .all(|s| s.network.queue.is_empty() && s.network.pending.is_empty())
        {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "MCP timed out");
        sleep(Duration::from_millis(2));
    }
}

#[test]
fn read_heads_limit_preserves_order_and_full_local_ancestry() {
    let binding = Binding {
        path: "draft.md".into(),
        workspace: WorkspaceId::Scratch,
        base: String::new(),
        shared: (1..=2049).map(Uuid::from_u128).collect(),
        needs_check: false,
    };
    assert_eq!(binding.read_heads(), binding.shared[..2048]);
    assert_eq!(binding.shared.len(), 2049);
}

#[test]
fn sync_backlog_leaves_room_for_interactive_calls() {
    let (mut client, _paused_owner) = Network::pair();
    let mut session = Session::default();
    // The owner does not poll, so none of these calls can drain during dispatch.
    for tool in [
        Op::Scratch,
        Op::Reload,
        Op::History,
        Op::Projects,
        Op::Projects,
        Op::Projects,
        Op::Projects,
        Op::Projects,
    ] {
        session
            .network
            .queue
            .push_back(Call::background_for("B", tool, Args::Empty {}));
    }
    session.dispatch_calls(&mut client);
    assert_eq!(client.available_slots(), 2);
    assert_eq!(session.network.pending.values().filter(|c| c.bulk_sync()).count(), 2);
    assert_eq!(session.network.queue[0].tool, Op::History);
    assert_eq!(session.network.queue[1].tool, Op::Projects);

    for tool in [Op::Read, Op::Save] {
        session
            .network
            .queue
            .push_back(Call::background_for("B", tool, Args::Empty {}));
    }
    session.dispatch_calls(&mut client);
    assert_eq!(client.available_slots(), 0);
    assert_eq!(session.network.queue.len(), 2);
    for tool in [Op::Read, Op::Save] {
        assert!(session.network.pending.values().any(|c| c.tool == tool));
    }
}

#[test]
fn remote_project_draft_survives_offline_restart_and_first_write() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    fs::create_dir(&root)?;
    fs::write(root.join("first.md"), "first\n")?;
    let client = dir.path().join("client.sqlite");
    let owner = dir.path().join("owner.sqlite");
    let mut a = Session::open_locked(&client, vec![], |_| {})?;
    let mut b = Session::open_locked(&owner, vec![root.clone()], |_| {})?;
    b.close_folder()?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    let target = a.network.projects[0].id.clone();
    a.remote_read(target.clone(), "first.md", 0)?;
    exchange(&mut a, &mut b, &mut net);
    drop(net);
    a.network.projects.clear();
    for key in [' ', 'N'] {
        a.editor_key(K::Char(key), KeyModifiers::NONE, &mut vec![], |_| unreachable!())
            .unwrap();
    }
    assert_eq!(a.workspace_id(), &target);
    assert!(a.active().mode() == Mode::Insert);
    assert!(a.active().context.remote.as_ref().unwrap().is_draft());
    let id = a.active().persistent_document_id().unwrap().to_owned();
    a.active().replace(0, 0, "offline\n");
    a.persist(&client)?;
    drop(a);
    let mut a = Session::open_locked(&client, vec![], |_| {})?;
    assert_eq!(a.workspace_id(), &target);
    assert_eq!(a.active().buffer.text(), "offline\n");
    assert_eq!(a.scratch_snapshot()?["drafts"], json!({}));
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    for text in ["offline\n", "second\n"] {
        a.active().apply_format(text);
        a.network.refresh = None;
        exchange(&mut a, &mut b, &mut net);
        assert_eq!(b.workspace_id(), &WorkspaceId::Scratch);
        assert_eq!(b.scratch_snapshot()?["drafts"], json!({}));
        let draft = b
            .all_tabs()
            .find(|e| e.persistent_document_id() == Some(&id))
            .unwrap();
        assert_eq!(draft.buffer.text(), text);
        assert!(draft.path.as_os_str().is_empty());
        assert_eq!(fs::read_dir(&root)?.count(), 1);
    }
    let before = a.active().revision_snapshot()?;
    drop((b, net));
    let mut b = Session::open_locked(&owner, vec![], |_| {})?;
    let draft = b
        .all_tabs()
        .find(|e| e.persistent_document_id() == Some(&id))
        .unwrap();
    assert_eq!(draft.revision_snapshot()?, before);
    let mut net = Network::pair();
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    a.builtin(Builtin::Write, "next.md");
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().title(), "next.md", "{}", a.active().msg);
    assert_eq!(a.active().persistent_document_id(), Some(id.as_str()));
    assert_eq!(fs::read_to_string(root.join("next.md"))?, "second\n");
    let named = b.all_tabs().find(|e| e.path == root.join("next.md")).unwrap();
    assert_eq!(named.persistent_document_id(), Some(id.as_str()));
    assert_eq!(named.revision_snapshot()?, before);
    assert_eq!(a.active().revision_snapshot()?, before);
    Ok(())
}

#[test]
fn commit_review_resumes_on_a_new_stream_only_after_the_writer_answers() -> Result<()> {
    use untitled_workspace::{EdPartialReview, EdUpdate};

    fn changes(season: &str) -> Vec<Suggestion> {
        vec![
            Suggestion {
                item: 0,
                reason: "季節".into(),
                edits: vec![(0..3, season.into())],
            },
            Suggestion {
                item: 0,
                reason: "句点".into(),
                edits: vec![(3..4, "。".into())],
            },
        ]
    }

    register_assistant(|_, _, path, peer, request| {
        let tool = request.name();
        let args = json!(request);
        assert!(matches!(peer, "A" | "local"));
        assert!(path.ends_with("03.md"));
        if tool == "ed" {
            let update = |value| Ok(AssistantReply::Ed(EdReply::Update(Box::new(value))));
            if args["operation"] == "side" {
                assert!(args.get("text").is_none() && args.get("selections").is_none());
                assert_eq!(args["thread"], if args["fork"] == true { 4 } else { 5 });
                return update(EdUpdate {
                    done: true,
                    delta: "余談".into(),
                    thread: Some(5),
                    parent: Some([4, 1]),
                    ..Default::default()
                });
            }
            if args["operation"] == "history" {
                assert_eq!(args["query"], "前の 質問");
                assert!(args.get("text").is_none());
                return update(EdUpdate {
                    done: true,
                    history: Some(vec![(4, 1, "前の 質問".into(), "前の回答".into())]),
                    ..Default::default()
                });
            }
            if args["operation"] == "resume" {
                assert!(args.get("text").is_none());
                assert_eq!(args["digest"], blake3::hash("春\n".as_bytes()).to_string());
                let mut reply = EdUpdate {
                    done: true,
                    prompt: Some("前の質問".into()),
                    delta: "前の回答".into(),
                    thread: Some(4),
                    ..Default::default()
                };
                if !args["selected"].is_null() {
                    assert_eq!(args["selected"], json!([4, 1]));
                    reply.prompt = Some("前の 質問".into());
                    reply.partial = Some(EdPartialReview {
                        digest: args["digest"].as_str().unwrap().into(),
                        decisions: vec![Some(false), None],
                        originals: vec![],
                        changes: changes("夏"),
                    });
                }
                return update(reply);
            }
            if args["operation"] == "decide" {
                if args["accepted"] == false {
                    assert_eq!(args["item"], 1);
                } else {
                    assert_eq!(args["accepted"], true);
                }
                return Ok(AssistantReply::Ed(EdReply::Empty));
            }
            if args["operation"] == "read" {
                assert_eq!(args["offset"], 3);
                return update(EdUpdate {
                    done: true,
                    delta: "案".into(),
                    changes: Some(vec![Suggestion {
                        item: 0,
                        reason: "季節".into(),
                        edits: vec![(0..3, "夏".into())],
                    }]),
                    ..Default::default()
                });
            }
            assert_eq!(args["text"], "春\n");
            assert_eq!(args["prompt"], "季節を変えて");
            assert_eq!(args["client"]["terminal"], peer == "A");
            assert_eq!(args["client"]["os"], json!(untitled_workspace::EdClient::current(false).os));
            return update(EdUpdate { delta: "提".into(), ..Default::default() });
        }
        assert_eq!(args["message"], "原稿");
        match tool {
            "review" => {
                assert_eq!(args["preview_only"], false);
                Ok(RepositoryReply {
                    display: "Git · 03.md\n+春".into(),
                    token: Some("opaque.\nstate".into()),
                })
            }
            "commit" => {
                assert_eq!(args["token"], "opaque.\nstate");
                Ok(RepositoryReply {
                    display: args["decision"].as_str().unwrap().into(),
                    token: None,
                })
            }
            _ => unreachable!(),
        }
        .map(AssistantReply::Repository)
    });
    let dir = temp_project()?;
    let root = dir.path().join("book");
    fs::create_dir(&root)?;
    fs::write(root.join("03.md"), "春\n")?;
    let mut a = Session::open_locked(&dir.path().join("a.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    a.select_workspace(1)?;
    exchange(&mut a, &mut b, &mut net);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    for (command, expected) in
        [(Builtin::Decline, "decline"), (Builtin::Cancel, "cancel"), (Builtin::Commit, "accept")]
    {
        a.builtin(Builtin::Review, "原稿");
        exchange(&mut a, &mut b, &mut net);
        assert!(a.network.proposal.is_some(), "{}", a.active().msg);
        a.workspace_picker_key(K::Esc);
        a.builtin(command, "");
        exchange(&mut a, &mut b, &mut net);
        assert_eq!(a.active().msg, expected);
        assert!(a.network.proposal.is_none());
    }
    // Recover the snapshots taken before approval went out and before its reply
    // reached the caller. Only a read-only status request may survive restart.
    {
        let mut client = Session::restore(&dir.path().join("a.sqlite"))?;
        let mut owner = Session::restore(&dir.path().join("b.sqlite"))?;
        let status = &client.network.unconfirmed[0];
        assert_eq!(status.tool, Op::CommitStatus);
        let args = status.wire()?;
        assert!(args.get("state").is_none());
        assert!(args.get("decision").is_none());
        let args = serde_json::from_value(args)?;
        assert!(!owner.commit_status("other", &args)?.confirmed);
        assert!(owner.commit_status("A", &args)?.confirmed);
        client.network.enabled = Some(true);
        owner.network.enabled = Some(true);
        exchange(&mut client, &mut owner, &mut Network::pair());
        assert_eq!(client.active().msg, "Commit confirmed by owner");
        assert!(client.operations.pending.is_empty());
        assert_eq!(owner.operations.committed.len(), 1);
    }
    a.builtin(Builtin::Ask, "/resume");
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.manuscript_messages().last(), Some(("前の質問", "前の回答")));
    a.workspace_picker_key(K::Esc);
    for question in ["/btw 季語は？", "ほかには？"] {
        a.ask_from_sidebar(question)?;
        exchange(&mut a, &mut b, &mut net);
        assert!(a.manuscript_messages().last().unwrap().1.contains("/back"));
    }
    a.ask_from_sidebar("/search 前の 質問")?;
    exchange(&mut a, &mut b, &mut net);
    assert!(a.manuscript_messages().last().unwrap().1.contains("4:1"));
    a.builtin(Builtin::Ask, "/back");
    exchange(&mut a, &mut b, &mut net);
    assert!(a.network.proposal.is_some());
    a.workspace_picker_key(K::Esc);
    a.proposal_command(Builtin::Decline, "")?;
    assert_eq!(a.network.queue.back().unwrap().wire()?["item"], 1);
    exchange(&mut a, &mut b, &mut net);
    assert!(a.network.proposal.is_none());
    a.terminal = true;
    a.builtin(Builtin::Ask, "季節を変えて");
    assert_eq!(a.network.queue.back().unwrap().wire()?["thread"], 4);
    let target = a.workspace_id().clone();
    a.switch_to_workspace(WorkspaceId::Scratch);
    exchange(&mut a, &mut b, &mut net);
    assert!(a.manuscript_messages().next().is_none());
    assert!(a.network.proposal.is_none());
    a.switch_to_workspace(target);
    assert_eq!(a.manuscript_messages().last(), Some(("季節を変えて", "提案")));
    exchange(&mut a, &mut b, &mut net);
    assert!(a.network.proposal.is_some());
    a.workspace_picker_key(K::Esc);
    a.builtin(Builtin::Accept, "");
    assert_eq!(a.active().buffer.text(), "夏\n");
    exchange(&mut a, &mut b, &mut net);
    a.proposal_command(Builtin::Ask, "続き")?;
    let start = a.network.queue.pop_front().unwrap();
    a.finish_call(start, Err(ErrorKind::TimedOut.into()));
    let retry = a.network.unconfirmed.pop().unwrap();
    let args = retry.wire()?;
    assert_eq!(args["operation"], "read");
    assert_eq!(args["offset"], 0);
    assert!(args.get("text").is_none());
    a.finish_manuscript(
        retry,
        Ok(EdReply::Update(Box::new(EdUpdate {
            done: true,
            delta: "二案".into(),
            changes: Some(changes("真夏")),
            ..Default::default()
        }))),
    );
    a.workspace_picker_key(K::Esc);
    drop(net);
    a.network.projects.clear();
    a.active().cmd = "accept all".into();
    a.submit_command(&mut vec![], |_| unreachable!());
    assert_eq!(a.active().buffer.text(), "真夏。");
    assert_eq!(a.network.unconfirmed.len(), 2);
    let client = dir.path().join("a.sqlite");
    a.persist(&client)?;
    drop(a);
    let mut a = Session::open_locked(&client, vec![], |_| {})?;
    a.network.enabled = Some(true);
    assert_eq!(a.operations.feedback.len(), 2);
    let mut net = Network::pair();
    assert!(
        a.network_details(&net.0)
            .iter()
            .any(|(_, text)| text.contains("2 review decisions"))
    );
    a.network.refresh = Some(Instant::now() - Duration::from_secs(3600));
    exchange(&mut a, &mut b, &mut net);
    assert!(a.network.unconfirmed.is_empty());
    assert!(a.operations.feedback.is_empty());
    let rows = a.network_details(&net.0);
    assert!(rows.contains(&("Pending".into(), "None".into())));
    assert!(
        rows.iter()
            .any(|(label, text)| label == "Scratch" && text.starts_with("Last checked"))
    );
    assert!(
        rows.iter()
            .any(|(label, text)| label == "IME" && text.starts_with("Last checked"))
    );
    a.show_network(&net.0);
    assert!(a.active().picker_page().is_some());
    a.workspace_picker_key(K::Esc);
    assert_eq!(fs::read_to_string(dir.path().join("book/03.md"))?, "春\n");
    assert_eq!(a.active().buffer.text(), "真夏。");
    a.proposal_command(Builtin::Ask, "中止")?;
    a.stop_manuscript()?;
    assert!(!a.manuscript_running());
    assert!(!a.network.queue.iter().any(|c| c.tool == Op::Ed));

    let db = dir.path().join("local.sqlite");
    let file = dir.path().join("book/03.md");
    let mut local = Session::open_locked(&db, vec![file.clone()], |_| {})?;
    net.0 = Network::resume(&SessionIdentity(&db));
    for (input, answer) in [("review 原稿", "commit"), ("ask 季節を変えて", "accept")] {
        local.active().cmd = input.into();
        local.submit_command(&mut vec![], |_| unreachable!());
        if answer == "accept" {
            let target = local.workspace_id().clone();
            local.switch_to_workspace(WorkspaceId::Scratch);
            exchange(&mut local, &mut b, &mut net);
            assert!(local.network.proposal.is_none());
            local.switch_to_workspace(target);
        }
        exchange(&mut local, &mut b, &mut net);
        assert!(local.network.proposal.is_some(), "{}", local.active().msg);
        local.workspace_picker_key(K::Esc);
        local.active().cmd = answer.into();
        local.submit_command(&mut vec![], |_| unreachable!());
        exchange(&mut local, &mut b, &mut net);
        if answer == "commit" {
            assert_eq!(local.active().msg, "accept");
        }
    }
    assert_eq!(local.active().buffer.text(), "夏\n");
    assert_eq!(fs::read_to_string(file)?, "春\n");
    assert!(!local.sharing_enabled());
    Ok(())
}

#[test]
fn notifications_refresh_files_clean_tabs_and_scratch_before_periodic_sync() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    fs::create_dir(&root)?;
    let file = root.join("03.md");
    fs::write(&file, "春\n")?;
    let mut a = Session::open_locked(&dir.path().join("a.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root.clone()], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    a.select_workspace(1)?;
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().picker_page().unwrap().count, 1);
    let mut wait = |a: &mut Session, b: &mut Session, done: fn(&mut Session) -> bool| {
        let start = Instant::now();
        while !done(a) {
            assert!(start.elapsed() < Duration::from_secs(5), "missing change notification");
            exchange(a, b, &mut net);
            sleep(Duration::from_millis(5));
        }
    };
    fs::write(root.join("01.md"), "序\n")?;
    wait(&mut a, &mut b, |s| s.active().picker_page().unwrap().count == 2);
    a.workspace_picker_key(K::Enter);
    wait(&mut a, &mut b, |s| s.active().title() == "03.md");
    fs::write(&file, "夏\n")?;
    wait(&mut a, &mut b, |s| s.active().buffer.text() == "夏\n");
    assert!(!a.active().buffer.dirty);
    a.active().apply_format("私の夏\n");
    assert!(a.active().buffer.dirty);
    fs::write(&file, "秋\n")?;
    b.select_workspace(0)?;
    b.active().replace(0, 0, "別の下書き");
    wait(&mut a, &mut b, |s| s.all_tabs().any(|e| e.buffer.text() == "別の下書き"));
    assert_eq!(a.active().buffer.text(), "私の夏\n");
    assert!(a.active().buffer.dirty);
    assert_eq!(fs::read_to_string(file)?, "秋\n");
    Ok(())
}

#[test]
fn recovery_preserves_legacy_receipts_without_persisting_requests() -> Result<()> {
    for fields in [
        json!({"kind":"save","base":null,"digest":"hash","draft":{"path":"d.md","base":"a"}}),
        json!({"kind":"save","base":"a","digest":"hash"}),
        json!({"kind":"save","base":null,"digest":"hash","original":"old.md"}),
        json!({"kind":"move","base":"a","destination":"new.md"}),
        json!({"kind":"create"}),
        json!({"kind":"answer-commit"}),
    ] {
        let mut old = json!({"project":"book", "path":"chapter.md", "receipt":"id"});
        old.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let mut request = old.clone();
        request["text"] = json!("private");
        request["state"] = json!("one-use approval");
        assert_eq!(json!(from_value::<Recovery>(request)?), old);
    }
    Ok(())
}

#[test]
fn logout_keeps_uncertain_results_local_across_restart() -> Result<()> {
    let dir = temp_project()?;
    let db = dir.path().join("session.sqlite");
    let mut session = Session::open_locked(&db, vec![], |_| {})?;
    let (mut network, _peer) = Network::pair();
    for kind in ["save", "answer-commit"] {
        session.operations.pending.push(Intent {
            target: Remote { peer: "A".into(), project: "id".into(), name: "Book".into() },
            source: None,
            revision: None,
            args: from_value(json!({"kind":kind, "project":"id", "path":"chapter.md", "receipt":"old", "digest":"hash"}))?,
        });
    }
    session.restore_operations();
    assert_eq!(session.network.unconfirmed.len(), 2);
    session.logout_network(&mut network, &db);
    drop(session);
    let mut session = Session::open_locked(&db, vec![], |_| {})?;
    session.poll_network(&mut network);
    assert!(session.network.unconfirmed.is_empty());
    assert!(session.operations.pending.is_empty());
    let rows = session.network_details(&network);
    for kind in ["Save", "Commit"] {
        assert!(
            rows.contains(&(
                "At logout".into(),
                format!("{kind} · Book/chapter.md · check on owner")
            ))
        );
    }
    session.active().replace(0, 0, "A winter morning");
    let source = session.active().persistent_document_id().unwrap().to_owned();
    session.operations.pending.push(Intent {
        target: Remote { peer: "B".into(), project: "id".into(), name: "Journal".into() },
        source: Some(source.clone()),
        revision: None,
        args: from_value(json!({"kind":"save", "project":"id", "path":"winter.md", "receipt":"new", "digest":"hash"}))?,
    });
    let rows = session.network_rows(&network);
    let report = json!(session.network_report(&network));
    assert_eq!(report["connection"], "off");
    assert_eq!(report["peers"], 0);
    assert_eq!(report["pending_writes"], 1);
    assert_eq!(report["logout_reminders"], 2);
    for private in ["Journal", "winter.md", "chapter.md", &source] {
        assert!(!report.to_string().contains(private));
    }
    let draft = rows
        .iter()
        .position(|(_, detail, _)| detail == "Journal/winter.md · Project offline")
        .unwrap();
    let dismiss = rows.iter().position(|(label, _, _)| label == "At logout").unwrap();
    session.show_network(&network);
    assert!(session.active().select_picker_row(dismiss));
    session.workspace_picker_key(K::Enter);
    session.network_action(rows[dismiss].2.as_ref().unwrap());
    assert_eq!(session.operations.logout_notices.len(), 1);
    assert!(session.operations.logout_notices[0].starts_with("Save"));
    assert_eq!(session.operations.pending.len(), 1);
    assert!(session.network.queue.is_empty());
    session.persist(&db)?;
    drop(session);
    let mut session = Session::open_locked(&db, vec![], |_| {})?;
    assert_eq!(session.operations.logout_notices.len(), 1);
    session.open_folder(dir.path())?;
    let open = rows[draft].2.as_ref().unwrap();
    assert!(session.network_action(open));
    assert_eq!(session.active().persistent_document_id(), Some(source.as_str()));
    session.operations.pending.clear();
    assert!(!session.network_action(open));
    Ok(())
}

#[test]
fn offline_logout_keeps_the_draft_and_detaches_pending_writes() -> Result<()> {
    let dir = temp_project()?;
    let db = dir.path().join("session.sqlite");
    let mut session = Session::open_locked(&db, vec![], |_| {})?;
    save_device_identity(&db, Some(vec![1]))?;
    session.enable_sharing();
    assert!(session.sharing_enabled());
    session.active().key(K::Char('文'));
    session.active().key(K::Esc);
    session.operations.pending.push(Intent {
        target: Remote { peer: "A".into(), project: "id".into(), name: "Book".into() },
        source: None,
        revision: None,
        args: from_value(json!({"kind":"save", "project":"id", "path":"chapter.md", "receipt":"old", "digest":"hash"}))?,
    });
    session.persist(&db)?;
    drop(session);
    for _ in 0..2 {
        logout(&db)?;
    }
    assert!(untitled_store::device_identity(&db)?.is_none());
    let mut session = Session::open_locked(&db, vec![], |_| {})?;
    assert!(session.sharing.is_none());
    assert!(session.operations.pending.is_empty());
    assert_eq!(session.operations.logout_notices.len(), 1);
    assert!(session.operations.logout_notices[0].contains("chapter.md"));
    assert_eq!(session.active().buffer.text(), "文");
    session.active().key(K::Char('u'));
    assert_eq!(session.active().buffer.text(), "");
    Ok(())
}

#[test]
fn logout_revokes_sharing_and_pending_confirmation() -> Result<()> {
    let dir = temp_project()?;
    let db = dir.path().join("session.sqlite");
    let mut session = Session::open_locked(&db, vec![], |_| {})?;
    let (mut network, _peer) = Network::pair();
    session.login_network(&mut network, &db);
    assert!(!session.sharing_enabled());
    assert!(untitled_store::device_identity(&db)?.is_none());
    save_device_identity(&db, Some(vec![1]))?;
    session.sharing = session.device_fingerprint();
    assert!(session.sharing_enabled());
    session.logout_network(&mut network, &db);
    assert!(!session.sharing_enabled());
    session.login_network(&mut network, &db);
    assert!(untitled_store::device_identity(&db)?.is_none());
    Ok(())
}

#[test]
fn publishing_during_insert_freezes_the_shared_revision() -> Result<()> {
    let dir = temp_project()?;
    let mut session = Session::open_locked(&dir.path().join("session.sqlite"), vec![], |_| {})?;
    let editor = session.active();
    editor.set_mode(Mode::Insert);
    editor.key(K::Char('あ'));
    let first = editor.revision_snapshot()?;
    editor.key(K::Char('い'));
    editor.key(K::Char('う'));
    let next = editor.revision_snapshot()?;
    assert_ne!(first["current"], next["current"]);
    assert_eq!(first["nodes"][0], next["nodes"][0]);
    editor.key(K::Esc);
    editor.key(K::Char('u'));
    assert_eq!(editor.buffer.text(), "あ");
    Ok(())
}

#[test]
fn remote_search_pages_preview_and_discard_stale_responses() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    fs::create_dir(&root)?;
    fs::write(root.join("a.md"), "first\n")?;
    fs::write(root.join("b.md"), format!("heading\n{}end", "春の猫\n".repeat(205)))?;
    fs::write(root.join(".hidden.md"), "猫")?;
    let mut a = Session::open_locked(&dir.path().join("a.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    a.select_workspace(1)?;
    exchange(&mut a, &mut b, &mut net);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    a.search_project("猫");
    sleep(Duration::from_millis(100));
    assert!(a.poll_project_search());
    exchange(&mut a, &mut b, &mut net);
    assert!(b.network.searches["A"].1.get().is_some());
    a.active().close_picker();
    exchange(&mut a, &mut b, &mut net);
    assert!(!b.network.searches.contains_key("A"));
    a.search_project("first");
    sleep(Duration::from_millis(100));
    assert!(a.poll_project_search());
    let stale = a.network.queue.pop_front().unwrap();
    let reply = b.prepare_listing("search", &stale.wire()?)?();
    a.active().prompt_replace(0..5, "猫");
    a.active().cycle_search_filter(false);
    assert_eq!(a.active().search_filter(), SearchFilter::Files);
    sleep(Duration::from_millis(100));
    assert!(a.poll_project_search());
    exchange(&mut a, &mut b, &mut net);
    assert!(!a.finish_call(stale, Ok(Response::Search(from_value(reply?)?))));
    let (path, text, line) = a.active().search_preview().unwrap();
    assert_eq!((path, line), ("b.md", 2));
    assert!(text.starts_with("heading\n春の猫"));
    assert_eq!(a.active().title(), "a.md");
    let link = a.search_link(false)?;
    assert!(link.contains("untitled://project/") && link.ends_with("/b.md#L2)"), "{link}");
    assert!(a.search_quote()?.contains("春の猫"));
    assert!(!a.project_search_running());
    let mut count = PAGE;
    while count < 205 {
        assert!(a.active().select_picker_row(count - 1));
        assert!(a.poll_project_search());
        exchange(&mut a, &mut b, &mut net);
        let page = a.active().picker_page().unwrap();
        assert_eq!(page.selected, count - 1);
        count = (count + PAGE).min(205);
        assert_eq!(page.count, count);
    }
    assert!(a.active().select_picker_row(204));
    assert!(!a.project_search_running());
    assert!(a.active().search_preview().unwrap().1.ends_with("猫\nend"));
    a.workspace_picker_key(K::Enter);
    let read = a.network.queue.front().unwrap();
    assert!(matches!(read.args, Args::Read { open: Open::Line(206), .. }));
    assert!(read.wire()?.get("line").is_none());
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().title(), "b.md");
    let buffer = &a.active().buffer;
    assert_eq!(buffer.head, buffer.text().rfind('猫').unwrap());
    a.open_destination(link.split_once("](").unwrap().1.trim_end_matches(')'))?;
    assert_eq!(a.active().buffer.head, "heading\n".len());
    Ok(())
}

#[test]
fn two_sessions_open_recent_edit_recover_and_export_over_mcp() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("manuscript");
    fs::create_dir(&root)?;
    let file = root.join("03.md");
    fs::write(&file, "原稿\n")?;
    let db = dir.path().join("client.sqlite");
    let owner_db = dir.path().join("owner.sqlite");
    let mut a = Session::open_locked(&db, vec![], |_| {})?;
    let mut b = Session::open_locked(&owner_db, vec![root.clone()], |_| {})?;
    b.close_folder()?;
    a.active().replace(0, 0, "独立した下書き\n");
    a.active().set_mode(Mode::Normal);
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    assert!(b.all_tabs().any(|e| e.buffer.text() == "独立した下書き\n"));
    assert_eq!(a.workspace_choices()[1], ("manuscript".into(), "Recent · B".into()));
    a.select_workspace(1)?;
    exchange(&mut a, &mut b, &mut net);
    assert!(a.active().mode() == Mode::Files, "{}", a.active().msg);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().title(), "03.md", "{}", a.tabs[0].msg);
    assert!(a.active().path.as_os_str().is_empty());
    assert_eq!(a.active().buffer.text(), "原稿\n");
    assert_eq!(b.workspace_id(), &WorkspaceId::Scratch);
    a.active().replace(0, 0, "日本語の");
    a.network.refresh = None;
    exchange(&mut a, &mut b, &mut net);
    let owner = b.all_tabs().find(|e| e.path == file).unwrap();
    assert_eq!(owner.buffer.text(), "原稿\n");
    assert_eq!(fs::read_to_string(&file)?, "原稿\n");
    assert_eq!(owner.revision_snapshot()?["nodes"], a.active().revision_snapshot()?["nodes"]);
    a.builtin(Builtin::Write, "");
    assert!(a.active().buffer.dirty);
    // Commit on B but lose its reply before A can process it. Even the first
    // verification read fails while offline. Reconnect using a fresh transport.
    a.poll_network(&mut net.0);
    let start = Instant::now();
    loop {
        b.poll_network(&mut net.1);
        if let Some(Event::Response { id, result }) = net.0.poll() {
            let call = a.network.pending.remove(&id).unwrap();
            if call.tool == Op::Save {
                result?;
                a.finish_call(call, Err(ErrorKind::ConnectionAborted.into()));
                break;
            }
            a.network.pending.insert(id, call);
            a.handle_response(&mut net.0, id, result);
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        sleep(Duration::from_millis(2));
    }
    let verify = a.network.queue.pop_front().unwrap();
    assert_eq!(verify.tool, Op::Verify);
    a.finish_call(verify, Err(ErrorKind::NotConnected.into()));
    assert!(a.active().buffer.dirty);
    assert_eq!(fs::read_to_string(&file)?, "日本語の原稿\n");
    // Simulate both processes exiting without another checkpoint or response.
    drop((a, b));
    let mut a = Session::open_locked(&db, vec![], |_| {})?;
    let mut b = Session::open_locked(&owner_db, vec![], |_| {})?;
    assert_eq!(a.operations.pending.len(), 1);
    assert_eq!(b.operations.receipts.len(), 1);
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    net = Network::pair();
    exchange(&mut a, &mut b, &mut net);
    assert!(a.operations.pending.is_empty());
    a.select_workspace(a.active_workspace_index())?;
    exchange(&mut a, &mut b, &mut net);
    assert!(a.active().picker_page().is_none());
    assert!(!a.active().buffer.dirty, "{}", a.active().msg);
    assert_eq!(fs::read_to_string(&file)?, "日本語の原稿\n");
    let owner = b.all_tabs().find(|e| e.path == file).unwrap();
    assert_eq!(owner.revision_snapshot()?["current"], a.active().revision_snapshot()?["current"]);
    a.active().key(K::Esc);
    a.editor_key(K::Char(' '), KeyModifiers::NONE, &mut vec![], |_| unreachable!())
        .unwrap();
    a.workspace_key(K::Char('/'), KeyModifiers::NONE).unwrap();
    assert!(a.active().global_search());
    for key in "日本語".chars() {
        a.active().key(K::Char(key));
    }
    sleep(Duration::from_millis(100));
    assert!(a.poll_project_search());
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().picker_page().unwrap().count, 1);
    a.active().close_picker();
    a.active().apply_format("再開\n日本語の原稿\n");
    a.builtin(Builtin::Write, "");
    a.active().apply_format("未確認\n再開\n日本語の原稿\n");
    exchange(&mut a, &mut b, &mut net);
    // The owner's Markdown formatter folds soft line breaks. Its acknowledgement
    // must not replace edits made locally during the round trip.
    assert_eq!(fs::read_to_string(&file)?, "再開日本語の原稿\n");
    assert!(a.active().buffer.dirty);
    a.persist(&db)?;
    drop(a);
    let mut a = Session::open_locked(&db, vec![], |_| {})?;
    assert_eq!(a.active().title(), "03.md");
    assert!(a.active().buffer.text().starts_with("未確認"));
    a.builtin(Builtin::Write, "");
    assert!(a.active().msg.contains("offline"));
    for cmd in ["ask 質問", "global-search 日本語"] {
        a.active().cmd = cmd.into();
        a.submit_command(&mut vec![], |_| unreachable!());
        assert!(a.active().msg.contains("offline"));
        assert!(a.network.queue.is_empty());
    }
    fs::write(&file, "外部の変更\n")?;
    a.network.enabled = Some(true);
    net = Network::pair();
    exchange(&mut a, &mut b, &mut net);
    a.builtin(Builtin::Write, "");
    exchange(&mut a, &mut b, &mut net);
    assert!(a.active().buffer.dirty);
    assert_eq!(fs::read_to_string(file)?, "外部の変更\n");
    a.select_workspace(0)?;
    a.builtin(Builtin::Write, "@/draft.md");
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(fs::read_to_string(root.join("draft.md"))?, "独立した下書き\n");
    assert!(!a.tabs.iter().any(|e| e.buffer.text() == "独立した下書き\n"));
    Ok(())
}
