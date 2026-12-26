#[cfg(test)]
use std::cmp::Reverse;
#[cfg(test)]
use std::env::var_os;
#[cfg(all(test, unix))]
use std::os::unix::fs::symlink;
#[cfg(test)]
use std::thread::spawn;
#[cfg(test)]
use std::time;
use std::{fs, path::PathBuf, process::Command, time::Instant};

use helix_core::{Range, Selection, Transaction};
#[cfg(test)]
use jiff::Timestamp;
#[cfg(test)]
use serde_json::to_value;
#[cfg(test)]
use store::inspection::timestamps;
#[cfg(test)]
use untitled_store::chat::Store;
#[cfg(test)]
use uuid::Uuid;

#[cfg(test)]
use super::super::GhostTextSource;
use super::*;
use crate::editor::{
    K, archive,
    archive::read as recover_revision,
    buffer::{Placement, SelectionForm, UndoStep},
    named::Outcome,
};
#[cfg(test)]
use crate::test_support::tempdir;

fn keys(e: &mut Editor, keys: &str) {
    for c in keys.chars() {
        e.key(if c == '\u{1b}' { K::Esc } else { K::Char(c) });
    }
}

fn close(session: &mut Session, db: &Path) -> Result<()> {
    keys(session.active(), ":q!");
    let Outcome::Close(last) = session.submit_command(&mut Vec::new(), |_| unreachable!()) else {
        panic!("force quit must close the tab");
    };
    session.close_tab(db, last)
}

fn select(e: &mut Editor) {
    let doc = e.buffer.document();
    e.buffer.set_selection(
        &doc,
        Selection::new([Range::new(2, 1), Range::new(4, 5)].into_iter().collect(), 1),
    );
}

#[test]
fn missing_database_is_initialized_but_invalid_database_is_preserved() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let session = Session::restore(&db)?;
    assert!(session.tabs.is_empty());
    let schema = fs::read(&db)?;
    assert!(schema.starts_with(b"SQLite format 3\0"));
    assert!(Session::restore(&db)?.tabs.is_empty());

    fs::write(&db, b"interrupted or corrupt session")?;
    let err = Session::open_locked(&db, Vec::new(), |_| unreachable!())
        .err()
        .expect("invalid database opened");
    assert!(err.to_string().contains(&db.display().to_string()));
    assert_eq!(fs::read(&db)?, b"interrupted or corrupt session");
    Ok(())
}

#[test]
fn background_cursor_survives_checkpoint_before_first_edit() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::restore(&db)?;
    s.add(None)?;
    s.active().replace(0, 0, "猫か\u{3099}犬");
    s.active().set_external_selection(3..3);
    s.add(None)?;
    s.persist(&db)?;

    let s = Session::restore(&db)?;
    assert_eq!(s.tabs[0].buffer.primary_range(), 3..9);
    assert!(!s.tabs[0].buffer.has_document_cache());
    s.persist(&db)?;
    let mut s = Session::restore(&db)?;
    s.panes.select(0);
    keys(s.active(), "d");
    assert_eq!(s.active().buffer.text(), "猫犬");
    keys(s.active(), "u");
    assert_eq!(s.active().buffer.text(), "猫か\u{3099}犬");
    Ok(())
}

#[test]
fn legacy_session_moves_once_with_drafts_and_undo_history() -> Result<()> {
    let dir = tempdir()?;
    let old = dir.path().join("session-v3.sqlite");
    let db = dir.path().join("session.sqlite");
    let mut session = Session::restore(&old)?;
    session.add(None)?;
    keys(session.active(), "i原稿\x1bAです\x1b");
    session.persist(&old)?;
    drop(session);

    let mut restored = Session::restore(&db)?;
    assert!(!old.exists());
    assert_eq!(restored.active().buffer.text(), "原稿です");
    keys(restored.active(), "u");
    assert_eq!(restored.active().buffer.text(), "原稿");
    restored.persist(&db)?;
    fs::write(&old, b"do not replace either file")?;
    assert_eq!(Session::restore(&db)?.active().buffer.text(), "原稿");
    assert_eq!(fs::read(old)?, b"do not replace either file");
    Ok(())
}

#[test]
fn undo_reload_restores_the_draft_after_restart() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let path = dir.path().join("note.md");
    fs::write(&path, "本文")?;
    let mut session = Session::restore(&db)?;
    session.add(Some(path.clone()))?;
    session.active().apply_format("下書きの本文");
    assert!(session.active().buffer.dirty);
    session.active().reload_from_disk();
    session.persist(&db)?;

    let mut restored = Session::restore(&db)?;
    assert_eq!(restored.active().buffer.text(), "本文");
    restored.active().key(K::Char('u'));
    assert_eq!(restored.active().buffer.text(), "下書きの本文");
    assert!(restored.active().buffer.dirty);
    assert_eq!(fs::read_to_string(path)?, "本文");
    Ok(())
}

#[test]
fn gui_settings_survive_checkpoints_and_session_restarts() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    assert!(!session.show_input_origins);
    assert!(!session.ime_decisions);
    assert!(!session.nes_enabled);

    session.show_input_origins = true;
    session.ime_decisions = true;
    session.nes_enabled = true;
    session.display.sidebar_width = Some(312.5);
    session.display.files_width = Some(218.);
    session.prepare_sqlite_checkpoint(&db)?()?;
    let mut session = Session::restore(&db)?;
    assert!(session.show_input_origins);
    assert!(session.ime_decisions);
    assert!(session.nes_enabled);
    assert_eq!(session.display.terminal_height, None);

    session.show_input_origins = false;
    session.ime_decisions = false;
    session.nes_enabled = false;
    session.display.terminal_height = Some(256.);
    session.persist(&db)?;
    let session = Session::restore(&db)?;
    assert!(!session.show_input_origins);
    assert!(!session.ime_decisions);
    assert!(!session.nes_enabled);
    assert_eq!(session.display.sidebar_width, Some(312.5));
    assert_eq!(session.display.files_width, Some(218.));
    assert_eq!(session.display.terminal_height, Some(256.));
    let state = to_value(&session)?;
    assert_eq!(state["sidebar_width"], 312.5);
    assert!(state.get("display").is_none());
    Ok(())
}

#[test]
fn file_browser_order_survives_session_restarts() -> Result<()> {
    use crate::editor::session::FileOrder;

    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    assert_eq!(session.display.file_browser_order, FileOrder::Name);
    for order in [FileOrder::Modified, FileOrder::Created, FileOrder::Name] {
        session.display.file_browser_order = order;
        session.prepare_sqlite_checkpoint(&db)?()?;
        session = Session::restore(&db)?;
        assert_eq!(session.display.file_browser_order, order);
    }
    Ok(())
}

#[test]
fn failed_close_keeps_the_tab_and_preserves_the_last_checkpoint() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let backup = dir.path().join("backup.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    keys(session.active(), "iBefore\x1b");
    session.persist(&db)?;
    fs::rename(&db, &backup)?;
    keys(session.active(), "A and after\x1b");
    assert!(close(&mut session, &db).is_err());
    assert!(!db.exists());
    assert_eq!(session.tabs.len(), 1);
    assert!(session.closed_ids.is_empty());
    assert_eq!(session.active().buffer.text(), "Before and after");
    assert_eq!(Session::restore(&backup)?.active().buffer.text(), "Before");
    fs::rename(&backup, &db)?;
    close(&mut session, &db)?;
    let mut session = Session::restore(&db)?;
    assert!(session.reopen_closed_tab()?);
    assert_eq!(session.active().buffer.text(), "Before and after");
    Ok(())
}

#[test]
fn timestamps_distinguish_group_edits_from_checkpoints() -> Result<()> {
    use std::thread::sleep;

    let dir = tempdir()?;
    let db = dir.path().join("timestamps.sqlite");
    let file = dir.path().join("note.txt");
    fs::write(&file, "before")?;
    let mut session = Session::restore(&db)?;
    session.add(Some(file.clone()))?;
    let id = document_id(session.active()).unwrap().to_owned();
    let clock = || Timestamp::now().as_millisecond();
    let first_edit = clock();
    keys(session.active(), "iA");
    let end_first_edit = clock();
    let uuid = session.active().buffer.undo.back().unwrap().uuid;
    assert_eq!(uuid.get_version_num(), 7);
    sleep(time::Duration::from_millis(10));
    session.persist(&db)?;
    assert_eq!(store::revisions(&db, &id)?[&2].uuid, uuid);

    let read = || timestamps(&db, &id, &file, 2);
    let first = read()?;
    assert!((first_edit..=end_first_edit).contains(&first[0].0));
    assert_eq!(first[0].0, first[0].1);
    for &(created, updated) in &first[1..] {
        assert!(created > end_first_edit);
        assert_eq!(updated, created);
    }

    let last_edit = clock();
    keys(session.active(), "B\x1b");
    let end_last_edit = clock();
    sleep(time::Duration::from_millis(10));
    session.persist(&db)?;
    let second = read()?;
    assert_eq!(store::revisions(&db, &id)?[&2].uuid, uuid);
    assert_eq!(first.map(|t| t.0), second.map(|t| t.0));
    assert!((last_edit..=end_last_edit).contains(&second[0].1));
    assert!(second[0].1 > first[0].1);
    assert!(second[1].1 > end_last_edit);
    assert_eq!(second[1].1, second[2].1);
    assert_eq!(second[3], first[3]);

    // A checkpoint for another tab must not make this file look recently edited.
    session.add(None)?;
    keys(session.active(), "iother\x1b");
    sleep(time::Duration::from_millis(10));
    session.persist(&db)?;
    let third = read()?;
    assert!(third[1].1 > second[1].1);
    assert_eq!(third[2], second[2]);
    session.panes.select(0);
    session.persist(&db)?;

    drop(session);
    let mut session = Session::restore(&db)?;
    session.persist(&db)?;
    assert_eq!(read()?[2], second[2]);
    keys(session.active(), "uU");
    assert_eq!(session.active().buffer.text(), "ABbefore");
    session.persist(&db)?;
    assert_eq!(read()?[0], second[0]);
    Ok(())
}

#[test]
fn pending_and_failed_checkpoints_do_not_hide_cursor_changes() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let backup = dir.path().join("backup.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    keys(session.active(), "iabc\x1bgh");
    session.persist(&db)?;
    let id = document_id(session.active()).unwrap().to_owned();
    let original = store::checkpoint(&db, &id)?;
    keys(session.active(), "l");
    let moved = session.prepare_sqlite_checkpoint(&db)?;
    keys(session.active(), "h");
    let returned = session.prepare_sqlite_checkpoint(&db)?;
    moved()?;
    assert_eq!(store::checkpoint(&db, &id)?.state, original.state);
    assert_eq!(Session::restore(&db)?.active().buffer.head(), 1);
    returned()?;
    assert_eq!(Session::restore(&db)?.active().buffer.head(), 0);

    keys(session.active(), "l");
    fs::rename(&db, &backup)?;
    assert!(session.persist(&db).is_err());
    fs::rename(&backup, &db)?;
    session.persist(&db)?;
    assert_eq!(Session::restore(&db)?.active().buffer.head(), 1);
    assert_eq!(store::checkpoint(&db, &id)?.updated_at, original.updated_at);
    Ok(())
}

#[test]
fn workspace_positions_follow_tabs_until_the_next_edit() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    keys(session.active(), "i猫犬鳥\x1bgh");
    session.add(None)?;
    keys(session.active(), "iabcdef\x1bgh");
    session.persist(&db)?;
    keys(&mut session.tabs[0], "l");
    select(session.active());
    session.active().top = 2;
    session.persist(&db)?;
    let mut session = Session::restore(&db)?;
    assert_eq!(session.tabs[0].buffer.head(), 3);
    assert_eq!(session.active().buffer.spans.ranges.as_slice(), [(2, 1), (4, 5)]);
    assert_eq!(session.active().buffer.spans.primary, 1);
    assert_eq!(session.active().top, 2);
    session.panes.select(0);
    keys(session.active(), "i雨\x1b");
    let head = session.active().buffer.head();
    session.persist(&db)?;
    let mut session = Session::restore(&db)?;
    assert_eq!(session.active().buffer.text(), "猫雨犬鳥");
    assert_eq!(session.active().buffer.head(), head);
    assert_eq!(session.tabs[1].buffer.spans.primary, 1);
    keys(session.active(), "u");
    assert_eq!(session.active().buffer.text(), "猫犬鳥");
    Ok(())
}

#[test]
fn keys_and_recovery_across_processes() -> Result<()> {
    const CHILD: &str = "UNTITLED_REVISION_SQLITE_CHILD";
    if let Some(folder) = var_os(CHILD) {
        let folder = PathBuf::from(folder);
        let db = folder.join("session.sqlite");
        let source = folder.join("note.txt");
        let mut restored = Session::restore(&db)?;
        let mut control = Session::default();
        control.add(None)?;
        keys(control.active(), "i猫犬鳥星月\x1b");
        select(control.active());
        keys(control.active(), "i別案\x1bu");
        let id = document_id(&restored.tabs[0]).unwrap().to_owned();
        assert_eq!(restored.tabs.len(), 1);
        assert_eq!(revision_parents(&db, &id)?, [(1, 0), (2, 1), (3, 1)]);
        assert_eq!(recover_revision(&db, &id, 2)?, "猫旧案犬鳥星旧案月");
        assert_eq!(recover_revision(&db, &id, 0)?, "");
        for (key, text) in [
            ("", "猫犬鳥星月"),
            ("U", "猫別案犬鳥星別案月"),
            ("U", "猫別案犬鳥星別案月"),
            ("u", "猫犬鳥星月"),
            ("u", ""),
            ("U", "猫犬鳥星月"),
            ("U", "猫別案犬鳥星別案月"),
        ] {
            keys(restored.active(), key);
            keys(control.active(), key);
            let actual = &restored.active().buffer;
            let expected = &control.active().buffer;
            assert_eq!(actual.text(), text, "key {key}");
            assert_eq!(actual.spans.ranges, expected.spans.ranges, "key {key}");
            assert_eq!(actual.spans.primary, expected.spans.primary, "key {key}");
            assert_eq!(actual.head, expected.head, "key {key}");
        }
        let mut archived = closed_documents(&db)?
            .into_iter()
            .map(|id| recover_document(&db, &id))
            .collect::<Result<Vec<_>>>()?;
        archived.sort_by_key(|e| e.path.clone());
        assert_eq!(archived.len(), 2);
        assert_eq!(archived[0].buffer.text(), "閉じた下書き");
        let scratch = document_id(&archived[0]).unwrap();
        assert_eq!(revision_parents(&db, scratch)?, [(1, 0), (2, 0)]);
        assert_eq!(recover_revision(&db, scratch, 1)?, "未保存の旧案");
        assert_eq!(archived[1].path, source);
        assert_eq!(archived[1].buffer.text(), "公開前原本👩‍💻\n");
        keys(&mut archived[1], "u");
        assert_eq!(archived[1].buffer.text(), "原本👩‍💻\n");
        keys(&mut archived[1], "U");
        assert_eq!(archived[1].buffer.text(), "公開前原本👩‍💻\n");
        assert_eq!(fs::read_to_string(source)?, "原本👩‍💻\n");
        return Ok(());
    }
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let source = dir.path().join("note.txt");
    fs::write(&source, "原本👩‍💻\n")?;
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    keys(session.active(), "i猫犬鳥星月\x1b");
    select(session.active());
    keys(session.active(), "i旧");
    session.persist(&db)?; // save the still-open insert group
    keys(session.active(), "案\x1bu");
    keys(session.active(), "i別案\x1bu"); // discard the completed old Redo group
    session.add(None)?;
    keys(session.active(), "i未保存の旧案\x1bui閉じた下書き\x1b");
    close(&mut session, &db)?;
    session.add(Some(source))?;
    keys(session.active(), "i公開前\x1b");
    close(&mut session, &db)?;
    drop(session);
    assert!(
        Command::new(std::env::current_exe()?)
            .args(["--exact", "editor::revision_sqlite::tests::keys_and_recovery_across_processes"])
            .env(CHILD, dir.path())
            .status()?
            .success()
    );
    Ok(())
}

#[test]
fn restore_follows_the_active_branch_across_history_pages() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("branches.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    let e = session.active();
    keys(e, "i猫\x1b");
    for _ in 0..1024 {
        keys(e, "i犬\x1bu");
    }
    keys(e, "i鳥\x1bu");
    session.persist(&db)?;
    drop(session);

    let mut restored = Session::restore(&db)?;
    let e = restored.active();
    assert_eq!(e.buffer.text(), "猫");
    let snapshot = e.prepare_revision_snapshot(Vec::new())?;
    keys(e, "u");
    assert_eq!(e.buffer.text(), "");
    keys(e, "UU");
    assert_eq!(e.buffer.text(), "鳥猫");
    keys(e, "i魚\x1b");
    restored.persist(&db)?;
    assert_eq!(snapshot()?.node_ids().len(), 1026);
    Ok(())
}

#[test]
fn checkpoint_keeps_a_group_extended_and_discarded_during_the_write() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("branches.sqlite");
    let file = dir.path().join("note.txt");
    fs::write(&file, "原本")?;
    let mut session = Session::restore(&db)?;
    session.add(Some(file))?;
    let id = document_id(session.active()).unwrap().to_owned();
    keys(session.active(), "i猫");
    let save = session.prepare_sqlite_checkpoint(&db)?;
    keys(session.active(), "犬\x1bui鳥\x1b");
    save()?;
    assert_eq!(recover_revision(&db, &id, 2)?, "猫原本");
    session.persist(&db)?;
    assert_eq!(recover_revision(&db, &id, 1)?, "原本");
    assert_eq!(recover_revision(&db, &id, 2)?, "猫犬原本");
    assert_eq!(recover_revision(&db, &id, 3)?, "鳥原本");
    Ok(())
}

#[test]
fn overlapping_checkpoints_preserve_branches_before_and_after_acknowledgement() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("branches.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    let id = document_id(session.active()).unwrap().to_owned();
    keys(session.active(), "i猫");
    let first = session.prepare_sqlite_checkpoint(&db)?;
    keys(session.active(), "犬\x1bui鳥");
    let second = session.prepare_sqlite_checkpoint(&db)?;
    first()?;
    second()?;
    assert_eq!(recover_revision(&db, &id, 1)?, "猫犬");
    assert_eq!(recover_revision(&db, &id, 2)?, "鳥");

    // Neither completion has reached the editor. Grow the second group and branch again.
    keys(session.active(), "魚\x1bui月\x1b");
    let before = session.active().revision_snapshot()?;
    session.apply_checkpoint_commits();
    assert_eq!(session.active().buffer.revision_snapshot().0, 2);
    assert_eq!(session.active().revision_snapshot()?, before);
    session.persist(&db)?;
    assert_eq!(recover_revision(&db, &id, 2)?, "鳥魚");
    assert_eq!(recover_revision(&db, &id, 3)?, "月");
    assert_eq!(Session::restore(&db)?.active().revision_snapshot()?, before);
    Ok(())
}

#[test]
fn recovery_keeps_revisions_evicted_from_live_undo() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("eviction.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    let half = "a".repeat(8 * 1024 * 1024);
    session.active().replace(0, 0, &half);
    session.active().replace(0, 0, &half);
    keys(session.active(), "u");
    session.persist(&db)?;
    drop(session);

    let mut restored = Session::restore(&db)?;
    let e = restored.active();
    let id = document_id(e).unwrap().to_owned();
    assert_eq!(revision_parents(&db, &id)?, [(1, 0), (2, 1)]);
    assert_eq!(recover_revision(&db, &id, 0)?, "");
    keys(e, "u"); // The archived first edit is outside the ordinary Undo window.
    assert_eq!(e.buffer.text().len(), half.len());
    keys(e, "U");
    assert_eq!(e.buffer.text().len(), half.len() * 2);
    Ok(())
}

#[test]
fn checkpoints_share_saved_text_but_preserve_a_distinct_disk_baseline() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let file = dir.path().join("note.txt");
    fs::write(&file, "原本")?;
    let mut s = Session::restore(&db)?;
    s.add(Some(file))?;
    let id = document_id(s.active()).unwrap().to_owned();
    for (input, copies) in [("", 1), ("i仮案\x1b", 2), ("u", 1)] {
        keys(s.active(), input);
        s.persist(&db)?;
        let state = String::from_utf8(store::checkpoint(&db, &id)?.state).unwrap();
        assert_eq!(state.matches("原本").count(), copies);
        s = Session::restore(&db)?;
        let b = &s.active().buffer;
        assert_eq!(b.baseline.as_ref().unwrap().as_str(), "原本");
        assert_eq!(b.text(), if copies == 1 { "原本" } else { "仮案原本" });
    }
    Ok(())
}

#[test]
fn file_reopen_keeps_identity_but_starts_at_disk_revision() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let file = dir.path().join("note.txt");
    fs::write(&file, "原本\n")?;
    let mut s = Session::restore(&db)?;
    s.add(Some(file.clone()))?;
    let id = document_id(s.active()).unwrap().to_owned();
    keys(s.active(), "i保存\x1b:w");
    assert_eq!(s.submit_command(&mut Vec::new(), |_| unreachable!()), Outcome::Done);
    assert_eq!(fs::read_to_string(&file)?, "保存原本\n");
    keys(s.active(), "i旧案\x1b");
    assert_eq!(s.active().buffer.text(), "保旧案存原本\n");
    let archived = s.active().buffer.revisions.as_ref().unwrap().current;
    close(&mut s, &db)?;
    drop(s);

    let mut s = Session::restore(&db)?;
    s.add(Some(dir.path().join("./note.txt")))?;
    let e = s.active();
    assert_eq!(document_id(e), Some(id.as_str()));
    keys(e, "U");
    assert_eq!(e.buffer.text(), "保存原本\n");
    keys(e, "u");
    assert_eq!(e.buffer.text(), "原本\n");
    keys(e, "Uhi新案\x1b");
    assert_eq!(e.buffer.revisions.as_ref().unwrap().current, archived + 1);
    close(&mut s, &db)?;
    assert_eq!(revision_parents(&db, &id)?, [(1, 0), (2, 1), (3, 2), (4, 2)]);
    assert_eq!(recover_revision(&db, &id, archived)?, "保旧案存原本\n");
    assert_eq!(fs::read_to_string(&file)?, "保存原本\n");

    fs::write(&file, "外部更新\n")?;
    s.add(Some(file.clone()))?;
    let e = s.active();
    assert_eq!(document_id(e), Some(id.as_str()));
    keys(e, "uU");
    assert_eq!(e.buffer.text(), "外部更新\n");
    s.persist(&db)?;
    assert_eq!(revision_parents(&db, &id)?.last(), Some(&(5, 0)));
    assert_eq!(recover_revision(&db, &id, archived)?, "保旧案存原本\n");

    // A clean tab also keeps its UUID if the file changes while the editor is off.
    drop(s);
    fs::write(&file, "再起動前の更新\n")?;
    let mut s = Session::restore(&db)?;
    assert_eq!(document_id(s.active()), Some(id.as_str()));
    assert_eq!(s.active().buffer.text(), "再起動前の更新\n");
    s.persist(&db)?;
    assert_eq!(revision_parents(&db, &id)?.last(), Some(&(6, 0)));
    assert_eq!(recover_revision(&db, &id, 5)?, "外部更新\n");
    Ok(())
}

#[test]
fn late_autosave_cannot_replace_a_completed_close() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::restore(&db)?;
    s.add(None)?;
    let id = document_id(s.active()).unwrap().to_owned();
    keys(s.active(), "iBefore");
    let stale = s.prepare_sqlite_checkpoint(&db)?;
    keys(s.active(), " and after\x1b");
    close(&mut s, &db)?;
    spawn(stale).join().unwrap()?;
    let mut restored = Session::restore(&db)?;
    assert_ne!(document_id(restored.active()), Some(id.as_str()));
    assert!(restored.reopen_closed_tab()?);
    assert_eq!(document_id(restored.active()), Some(id.as_str()));
    assert_eq!(restored.active().buffer.text(), "Before and after");
    keys(restored.active(), "u");
    assert!(restored.active().buffer.text().is_empty());
    Ok(())
}

#[test]
fn project_move_preserves_dirty_branches_and_rebinds_closed_history() -> Result<()> {
    use crate::editor::session::FileOperation;

    let dir = tempdir()?;
    let root = dir.path();
    let db = root.join("session.sqlite");
    let original = root.join("original.md");
    let moved = root.join("chapters/01.md");
    fs::create_dir(root.join("chapters"))?;
    fs::write(&original, "original\n")?;
    let mut s = Session::restore(&db)?;
    s.open_folder(root)?;
    s.add(Some(original.clone()))?;
    let id = document_id(s.active()).unwrap().to_owned();
    keys(s.active(), "iold \x1buiNew \x1b");
    let late = s.prepare_sqlite_checkpoint(&db)?;
    let pending = s.prepare_file_operation(FileOperation::Move {
        from: "original.md".into(),
        path: "chapters/01.md".into(),
        text: Arc::new("New original\n".into()),
    })?;
    assert!(!moved.exists());
    s.apply_file_operation(pending)?;
    assert_eq!(s.active().path, moved);
    assert!(s.active().buffer.dirty);
    late()?;
    drop(s);

    assert!(!original.exists());
    assert!(!has_binding(&db, &original)?);
    assert_eq!(fs::read_to_string(&moved)?, "original\n");
    let mut s = Session::restore(&db)?;
    assert_eq!(s.active().path, moved);
    assert_eq!(document_id(s.active()), Some(id.as_str()));
    assert_eq!(s.active().buffer.text(), "New original\n");
    assert!(s.active().buffer.dirty);
    assert_eq!(revision_parents(&db, &id)?, [(1, 0), (2, 1), (3, 1)]);
    assert_eq!(recover_revision(&db, &id, 2)?, "old original\n");
    keys(s.active(), "u");
    assert_eq!(s.active().buffer.text(), "original\n");
    keys(s.active(), "U");
    assert_eq!(s.active().buffer.text(), "New original\n");
    assert_eq!(s.active().path, moved);
    close(&mut s, &db)?;
    let pending = s.prepare_file_operation(FileOperation::Move {
        from: "chapters/01.md".into(),
        path: "chapters/intro.md".into(),
        text: Arc::new("original\n".into()),
    })?;
    s.apply_file_operation(pending)?;
    let renamed = root.join("chapters/intro.md");
    assert_eq!(recover_document(&db, &id)?.path, renamed);
    s.open_conversation_document(&id)?;
    assert_eq!(s.active().path, renamed);
    assert_eq!(document_id(s.active()), Some(id.as_str()));
    fs::write(&original, "another document")?;
    s.add(Some(original))?;
    assert_ne!(document_id(s.active()), Some(id.as_str()));
    Ok(())
}

#[test]
fn disk_saves_capture_formatted_bytes_and_survive_overlapping_checkpoints() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let path = dir.path().join("draft.md");
    fs::write(&path, "日本語Rust入門\n")?;
    let mut s = Session::restore(&db)?;
    s.open_folder(dir.path())?;
    s.add(Some(path.clone()))?;
    let id = document_id(s.active()).unwrap().to_owned();
    s.persist(&db)?;
    assert!(store::history_rows(&db, &id, &path)?[0].blob.is_none());

    s.active().save_file("")?;
    assert_eq!(fs::read_to_string(&path)?, "日本語 Rust 入門\n");
    let first = s.prepare_sqlite_checkpoint(&db)?;
    keys(s.active(), "iA ");
    assert!(s.active().sync_with_disk(true)?);
    keys(s.active(), "B ");
    first()?;
    let rows = archive::history_rows(&db, &id, &path)?;
    assert_eq!(rows, store::history_rows(&db, &id, &path)?);
    assert_eq!(rows.len(), 2);
    // git hash-object --stdin for the formatted UTF-8 bytes, including the newline.
    let blob = rows[0].blob.as_ref().unwrap();
    let hex = blob.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    assert_eq!(hex, "41e7a321f58af544fa2180e4dcf721890a2e3ba4");
    assert_eq!(recover_revision(&db, &id, rows[0].revision)?, "日本語 Rust 入門\n");
    fs::write(&path, "external\n")?;
    assert!(s.active().save_file("").is_err());
    s.persist(&db)?;
    let rows = store::history_rows(&db, &id, &path)?;
    assert_eq!(rows.len(), 4);
    assert!(rows[0].blob.is_none());
    assert!(rows[1].blob.is_some());
    assert_eq!(recover_revision(&db, &id, rows[1].revision)?, "A 日本語 Rust 入門\n");
    assert!(rows[2].blob.is_some());
    assert!(rows[3].blob.is_none());
    Ok(())
}

#[test]
fn save_as_keeps_both_path_identities_and_copies_branch_history() -> Result<()> {
    use crate::editor::named::Builtin;

    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let source = dir.path().join("source.txt");
    let target = dir.path().join("target.txt");
    fs::write(&source, "original\n")?;
    #[cfg(unix)]
    let target = {
        let alias = dir.path().join("alias");
        symlink(dir.path(), &alias)?;
        alias.join(target.file_name().unwrap())
    };
    let mut s = Session::restore(&db)?;
    s.open_folder(dir.path())?;
    s.add(Some(source.clone()))?;
    let original = document_id(s.active()).unwrap().to_owned();
    keys(s.active(), "iold \x1buiCopy of \x1b");
    assert_eq!(s.builtin(Builtin::Write, target.to_str().unwrap()), Outcome::Done);
    assert_eq!(s.active().path, target.canonicalize()?);
    let copy = document_id(s.active()).unwrap().to_owned();
    assert_ne!(original, copy);
    assert_eq!(fs::read_to_string(&source)?, "original\n");
    assert_eq!(fs::read_to_string(&target)?, "Copy of original\n");
    keys(s.active(), "uU");
    assert_eq!(s.active().buffer.text(), "Copy of original\n");
    s.add(Some(source.clone()))?;
    assert_eq!(document_id(s.active()), Some(original.as_str()));
    assert_eq!(s.active().buffer.text(), "original\n");
    assert_eq!(s.builtin(Builtin::WriteQuit, target.to_str().unwrap()), Outcome::Done);
    assert_eq!(s.active().path, source);
    assert_eq!(fs::read_to_string(&target)?, "Copy of original\n");
    s.persist(&db)?;
    let rows = store::history_rows(&db, &copy, &target.canonicalize()?)?;
    assert_eq!(rows[0].revision, 3);
    assert!(rows[0].blob.is_some());
    assert!(rows[1..].iter().all(|row| row.blob.is_none()));
    assert!(
        store::history_rows(&db, &original, &source)?
            .iter()
            .all(|row| row.blob.is_none())
    );
    drop(s);

    let mut s = Session::restore(&db)?;
    s.add(Some(target))?;
    assert_eq!(document_id(s.active()), Some(copy.as_str()));
    keys(s.active(), "u");
    assert_eq!(s.active().buffer.text(), "original\n");
    keys(s.active(), "U");
    assert_eq!(s.active().buffer.text(), "Copy of original\n");
    for id in [original, copy] {
        assert_eq!(revision_parents(&db, &id)?, [(1, 0), (2, 1), (3, 1)]);
        assert_eq!(recover_revision(&db, &id, 2)?, "old original\n");
    }
    Ok(())
}

#[test]
fn scratch_reopen_keeps_uuid_and_continues_revision_numbers() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::restore(&db)?;
    s.add(None)?;
    let id = document_id(s.active()).unwrap().to_owned();
    keys(s.active(), "i下書き\x1b");
    close(&mut s, &db)?;
    drop(s);

    let mut s = Session::restore(&db)?;
    assert_ne!(document_id(s.active()), Some(id.as_str()));
    assert!(s.reopen_closed_tab()?);
    assert_eq!(document_id(s.active()), Some(id.as_str()));
    keys(s.active(), "u");
    assert!(s.active().buffer.text().is_empty());
    keys(s.active(), "U");
    assert_eq!(s.active().buffer.text(), "下書き");
    keys(s.active(), "i続き\x1b");
    let count = s.tabs.len();
    assert!(!s.reopen_closed_tab()?);
    assert_eq!(s.tabs.len(), count);
    s.persist(&db)?;
    assert_eq!(revision_parents(&db, &id)?, [(1, 0), (2, 1)]);
    assert!(!closed_documents(&db)?.contains(&id));
    Ok(())
}

#[test]
fn scratch_with_chat_reopens_empty_and_keeps_identity_on_first_save() -> Result<()> {
    use untitled_store::chat::{self, Message, Role, Thread};

    use crate::editor::named::Builtin;
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut store = Store::open(&chat::path(&db))?;
    for (index, draft) in ["未送信", "", ""].into_iter().enumerate() {
        let mut session = Session::restore(&db)?;
        session.add(None)?;
        let id = document_id(session.active()).unwrap().to_owned();
        let mut thread = Thread {
            document: Some(id.clone()),
            draft: draft.into(),
            ..Default::default()
        };
        if index == 1 {
            thread.messages.push(Message::new(Role::User, "相談"));
        }
        store.save(&mut thread)?;
        close(&mut session, &db)?;
        drop(session);
        let mut session = Session::restore(&db)?;
        if index == 2 {
            assert!(!store::inspection::contains(&db, &id)?);
            continue;
        }
        session.open_conversation_document(&id)?;
        assert!(session.active().buffer.text().is_empty());
        let path = dir.path().join(format!("draft{index}.md"));
        assert_eq!(session.builtin(Builtin::Write, path.to_str().unwrap()), Outcome::Done);
        assert_eq!(document_id(session.active()), Some(id.as_str()));
        assert_eq!(store.latest(document_id(session.active()))?, Some(thread));
        close(&mut session, &db)?;
        fs::remove_file(path)?;
        let count = session.tabs.len();
        assert!(session.open_conversation_document(&id).is_err());
        assert_eq!(session.tabs.len(), count);
    }
    Ok(())
}

#[test]
fn closing_scratch_discards_only_unedited_empty_tabs() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::restore(&db)?;
    for edit in ["iDeleted\x1b%d", "iUndone\x1bu"] {
        s.add(None)?;
        keys(s.active(), edit);
        assert!(s.active().buffer.text().is_empty());
        close(&mut s, &db)?;
    }

    for checkpoint in [false, true] {
        s.add(None)?;
        let id = document_id(s.active()).unwrap().to_owned();
        if checkpoint {
            s.persist(&db)?;
        }
        let late_save = s.prepare_sqlite_checkpoint(&db)?;
        close(&mut s, &db)?;
        late_save()?;
        assert!(!store::inspection::contains(&db, &id)?);
    }

    let mut s = Session::restore(&db)?;
    for (key, text) in [("U", "Undone"), ("u", "Deleted")] {
        assert!(s.reopen_closed_tab()?);
        assert!(s.active().buffer.text().is_empty());
        keys(s.active(), key);
        assert_eq!(s.active().buffer.text(), text);
    }
    assert!(!s.reopen_closed_tab()?);
    Ok(())
}

#[test]
fn archive_pairs_follow_grouped_and_abandoned_branches() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("branches.sqlite");
    let mut session = Session::restore(&db)?;
    session.add(None)?;
    let editor = session.active();
    let id = document_id(editor).unwrap().to_owned();
    let mut texts = vec![String::new()];
    for edit in ["i猫\x1b", "i旧\x1b", "i案\x1b", "uui新\x1b", "i稿\x1b"] {
        keys(editor, edit);
        texts.push(editor.buffer.text().to_owned());
    }
    session.persist(&db)?;
    assert_eq!(revision_parents(&db, &id)?, [(1, 0), (2, 1), (3, 2), (4, 1), (5, 4)]);
    assert_eq!(archive::read(&db, &id, 3)?, texts[3]);
    for (base, target) in [(0, 1), (1, 3), (2, 3), (1, 4), (4, 5), (3, 4)] {
        let pair = archive::read_pair(&db, &id, base, target)?;
        assert_eq!(pair, (texts[base as usize].clone(), texts[target as usize].clone()));
    }
    assert!(archive::read_pair(&db, &id, 99, 3).is_err());
    assert!(archive::read_pair(&db, &id, 1, 99).is_err());
    let (_, mut graph) = store::document(&db, &id)?;
    graph.remove(&1);
    assert!(route(&graph, 5, 5).is_err());
    assert!(route(&graph, 5, 3).is_err());
    Ok(())
}

#[test]
fn archive_visits_branches_and_opens_by_identity() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let file = dir.path().join("猫.txt");
    fs::write(&file, "原本👩‍💻")?;
    let mut s = Session::restore(&db)?;
    s.add(None)?;
    let scratch = document_id(s.active()).unwrap().to_owned();
    keys(s.active(), "i猫犬鳥星月\x1b");
    select(s.active());
    keys(s.active(), "i旧案\x1bui別案\x1bu");
    close(&mut s, &db)?;
    s.add(Some(file.clone()))?;
    let named = document_id(s.active()).unwrap().to_owned();
    keys(s.active(), "i未保存\x1b");
    close(&mut s, &db)?;

    let entries = archive::documents(&db)?;
    assert!(entries.windows(2).all(|w| w[0].updated_at >= w[1].updated_at));
    let draft = entries.iter().find(|e| e.id == scratch).unwrap();
    assert!(draft.closed);
    assert_eq!(draft.title, "[scratch]");
    assert_eq!(draft.current, 1);
    assert_eq!(entries.iter().find(|e| e.id == named).unwrap().title, "猫.txt");
    let visible = [file.clone()].into();
    let project = archive::workspace_documents(&db, Some(&visible), |_| false)?;
    assert_eq!(project.len(), 1);
    assert!(project[0].closed && project[0].id == named);
    let open = archive::workspace_documents(&db, None, |id| id == scratch)?;
    assert_eq!(open.len(), 1);
    assert!(!open[0].closed && open[0].id == scratch);
    let rows = archive::revisions(&db, &scratch)?;
    assert_eq!(rows.iter().map(|&(r, p, _)| (r, p)).collect::<Vec<_>>(), [(3, 1), (2, 1), (1, 0)]);
    assert_eq!(archive::read(&db, &scratch, 2)?, "猫旧案犬鳥星旧案月");
    let mut versions = Vec::new();
    archive::visit(&db, &scratch, |r, text| {
        versions.push((r.ids.0, r.timestamps.1, text.to_owned()));
        true
    })?;
    versions.sort_unstable_by_key(|v| Reverse(v.0));
    assert_eq!(versions.len(), rows.len());
    for ((r, updated, text), (id, _, timestamp)) in versions.into_iter().zip(rows) {
        assert_eq!((r, updated), (id, timestamp));
        assert_eq!(text, archive::read(&db, &scratch, r)?);
    }
    let mut visits = 0;
    archive::visit(&db, &named, |_, text| {
        visits += 1;
        assert_eq!(text, "原本👩‍💻");
        false
    })?;
    assert_eq!(visits, 1);
    let mut s = Session::restore(&db)?;
    s.open_archived(&scratch)?;
    assert_eq!(s.active().buffer.text(), "猫犬鳥星月");
    s.open_archived(&named)?;
    assert_eq!(s.active().buffer.text(), "原本👩‍💻");
    keys(s.active(), "i下書き\x1b");
    close(&mut s, &db)?;
    fs::remove_file(&file)?;
    let count = s.tabs.len();
    s.open_archived(&named)?;
    let copy = s.active();
    assert!(copy.path.as_os_str().is_empty());
    assert_ne!(document_id(copy), Some(named.as_str()));
    assert_eq!(copy.buffer.text(), "下書き原本👩‍💻");
    assert!(copy.buffer.dirty);
    s.persist(&db)?;
    assert!(!file.exists());
    s.open_archived(&scratch)?;
    assert_eq!(document_id(s.active()), Some(scratch.as_str()));
    assert_eq!(s.tabs.len(), count + 1);
    Ok(())
}

#[test]
fn disconnected_ghosttext_restores_shared_baseline_and_undo() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::restore(&db)?;
    s.add(None)?;
    let e = s.active();
    e.ghosttext_connected = true;
    e.ghosttext_source = Some(GhostTextSource {
        host: Some("browser.example".into()),
        page_url: None,
        field_id: None,
    });
    e.accept_disk_text("旧案");
    e.accept_disk_text("新案");
    e.ghosttext_connected = false;
    s.persist(&db)?;

    let mut restored = Session::restore(&db)?;
    let e = restored.active();
    assert!(e.path.as_os_str().is_empty());
    assert_eq!(e.buffer.text(), "新案");
    assert!(Arc::ptr_eq(e.buffer.baseline.as_ref().unwrap(), e.buffer.shared_text()));
    keys(e, "u");
    assert_eq!(e.buffer.text(), "旧案");
    keys(e, "U");
    assert_eq!(e.buffer.text(), "新案");
    Ok(())
}

#[test]
fn closed_ghosttext_replays_the_saved_head_as_a_detached_scratch() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::restore(&db)?;
    s.add(None)?;
    let e = s.active();
    let id = document_id(e).unwrap().to_owned();
    let page_url = "https://browser.example:8443/notes/%E7%8C%AB?draft=1&intent=edit#section";
    let field_id = Uuid::new_v4();
    e.ghosttext_connected = true;
    s.persist(&db)?;
    assert!(
        archive::documents(&db)?
            .iter()
            .any(|e| e.id == id && e.kind == archive::Kind::GhostText)
    );
    let e = s.active();
    e.ghosttext_source = Some(GhostTextSource {
        host: Some("browser.example".into()),
        page_url: Some(page_url.into()),
        field_id: Some(field_id),
    });
    assert_eq!(e.title(), "👻browser.example");
    e.accept_disk_text("ブラウザー👩‍💻");
    keys(e, "i旧案\x1b");
    assert_eq!(e.buffer.text(), "ブラウザー👩‍💻旧案");
    keys(e, "ui新案\x1bu");
    assert!(s.open_archived(&id).is_err());
    close(&mut s, &db)?;
    let entry = archive::documents(&db)?.into_iter().find(|e| e.id == id).unwrap();
    assert_eq!(entry.title, "GhostText");
    assert!(entry.kind == archive::Kind::GhostText && entry.closed);
    assert_eq!(archive::revisions(&db, &id)?.len(), 3);
    assert_eq!(archive::read(&db, &id, 2)?, "ブラウザー👩‍💻旧案");
    let mut found = false;
    archive::visit(&db, &id, |_, text| {
        found |= text == "ブラウザー👩‍💻新案";
        true
    })?;
    assert!(found);
    assert!(s.open_archived(&id).is_err());
    let file = dir.path().join("named.txt");
    fs::write(&file, "on disk")?;
    s.add(Some(file.clone()))?;
    keys(s.active(), "idiscarded \x1b");
    close(&mut s, &db)?;
    drop(s);

    let mut s = Session::restore(&db)?;
    assert!(s.reopen_closed_tab()?);
    assert_eq!(s.active().path, file);
    assert_eq!(s.active().buffer.text(), "on disk");
    assert_eq!(fs::read_to_string(&file)?, "on disk");
    assert!(s.reopen_closed_tab()?);
    assert!(!s.reopen_closed_tab()?);
    let e = s.active();
    assert_eq!(document_id(e), Some(id.as_str()));
    assert_eq!(e.buffer.text(), "ブラウザー👩‍💻");
    assert!(!e.ghosttext_connected);
    assert_eq!(e.title(), "👻browser.example");
    assert_eq!(e.ghosttext_source.as_ref().unwrap().page_url.as_deref(), Some(page_url));
    assert!(e.path.as_os_str().is_empty());
    keys(e, "U");
    assert_eq!(e.buffer.text(), "ブラウザー👩‍💻新案");
    let mut branch = path_to(&store::revisions(&db, &id)?, 2, 0)?;
    let old = Revision::replay(branch.make_contiguous(), String::new(), HistoryDirection::Redo);
    assert_eq!(old.as_deref(), Some("ブラウザー👩‍💻旧案"));
    s.persist(&db)?;
    let mut s = Session::restore(&db)?;
    assert!(!s.reopen_closed_tab()?);
    assert_eq!(s.active().title(), "👻browser.example");
    assert_eq!(s.active().ghosttext_source.as_ref().unwrap().page_url.as_deref(), Some(page_url));
    assert_eq!(s.active().ghosttext_source.as_ref().unwrap().field_id, Some(field_id));
    Ok(())
}

#[test]
#[ignore = "release-only measurement"]
fn compare_checkpoint_backends() -> Result<()> {
    fn percentile(values: &mut [f64], p: f64) -> f64 {
        values.sort_by(f64::total_cmp);
        values[((values.len() - 1) as f64 * p).ceil() as usize]
    }
    fn millis(start: Instant) -> f64 {
        start.elapsed().as_secs_f64() * 1_000.
    }

    for (bytes, groups) in [(880, 40), (132_000, 400), (550_000, 1600)] {
        let line = "猫犬鳥星月雲風雨雪花\n";
        let mut initial = line.repeat(bytes / line.len());
        initial.push_str(&"x".repeat(bytes % line.len()));
        let places = (0..groups)
            .map(|i| (i * 137 % (bytes / line.len())) * 11 + i % 10)
            .collect::<Vec<_>>();
        for sqlite in [false, true] {
            let mut edits = Vec::new();
            let mut undo = Vec::new();
            let mut redo = Vec::new();
            let mut save = Vec::new();
            let mut checkpoint = Vec::new();
            let mut reopen = Vec::new();
            let mut capacity = 0;
            for _ in 0..5 {
                let dir = tempdir()?;
                let path = dir.path().join(if sqlite { "bench.sqlite" } else { "bench.json" });
                let mut s = Session::restore(&path)?;
                s.add(None)?;
                s.active().buffer.restore_text(initial.clone().into());
                s.active().buffer.normalize();
                for (i, &at) in places.iter().enumerate() {
                    let start = Instant::now();
                    let b = &mut s.active().buffer;
                    let doc = b.document();
                    let sel = b.selection(&doc);
                    let substitution = if i % 2 == 0 { "青" } else { "赤" };
                    let tx = Transaction::change(
                        &doc,
                        [(at, at + 1, Some(substitution.into()))].into_iter(),
                    );
                    b.apply(
                        doc,
                        sel,
                        &tx,
                        Placement::Transaction,
                        SelectionForm::Ranges,
                        (
                            UndoStep::New(Uuid::now_v7(), None),
                            None,
                            jiff::Timestamp::now().as_millisecond(),
                        ),
                    );
                    edits.push(millis(start));
                }
                for (key, timings) in [("u", &mut undo), ("U", &mut redo)] {
                    for _ in 0..31 {
                        let start = Instant::now();
                        keys(s.active(), key);
                        timings.push(millis(start));
                    }
                }
                let start = Instant::now();
                s.persist(&path)?;
                save.push(millis(start));
                let start = Instant::now();
                s.persist(&path)?;
                checkpoint.push(millis(start));
                capacity = fs::metadata(&path)?.len();
                let expected = s.active().buffer.snapshot();
                drop(s);
                let start = Instant::now();
                let restarted = Session::restore(&path)?;
                reopen.push(millis(start));
                assert_eq!(restarted.tabs[0].buffer.text(), expected.as_str());
                assert_eq!(restarted.tabs[0].buffer.undo.len(), groups);
            }
            println!(
                "{bytes} B/{groups} {} edit {:.4}/{:.4} undo {:.4}/{:.4} redo {:.4}/{:.4} first {:.3} checkpoint {:.3} reopen {:.3} disk {capacity}",
                if sqlite { "SQLite" } else { "JSON" },
                percentile(&mut edits, 0.5),
                percentile(&mut edits, 0.95),
                percentile(&mut undo, 0.5),
                percentile(&mut undo, 0.95),
                percentile(&mut redo, 0.5),
                percentile(&mut redo, 0.95),
                percentile(&mut save, 0.5),
                percentile(&mut checkpoint, 0.5),
                percentile(&mut reopen, 0.5)
            );
        }
    }
    let dir = tempdir()?;
    let path = dir.path().join("closed.sqlite");
    let mut s = Session::restore(&path)?;
    s.add(None)?;
    s.persist(&path)?;
    println!("closed drafts 0: {} B", fs::metadata(&path)?.len());
    let text = "x".repeat(1024);
    for closed in 1..=1000 {
        s.active().replace(0, 0, &text);
        close(&mut s, &path)?;
        if closed == 100 || closed == 1000 {
            println!("closed drafts {closed}: {} B", fs::metadata(&path)?.len());
        }
    }
    assert_eq!(closed_documents(&path)?.len(), 1000);
    Ok(())
}
