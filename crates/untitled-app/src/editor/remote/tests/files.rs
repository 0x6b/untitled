#[cfg(test)]
use std::env::current_dir;
#[cfg(test)]
use std::env::current_exe;
#[cfg(test)]
use std::env::var;
#[cfg(all(test, unix))]
use std::os::unix::fs::symlink;
#[cfg(test)]
use std::pin::pin;
#[cfg(test)]
use std::process::Command;
#[cfg(test)]
use std::process::exit;
use std::task::{Context, Poll, Waker};

#[cfg(test)]
use fs::File;
#[cfg(test)]
use fs::create_dir;
#[cfg(test)]
use fs::create_dir_all;
#[cfg(test)]
use fs::write;
#[cfg(test)]
use named::ClipboardRequest;
#[cfg(test)]
use session::LastTab;
#[cfg(test)]
use tokio::runtime::Builder;

use super::*;

fn pick_book(session: &mut Session) {
    session.active().cmd = "workspace-picker".into();
    session.submit_command(&mut vec![], |_| unreachable!());
    session.active().clipboard_paste("book".into());
    session.workspace_picker_key(K::Enter);
}

#[test]
fn project_commands_follow_the_selected_book_and_wait_for_confirmation() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir_all(root.join("notes"))?;
    write(root.join("a.md"), "original\n")?;
    write(root.join("notes/春.md"), "other\n")?;
    let db = dir.path().join("a.sqlite");
    let mut a = Session::open_locked(&db, vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root.clone()], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    pick_book(&mut a);
    exchange(&mut a, &mut b, &mut net);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().title(), "a.md");
    for verb in ["open", "w", "wq", "new-file", "rename-file", "move-file"] {
        a.active().set_mode(Mode::Command);
        a.active().cmd = format!("{verb} notes/春");
        a.workspace_key(K::Tab, KeyModifiers::NONE);
        exchange(&mut a, &mut b, &mut net);
        assert_eq!(a.active().cmd, format!("{verb} notes/春.md"));
        a.active().finish_command();
    }
    a.active().set_mode(Mode::Command);
    a.active().cmd = "open no".into();
    a.workspace_key(K::Tab, KeyModifiers::NONE);
    a.active().cmd.push('x');
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().cmd, "open nox");
    a.active().finish_command();
    for (cmd, expected) in [
        ("copy-relative-path", "a.md".to_owned()),
        ("copy-file-path", root.join("a.md").display().to_string()),
    ] {
        a.active().cmd = cmd.into();
        let mut copied = String::new();
        a.submit_command(&mut vec![], |req| {
            if let ClipboardRequest::WriteText(text) = req {
                copied = text;
            }
            Ok(String::new())
        });
        assert_eq!(copied, expected);
    }
    a.active().apply_format("pending\n");
    a.close_folder()?;
    assert!(
        a.workspace_choices()
            .iter()
            .any(|(name, detail)| name == "book" && detail.starts_with("Recent"))
    );
    assert_eq!(b.project_root(), Some(root.as_path()));
    a.persist(&db)?;
    drop((a, net));
    let mut net = Network::pair();
    let mut a = Session::open_locked(&db, vec![], |_| {})?;
    a.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    pick_book(&mut a);
    assert_eq!(a.active().buffer.text(), "pending\n");
    for key in [K::Esc, K::Char('y')] {
        a.active().cmd = "reload".into();
        a.submit_command(&mut vec![], |_| unreachable!());
        assert!(a.active().pending() == Pending::Reload);
        a.editor_key(key, KeyModifiers::NONE, &mut vec![], |_| unreachable!());
        exchange(&mut a, &mut b, &mut net);
        assert_eq!(
            a.tabs[0].buffer.text(),
            if key == K::Esc { "pending\n" } else { "original\n" },
            "{}",
            a.tabs[0].msg
        );
    }
    a.active().apply_format("named\n");
    a.builtin(Builtin::WriteQuit, "notes/春.md");
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.take_saved_tab(), None);
    assert_eq!(fs::read_to_string(root.join("notes/春.md"))?, "other\n");
    a.builtin(Builtin::Write, "new.md");
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().title(), "new.md", "{}", a.active().msg);
    assert_eq!(fs::read_to_string(root.join("a.md"))?, "original\n");
    a.builtin(Builtin::WriteQuit, "");
    a.active().apply_format("newer\n");
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.take_saved_tab(), None);
    assert_eq!(a.active().buffer.text(), "newer\n");
    a.builtin(Builtin::WriteQuit, "");
    assert_eq!(a.take_saved_tab(), None);
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.take_saved_tab(), Some(0), "{}", a.active().msg);
    assert_eq!(fs::read_to_string(root.join("new.md"))?, "newer\n");
    Ok(())
}

#[test]
fn abrupt_exit_during_write_keeps_the_draft_and_never_replays() -> Result<()> {
    const CASE: &str = "UNTITLED_TEST_WRITE_CASE";
    if let Ok(tool) = var(CASE) {
        let root = current_dir()?.join("book");
        let mut a = Session::open_locked(&current_dir()?.join("client.sqlite"), vec![], |_| {})?;
        let db = current_dir()?.join("owner.sqlite");
        let mut b = Session::open_locked(&db, vec![root], |_| {})?;
        let mut net = Network::pair();
        a.network.enabled = Some(true);
        b.network.enabled = Some(true);
        exchange(&mut a, &mut b, &mut net);
        pick_book(&mut a);
        exchange(&mut a, &mut b, &mut net);
        a.workspace_picker_key(K::Enter);
        exchange(&mut a, &mut b, &mut net);
        b.persist(&db)?;
        a.active().apply_format("local draft\n");
        match tool.as_str() {
            "save" => a.builtin(Builtin::Write, ""),
            "create" => a.builtin(Builtin::NewFile, "b.md"),
            "move" => a.builtin(Builtin::MoveFile, "b.md"),
            _ => unreachable!(),
        };
        a.poll_network(&mut net.0);
        let start = Instant::now();
        loop {
            b.poll_network(&mut net.1);
            if let Some(Event::Response { id, result }) = net.0.poll()
                && a.network.pending[&id].tool.name() == tool
            {
                result?;
                // No client acknowledgement or destructors on either side.
                exit(82);
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            sleep(Duration::from_millis(2));
        }
    }
    for tool in ["save", "create", "move"] {
        for before in [true, false] {
            let dir = temp_project()?;
            let root = dir.path().join("book");
            create_dir(&root)?;
            write(root.join("a.md"), "original\n")?;
            let status = Command::new(current_exe()?)
                .args(["--exact", "editor::remote::tests::files::abrupt_exit_during_write_keeps_the_draft_and_never_replays"])
                .current_dir(dir.path())
                .env(CASE, tool)
                .env("UNTITLED_TEST_STOP_BEFORE_RECEIPT", if before { tool } else { "" })
                .status()?;
            assert_eq!(status.code(), Some(if before { 81 } else { 82 }), "{tool}");
            let dest = root.join(if tool == "save" { "a.md" } else { "b.md" });
            let expected = match tool {
                "save" => "local draft\n",
                "move" => "original\n",
                _ => "",
            };
            assert_eq!(fs::read_to_string(&dest)?, expected);
            if before {
                write(&dest, "independent edit\n")?;
            }
            let mut a = Session::open_locked(&dir.path().join("client.sqlite"), vec![], |_| {})?;
            let mut b = Session::open_locked(&dir.path().join("owner.sqlite"), vec![], |_| {})?;
            assert_eq!(a.operations.pending.len(), 1);
            assert_eq!(b.operations.receipts.len(), usize::from(!before));
            assert_eq!(a.remote_status(&a.tabs[0]), Some(RemoteStatus::Unconfirmed));
            a.network.enabled = Some(true);
            b.network.enabled = Some(true);
            exchange(&mut a, &mut b, &mut Network::pair());
            assert_eq!(
                fs::read_to_string(&dest)?,
                if before { "independent edit\n" } else { expected }
            );
            assert_eq!(root.join("a.md").exists(), tool != "move");
            assert!(a.all_tabs().any(|e| e.buffer.text() == "local draft\n"), "{tool} {before}");
            if !before {
                assert!(a.operations.pending.is_empty());
                assert_eq!(a.remote_status(&a.tabs[0]), None);
            } else if tool != "create" {
                assert_eq!(a.remote_status(&a.tabs[0]), Some(RemoteStatus::NeedsCheck));
            }
        }
    }
    Ok(())
}

#[test]
fn explorer_discards_late_results_after_reopening_the_same_file() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir(&root)?;
    write(root.join("first.md"), "one\n")?;
    write(root.join("second.md"), "two\n")?;
    let mut a = Session::open_locked(&dir.path().join("a.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    a.remote_read(a.network.projects[0].id.clone(), "first.md", 0)?;
    exchange(&mut a, &mut b, &mut net);
    a.explorer_files(&net.0, true);
    let old_listing = a.network.queue.pop_back().unwrap();
    a.explorer_files(&net.0, false);
    a.explorer_files(&net.0, true);
    exchange(&mut a, &mut b, &mut net);
    assert!(!a.finish_call(old_listing, Ok(Response::Paths(vec!["old.md".into()]))));
    let path = Some("second.md");
    let tabs = b.tabs.len();
    a.explorer_preview(&net.0, path).unwrap();
    let old_preview = a.network.queue.pop_back().unwrap();
    a.explorer_preview(&net.0, None);
    a.explorer_preview(&net.0, path).unwrap();
    exchange(&mut a, &mut b, &mut net);
    assert!(
        !a.finish_call(old_preview, Ok(Response::Preview(history::Text { text: "stale".into() })))
    );
    assert_eq!(a.explorer_preview(&net.0, path).as_deref(), Some("two\n"));
    assert_eq!(a.explorer_active_path(), Some("first.md"));
    assert_eq!(b.tabs.len(), tabs);
    Ok(())
}

#[test]
fn empty_peer_project_prompts_for_first_manuscript() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir(&root)?;
    let mut a = Session::open_locked(&dir.path().join("a.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root.clone()], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    pick_book(&mut a);
    exchange(&mut a, &mut b, &mut net);
    assert!(matches!(a.workspace_id(), Remote { .. }), "{}", a.active().msg);
    assert!(a.tabs.is_empty());
    assert_eq!(a.active().cmd, "new-file ");
    a.active().cmd.push_str("../escape.md");
    a.submit_command(&mut vec![], |_| unreachable!());
    assert!(a.network.queue.is_empty());
    a.active().cmd = "file-picker".into();
    a.submit_command(&mut vec![], |_| unreachable!());
    exchange(&mut a, &mut b, &mut net);
    a.active().cmd.push_str("第一章.md");
    a.submit_command(&mut vec![], |_| unreachable!());
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().title(), "第一章.md");
    assert_eq!(a.tabs.len(), 1);
    assert!(a.active().path.as_os_str().is_empty());
    assert_eq!(fs::read_to_string(root.join("第一章.md"))?, "");
    a.active().replace(0, 0, "原稿");
    a.builtin(Builtin::Write, "");
    assert_eq!(a.remote_status(&a.tabs[0]), Some(RemoteStatus::Saving));
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.remote_status(&a.tabs[0]), None);
    assert_eq!(fs::read_to_string(root.join("第一章.md"))?.trim(), "原稿");
    Ok(())
}

#[test]
fn remote_project_resumes_open_tabs_and_keeps_closed_drafts_in_the_picker() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir_all(root.join("notes/empty"))?;
    write(root.join("notes/unread.md"), "not cached\n")?;
    write(root.join("first.md"), "one\n")?;
    write(root.join("second.md"), "two\n")?;
    let db = dir.path().join("a.sqlite");
    let mut a = Session::open_locked(&db, vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root.clone()], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    pick_book(&mut a);
    exchange(&mut a, &mut b, &mut net);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    a.active().replace(0, 0, "draft ");
    a.explorer_files(&net.0, true);
    exchange(&mut a, &mut b, &mut net);
    assert!(
        a.explorer_files(&net.0, true)
            .unwrap()
            .iter()
            .any(|p| p == "notes/unread.md")
    );
    let id = a.active().persistent_document_id().unwrap().to_owned();
    a.builtin(Builtin::Open, "second.md");
    exchange(&mut a, &mut b, &mut net);
    a.select_workspace(0)?;
    pick_book(&mut a);
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(a.active().title(), "second.md");
    assert!(a.active().picker_page().is_none());
    a.close_tab_at(0, &db, LastTab::NewScratch)?;
    a.select_workspace(0)?;
    a.persist(&db)?;
    drop((a, b, net));
    let mut a = Session::open_locked(&db, vec![], |_| {})?;
    pick_book(&mut a);
    assert_eq!(a.tabs.len(), 1);
    assert_eq!(a.active().title(), "second.md");
    assert!(a.active().picker_page().is_none());
    a.active().cmd = "file-picker".into();
    a.submit_command(&mut vec![], |_| unreachable!());
    assert_eq!(a.active().picker_page().unwrap().count, 2);
    a.workspace_picker_key(K::Enter);
    assert_eq!(a.active().persistent_document_id(), Some(id.as_str()));
    assert_eq!(a.active().buffer.text(), "draft one\n");
    assert!(a.active().buffer.dirty);
    let offline = Network::resume(&SessionIdentity(&db));
    let rows = a.explorer_files(&offline, true).unwrap();
    assert!(rows.iter().any(|p| p == "notes/empty/"));
    assert!(!rows.iter().any(|p| p == "notes/unread.md"));
    assert_eq!(a.explorer_preview(&offline, Some("first.md")).as_deref(), Some("draft one\n"));
    a.builtin(Builtin::Write, "");
    assert!(a.active().msg.contains("offline"));
    a.builtin(Builtin::Open, "second.md");
    assert_eq!(a.active().buffer.text(), "two\n");
    assert!(a.active().msg.contains("Offline"));
    assert_eq!(a.tabs.len(), 2);
    assert!(
        a.tabs
            .iter()
            .all(|e| a.remote_status(e) == Some(RemoteStatus::Offline))
    );
    assert!(a.network.queue.is_empty());
    assert_eq!(fs::read_to_string(root.join("first.md"))?, "one\n");
    a.close_tab(&db, LastTab::NewScratch)?;
    a.close_tab(&db, LastTab::Exit)?;
    a.select_workspace(0)?;
    pick_book(&mut a);
    assert_eq!(a.workspace_id(), &WorkspaceId::Scratch);
    assert_eq!(a.active().picker_page().unwrap().count, 2);
    Ok(())
}

#[test]
fn interrupted_before_owner_checkpoint_compares_without_repeating_mutation() -> Result<()> {
    for (command, destination) in
        [(Builtin::Write, "a.md"), (Builtin::NewFile, "b.md"), (Builtin::MoveFile, "c.md")]
    {
        let dir = temp_project()?;
        let root = dir.path().join("book");
        create_dir(&root)?;
        write(root.join("a.md"), "start\n")?;
        let client = dir.path().join("client.sqlite");
        let owner = dir.path().join("owner.sqlite");
        let mut a = Session::open_locked(&client, vec![], |_| {})?;
        let mut b = Session::open_locked(&owner, vec![root.clone()], |_| {})?;
        let mut net = Network::pair();
        a.network.enabled = Some(true);
        b.network.enabled = Some(true);
        exchange(&mut a, &mut b, &mut net);
        a.select_workspace(1)?;
        exchange(&mut a, &mut b, &mut net);
        a.workspace_picker_key(K::Enter);
        exchange(&mut a, &mut b, &mut net);
        b.persist(&owner)?;
        a.active().replace(0, 0, "下書き");
        a.builtin(command, if command == Builtin::Write { "" } else { destination });
        let mut call = a.network.queue.pop_front().unwrap();
        let args = match call.prepare.take().unwrap() {
            Prepare::Payload(job) => job()?,
            Prepare::Upload(job) => Builder::new_current_thread()
                .build()?
                .block_on(job()?.stage(|_| async { panic!("small draft must fit inline") }))?,
            Prepare::Local(_) => unreachable!(),
        };
        b.run_project(call.tool.method(), &Value::Object(args))?;
        drop((a, b, net));
        let file = root.join(destination);
        assert!(file.exists());
        write(&file, "別の原稿\n")?;
        let mut a = Session::open_locked(&client, vec![], |_| {})?;
        let mut b = Session::open_locked(&owner, vec![], |_| {})?;
        a.network.enabled = Some(true);
        b.network.enabled = Some(true);
        exchange(&mut a, &mut b, &mut Network::pair());
        assert!(a.operations.pending.is_empty(), "{destination} still pending");
        assert_eq!(fs::read_to_string(&file)?, "別の原稿\n");
        assert_eq!(a.active().buffer.text(), "下書きstart\n");
        assert!(a.active().buffer.dirty);
        let editor = a.active();
        editor.rows = 8;
        let Some(page) = editor.picker_page() else { panic!("{destination}: {}", editor.msg) };
        let rows = format!("{:?}", page.rows);
        assert!(rows.contains("下書きstart") && rows.contains("別の原稿"), "{rows}");
        let restored = a.workspace_key(K::Char('r'), KeyModifiers::CONTROL);
        if command == Builtin::Write {
            assert!(restored.is_some());
            assert_eq!(a.active().buffer.text(), "別の原稿\n");
            assert!(a.active().buffer.history(HistoryDirection::Undo));
        } else {
            assert!(restored.is_none());
        }
        assert_eq!(a.active().buffer.text(), "下書きstart\n");
        assert!(a.active().buffer.dirty);
        assert_eq!(fs::read_to_string(&file)?, "別の原稿\n");
    }
    Ok(())
}

#[test]
fn compare_owner_rejects_stale_results_and_restores_offline_without_writing() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir(&root)?;
    let file = root.join("a.md");
    write(&file, "start\n")?;
    let mut a = Session::open_locked(&dir.path().join("client.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("owner.sqlite"), vec![root], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    pick_book(&mut a);
    exchange(&mut a, &mut b, &mut net);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    a.active().apply_format("draft\n");
    write(&file, "owner\tcopy\n")?;
    a.builtin(Builtin::Write, "");
    exchange(&mut a, &mut b, &mut net);
    assert!(a.active().msg.contains(":compare-owner"), "{}", a.active().msg);
    a.active().cmd = "compare-owner".into();
    a.submit_command(&mut vec![], |_| unreachable!());
    a.active().apply_format("new draft\n");
    exchange(&mut a, &mut b, &mut net);
    assert!(a.active().picker_page().is_none());
    assert_eq!(a.active().buffer.text(), "new draft\n");
    a.builtin(Builtin::CompareOwner, "");
    exchange(&mut a, &mut b, &mut net);
    assert!(a.active().picker_page().is_some());
    a.active().key(K::Esc);
    assert!(a.active().context.remote.as_ref().unwrap().needs_check);
    assert_eq!(a.active().buffer.text(), "new draft\n");
    a.builtin(Builtin::CompareOwner, "");
    exchange(&mut a, &mut b, &mut net);
    a.network.projects.clear();
    write(&file, "changed after review\n")?;
    assert!(a.workspace_key(K::Char('r'), KeyModifiers::CONTROL).is_some());
    assert_eq!(a.active().buffer.text(), "owner\tcopy\n");
    assert!(!a.active().context.remote.as_ref().unwrap().needs_check);
    assert!(a.active().buffer.history(HistoryDirection::Undo));
    assert_eq!(a.active().buffer.text(), "new draft\n");
    assert!(a.active().buffer.dirty);
    a.builtin(Builtin::CompareOwner, "");
    assert!(a.active().msg.contains("offline"));
    assert!(a.network.queue.is_empty());
    assert!(a.operations.pending.is_empty());
    assert_eq!(fs::read_to_string(file)?, "changed after review\n");
    Ok(())
}

#[test]
fn lost_file_replies_reconcile_after_both_sessions_restart() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir(&root)?;
    write(root.join("a.md"), "start\n")?;
    let client = dir.path().join("client.sqlite");
    let owner = dir.path().join("owner.sqlite");
    let mut a = Session::open_locked(&client, vec![], |_| {})?;
    let mut b = Session::open_locked(&owner, vec![root.clone()], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    a.select_workspace(1)?;
    exchange(&mut a, &mut b, &mut net);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    for (command, destination) in [(Builtin::NewFile, "b.md"), (Builtin::MoveFile, "c.md")] {
        if command == Builtin::MoveFile {
            a.active().replace(0, 0, "未保存");
        }
        a.builtin(command, destination);
        a.poll_network(&mut net.0);
        let start = Instant::now();
        loop {
            b.poll_network(&mut net.1);
            if let Some(Event::Response { id, result }) = net.0.poll()
                && matches!(a.network.pending[&id].tool, Op::Create | Op::Move)
            {
                result?;
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            sleep(Duration::from_millis(2));
        }
        drop((a, b, net));
        a = Session::open_locked(&client, vec![], |_| {})?;
        b = Session::open_locked(&owner, vec![], |_| {})?;
        net = Network::pair();
        a.network.enabled = Some(true);
        b.network.enabled = Some(true);
        assert_eq!(a.operations.pending.len(), 1);
        let intent = &a.operations.pending[0];
        let read = json!({"project":intent.args.project,"path":destination});
        assert!(b.serve_project_for(Some("other"), "read", &read)?["receipt"].is_null());
        exchange(&mut a, &mut b, &mut net);
        assert!(a.operations.pending.is_empty());
        let editor = a.active();
        assert_eq!(editor.context.remote.as_ref().unwrap().path, destination, "{}", editor.msg);
        assert_eq!(fs::read_to_string(root.join(destination))?, "");
    }
    assert_eq!(a.active().buffer.text(), "未保存");
    assert!(a.active().buffer.dirty);
    assert!(!root.join("b.md").exists());
    Ok(())
}

#[test]
fn focus_saves_the_departing_document_and_coalesces_only_confirmed_writes() -> Result<()> {
    use crate::watch::{save_on_leave, sync_on_focus};
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir(&root)?;
    let file = root.join("first.md");
    write(&file, "one\n")?;
    let mut a = Session::open_locked(&dir.path().join("a.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root.clone()], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    pick_book(&mut a);
    exchange(&mut a, &mut b, &mut net);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    let id = a.active().buffer.document_id().clone();
    a.builtin(Builtin::NewFile, "second.md");
    exchange(&mut a, &mut b, &mut net);
    a.active().replace(0, 0, "two\n");
    a.tabs[0].replace(0, 0, "first ");
    assert!(save_on_leave(&mut a, &id, |_, e| panic!("{e}")).changed);
    a.tabs[0].apply_format("new first one\n");
    save_on_leave(&mut a, &id, |_, e| panic!("{e}"));
    assert_eq!(a.operations.pending.len(), 1);
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(fs::read_to_string(&file)?, "new first one\n");
    assert_eq!(fs::read_to_string(root.join("second.md"))?, "");
    assert_eq!(a.explorer_active_path(), Some("second.md"));
    assert!(sync_on_focus(&mut a, true, |_, e| panic!("{e}")).changed);
    a.active().replace(0, 0, "new ");
    assert!(!a.active().buffer.published());
    a.builtin(Builtin::Write, "");
    assert!(a.active().msg.contains("Request already in progress"), "{}", a.active().msg);
    assert!(!a.active().buffer.published());
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(fs::read_to_string(root.join("second.md"))?, "two\n");
    write(&file, "outside\n")?;
    a.tabs[0].replace(0, 0, "draft ");
    save_on_leave(&mut a, &id, |_, e| panic!("{e}"));
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(fs::read_to_string(file)?, "outside\n");
    assert!(a.tabs[0].buffer.dirty);
    assert!(!save_on_leave(&mut a, &id, |_, e| panic!("{e}")).changed);
    Ok(())
}

#[test]
fn remote_files_keep_edits_follow_links_and_read_images_from_owner() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir_all(root.join("notes"))?;
    write(root.join("start.md"), "intro\n")?;
    let mut a = Session::open_locked(&dir.path().join("a.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root.clone()], |_| {})?;
    let mut net = Network::pair();
    a.network.enabled = Some(true);
    b.network.enabled = Some(true);
    exchange(&mut a, &mut b, &mut net);
    a.select_workspace(1)?;
    exchange(&mut a, &mut b, &mut net);
    a.workspace_picker_key(K::Enter);
    exchange(&mut a, &mut b, &mut net);
    a.builtin(Builtin::NewFile, "draft.md");
    exchange(&mut a, &mut b, &mut net);
    let draft = a.active();
    assert_eq!(draft.context.remote.as_ref().unwrap().path, "draft.md", "{}", draft.msg);
    let id = a.active().persistent_document_id().unwrap().to_owned();
    a.active().replace(0, 0, "local edits");
    for (command, path) in
        [(Builtin::RenameFile, "other.md"), (Builtin::MoveFile, "notes/other.md")]
    {
        a.builtin(command, path);
        exchange(&mut a, &mut b, &mut net);
        let e = a.active();
        assert_eq!(e.context.remote.as_ref().unwrap().path, path, "{}", e.msg);
        assert_eq!(e.persistent_document_id(), Some(id.as_str()));
        assert!(e.path.as_os_str().is_empty() && e.buffer.dirty);
        assert_eq!(e.buffer.text(), "local edits");
        assert_eq!(fs::read_to_string(root.join(path))?, "");
        assert!(b.all_tabs().any(|tab| tab.path == root.join(path)));
    }
    write(root.join("a b.md"), "line\n# 猫\n")?;
    let png = b"\x89PNG\r\n\x1a\n";
    write(root.join("picture.png"), png)?;
    let images = a.active().project_images().unwrap();
    let mut read = pin!(images.read("../picture.png"));
    let start = Instant::now();
    loop {
        b.poll_network(&mut net.1);
        if let Poll::Ready(result) = read.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            assert_eq!(result?, png);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        sleep(Duration::from_millis(2));
    }
    for path in [
        "../../escape.md",
        "%2fetc/secret.md",
        "file:///tmp/a.md",
        "..\\escape.md",
        "../.secret.md",
    ] {
        assert!(a.open_destination(path).is_err(), "{path}");
    }
    a.open_destination("../a%20b.md#%E7%8C%AB")?;
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.active().buffer.head, 5);
    a.open_destination("a%20b.md#")?;
    assert_eq!(a.active().buffer.head, 0);
    a.open_destination("./notes/other.md")?;
    assert_eq!(a.active().buffer.text(), "local edits");
    assert_eq!(a.active().persistent_document_id(), Some(id.as_str()));
    a.builtin(Builtin::Write, "");
    exchange(&mut a, &mut b, &mut net);
    assert!(!a.active().buffer.dirty, "{}", a.active().msg);
    assert_eq!(fs::read_to_string(root.join("notes/other.md"))?.trim(), "local edits");
    let link = a.link_file(Path::new("a b.md"), false)?;
    let uri = link.split_once("](").unwrap().1.strip_suffix(')').unwrap();
    assert_eq!(uri, crate::uri::Uri::project(&root, Path::new("a b.md")).to_string());
    assert!(
        a.open_destination("untitled://project/000000000000000000000000/start.md")
            .is_err()
    );
    a.open_destination(uri)?;
    exchange(&mut a, &mut b, &mut net);
    assert_eq!(a.explorer_active_path(), Some("a b.md"));
    assert_eq!(a.copy_link(a.panes.active(), false, false)?, link);
    let absolute = root.join("notes").join("other.md");
    assert_eq!(a.owner_path_label("notes/other.md").as_deref(), absolute.to_str());
    let permalink = a.link_file(Path::new("notes/other.md"), true)?;
    let uri = permalink.split_once("](").unwrap().1.strip_suffix(')').unwrap();
    assert!(uri.contains("/rev/"));
    a.open_destination(uri)?;
    assert_eq!(a.active().buffer.text().trim(), "local edits");
    Ok(())
}

#[test]
fn remote_files_reject_stale_moves_overwrites_and_unsafe_assets() -> Result<()> {
    let dir = temp_project()?;
    let root = dir.path().join("book");
    create_dir(&root)?;
    write(root.join("a.md"), "old")?;
    write(root.join("b.md"), "keep")?;
    write(root.join(".ignore"), "ignored.*\n")?;
    write(root.join("ignored.png"), b"\x89PNG\r\n\x1a\n")?;
    write(root.join("fake.png"), "private")?;
    File::create(root.join("large.png"))?.set_len(9 * 1024 * 1024)?;
    #[cfg(unix)]
    symlink(root.join("ignored.png"), root.join("alias.png"))?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![root.clone()], |_| {})?;
    let project = b.serve_project("projects", &json!({}))?[0]["id"].clone();
    let mut args = json!({"project":project,"path":"a.md"});
    args["base"] = b.serve_project("read", &args)?["base"].clone();
    for name in ["../escape.md", "b.md", "ignored.md", ".hidden.md", "notes.txt"] {
        args["destination"] = json!(name);
        assert!(b.serve_project("move", &args).is_err(), "{name}");
        assert!(
            b.serve_project("create", &json!({"project":project,"path":name}))
                .is_err()
        );
    }
    args["destination"] = json!("c.md");
    write(root.join("a.md"), "changed")?;
    assert!(b.serve_project("move", &args).is_err());
    assert_eq!(fs::read_to_string(root.join("a.md"))?, "changed");
    assert_eq!(fs::read_to_string(root.join("b.md"))?, "keep");
    for name in ["../outside.png", "a.md", "fake.png", "alias.png", "large.png", "ignored.png"] {
        assert!(
            b.serve_project("image", &json!({"project":project,"path":name}))
                .is_err(),
            "{name}"
        );
    }
    Ok(())
}
