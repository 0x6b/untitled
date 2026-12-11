use std::{fs, path::PathBuf, process::Command, time::Instant};

use helix_core::{Range, Selection, Transaction};

use super::*;
use crate::editor::{
    K,
    buffer::{Placement, SelectionForm, UndoStep},
    named::Outcome,
};

fn keys(e: &mut Editor, keys: &str) {
    for c in keys.chars() {
        e.key(if c == '\u{1b}' { K::Esc } else { K::Char(c) });
    }
}

fn close(session: &mut Session, db: &Path) -> Result<()> {
    keys(session.active(), ":q!");
    let Outcome::Close { keep_open } = session.submit_command(&mut Vec::new(), |_| unreachable!())
    else {
        panic!("force quit must close the tab");
    };
    session.close_tab(db, keep_open)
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
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("session.sqlite");
    let session = Session::restore(&db)?;
    assert!(session.tabs.is_empty());
    let schema = fs::read(&db)?;
    assert!(schema.starts_with(b"SQLite format 3\0"));
    assert!(Session::restore(&db)?.tabs.is_empty());

    fs::write(&db, b"interrupted or corrupt session")?;
    let err = Session::open_locked(&db, Vec::new()).err().expect("invalid database opened");
    assert!(err.to_string().contains(&db.display().to_string()));
    assert_eq!(fs::read(&db)?, b"interrupted or corrupt session");
    Ok(())
}

#[test]
fn failed_close_keeps_the_tab_and_preserves_the_last_checkpoint() -> Result<()> {
    let dir = tempfile::tempdir()?;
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
    assert_eq!(session.active().buffer.text.as_str(), "Before and after");
    assert_eq!(Session::restore(&backup)?.active().buffer.text.as_str(), "Before");
    fs::rename(&backup, &db)?;
    close(&mut session, &db)?;
    let mut session = Session::restore(&db)?;
    assert!(session.reopen_closed_tab()?);
    assert_eq!(session.active().buffer.text.as_str(), "Before and after");
    Ok(())
}

#[test]
fn timestamps_distinguish_group_edits_from_checkpoints() -> Result<()> {
    use std::{thread::sleep, time::Duration};

    let dir = tempfile::tempdir()?;
    let db = dir.path().join("timestamps.sqlite");
    let file = dir.path().join("note.txt");
    fs::write(&file, "before")?;
    let canonical_file = file.canonicalize()?;
    let mut session = Session::restore(&db)?;
    session.add(Some(file.clone()))?;
    let id = document_id(session.active()).unwrap().to_owned();
    let clock = || jiff::Timestamp::now().as_millisecond();
    let first_edit = clock();
    keys(session.active(), "iA");
    let end_first_edit = clock();
    sleep(Duration::from_millis(10));
    session.persist(&db)?;

    let read = || {
        run(async {
            let mut connection = connect(&db).await?;
            let ws = Workspace::get_by_id(&mut connection, 0).await.map_err(Error::other)?;
            let doc = Document::get_by_id(&mut connection, &id).await.map_err(Error::other)?;
            let binding = file_binding(&mut connection, &canonical_file).await?.unwrap();
            let revisions = graph(&mut connection, &id).await?;
            Ok([
                revisions[&2].timestamps,
                (ws.created_at, ws.updated_at),
                (doc.created_at, doc.updated_at),
                (binding.created_at, binding.updated_at),
            ])
        })
    };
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
    sleep(Duration::from_millis(10));
    session.persist(&db)?;
    let second = read()?;
    assert_eq!(first.map(|t| t.0), second.map(|t| t.0));
    assert!((last_edit..=end_last_edit).contains(&second[0].1));
    assert!(second[0].1 > first[0].1);
    assert!(second[1].1 > end_last_edit);
    assert_eq!(second[1].1, second[2].1);
    assert_eq!(second[3], first[3]);

    drop(session);
    let mut session = Session::restore(&db)?;
    keys(session.active(), "uU");
    assert_eq!(session.active().buffer.text.as_str(), "ABbefore");
    session.persist(&db)?;
    assert_eq!(read()?[0], second[0]);
    Ok(())
}

#[test]
fn keys_and_recovery_across_processes() -> Result<()> {
    const CHILD: &str = "UNTITLED_REVISION_SQLITE_CHILD";
    if let Some(folder) = std::env::var_os(CHILD) {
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
            assert_eq!(actual.text.as_str(), text, "key {key}");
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
        assert_eq!(archived[0].buffer.text.as_str(), "閉じた下書き");
        let scratch = document_id(&archived[0]).unwrap();
        assert_eq!(revision_parents(&db, scratch)?, [(1, 0), (2, 0)]);
        assert_eq!(recover_revision(&db, scratch, 1)?, "未保存の旧案");
        assert_eq!(archived[1].path, source.canonicalize()?);
        assert_eq!(archived[1].buffer.text.as_str(), "公開前原本👩‍💻\n");
        keys(&mut archived[1], "u");
        assert_eq!(archived[1].buffer.text.as_str(), "原本👩‍💻\n");
        keys(&mut archived[1], "U");
        assert_eq!(archived[1].buffer.text.as_str(), "公開前原本👩‍💻\n");
        assert_eq!(fs::read_to_string(source)?, "原本👩‍💻\n");
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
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
fn recovery_keeps_revisions_evicted_from_live_undo() -> Result<()> {
    let dir = tempfile::tempdir()?;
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
    assert_eq!(e.buffer.text.len(), half.len());
    keys(e, "U");
    assert_eq!(e.buffer.text.len(), half.len() * 2);
    Ok(())
}

#[test]
fn file_reopen_keeps_identity_but_starts_at_disk_revision() -> Result<()> {
    let dir = tempfile::tempdir()?;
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
    assert_eq!(s.active().buffer.text.as_str(), "保旧案存原本\n");
    let archived = s.active().buffer.journal.as_ref().unwrap().current;
    close(&mut s, &db)?;
    drop(s);

    let mut s = Session::restore(&db)?;
    s.add(Some(dir.path().join("./note.txt")))?;
    let e = s.active();
    assert_eq!(document_id(e), Some(id.as_str()));
    keys(e, "U");
    assert_eq!(e.buffer.text.as_str(), "保存原本\n");
    keys(e, "u");
    assert_eq!(e.buffer.text.as_str(), "原本\n");
    keys(e, "Uhi新案\x1b");
    assert_eq!(e.buffer.journal.as_ref().unwrap().current, archived + 1);
    close(&mut s, &db)?;
    assert_eq!(revision_parents(&db, &id)?, [(1, 0), (2, 1), (3, 2), (4, 2)]);
    assert_eq!(recover_revision(&db, &id, archived)?, "保旧案存原本\n");
    assert_eq!(fs::read_to_string(&file)?, "保存原本\n");

    fs::write(&file, "外部更新\n")?;
    s.add(Some(file.clone()))?;
    let e = s.active();
    assert_eq!(document_id(e), Some(id.as_str()));
    keys(e, "uU");
    assert_eq!(e.buffer.text.as_str(), "外部更新\n");
    s.persist(&db)?;
    assert_eq!(revision_parents(&db, &id)?.last(), Some(&(5, 0)));
    assert_eq!(recover_revision(&db, &id, archived)?, "保旧案存原本\n");

    // A clean tab also keeps its UUID if the file changes while the editor is off.
    drop(s);
    fs::write(&file, "再起動前の更新\n")?;
    let mut s = Session::restore(&db)?;
    assert_eq!(document_id(s.active()), Some(id.as_str()));
    assert_eq!(s.active().buffer.text.as_str(), "再起動前の更新\n");
    s.persist(&db)?;
    assert_eq!(revision_parents(&db, &id)?.last(), Some(&(6, 0)));
    assert_eq!(recover_revision(&db, &id, 5)?, "外部更新\n");
    Ok(())
}

#[test]
fn late_autosave_cannot_replace_a_completed_close() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::restore(&db)?;
    s.add(None)?;
    let id = document_id(s.active()).unwrap().to_owned();
    keys(s.active(), "iBefore");
    let stale = s.prepare_sqlite_checkpoint(&db)?;
    keys(s.active(), " and after\x1b");
    close(&mut s, &db)?;
    std::thread::spawn(stale).join().unwrap()?;
    let mut restored = Session::restore(&db)?;
    assert_ne!(document_id(restored.active()), Some(id.as_str()));
    assert!(restored.reopen_closed_tab()?);
    assert_eq!(document_id(restored.active()), Some(id.as_str()));
    assert_eq!(restored.active().buffer.text.as_str(), "Before and after");
    keys(restored.active(), "u");
    assert!(restored.active().buffer.text.is_empty());
    Ok(())
}

#[test]
fn save_as_keeps_both_path_identities_and_copies_branch_history() -> Result<()> {
    use crate::editor::named::Builtin;

    let dir = tempfile::tempdir()?;
    let db = dir.path().join("session.sqlite");
    let source = dir.path().join("source.txt");
    let target = dir.path().join("target.txt");
    fs::write(&source, "original\n")?;
    #[cfg(unix)]
    let target = {
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(dir.path(), &alias)?;
        alias.join(target.file_name().unwrap())
    };
    let mut s = Session::restore(&db)?;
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
    assert_eq!(s.active().buffer.text.as_str(), "Copy of original\n");
    s.add(Some(source.clone()))?;
    assert_eq!(document_id(s.active()), Some(original.as_str()));
    assert_eq!(s.active().buffer.text.as_str(), "original\n");
    assert_eq!(s.builtin(Builtin::WriteQuit, target.to_str().unwrap()), Outcome::Done);
    assert_eq!(s.active().path, source.canonicalize()?);
    assert_eq!(fs::read_to_string(&target)?, "Copy of original\n");
    s.persist(&db)?;
    drop(s);

    let mut s = Session::restore(&db)?;
    s.add(Some(target))?;
    assert_eq!(document_id(s.active()), Some(copy.as_str()));
    keys(s.active(), "u");
    assert_eq!(s.active().buffer.text.as_str(), "original\n");
    keys(s.active(), "U");
    assert_eq!(s.active().buffer.text.as_str(), "Copy of original\n");
    for id in [original, copy] {
        assert_eq!(revision_parents(&db, &id)?, [(1, 0), (2, 1), (3, 1)]);
        assert_eq!(recover_revision(&db, &id, 2)?, "old original\n");
    }
    Ok(())
}

#[test]
fn scratch_reopen_keeps_uuid_and_continues_revision_numbers() -> Result<()> {
    let dir = tempfile::tempdir()?;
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
    assert!(s.active().buffer.text.is_empty());
    keys(s.active(), "U");
    assert_eq!(s.active().buffer.text.as_str(), "下書き");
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
fn closing_scratch_discards_only_unedited_empty_tabs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::restore(&db)?;
    for edit in ["iDeleted\x1b%d", "iUndone\x1bu"] {
        s.add(None)?;
        keys(s.active(), edit);
        assert!(s.active().buffer.text.is_empty());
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
        run(async {
            let mut connection = connect(&db).await?;
            let doc = Document::filter_by_id(&id)
                .first()
                .exec(&mut connection)
                .await
                .map_err(Error::other)?;
            assert!(doc.is_none());
            Ok(())
        })?;
    }

    let mut s = Session::restore(&db)?;
    for (key, text) in [("U", "Undone"), ("u", "Deleted")] {
        assert!(s.reopen_closed_tab()?);
        assert!(s.active().buffer.text.is_empty());
        keys(s.active(), key);
        assert_eq!(s.active().buffer.text.as_str(), text);
    }
    assert!(!s.reopen_closed_tab()?);
    Ok(())
}

#[test]
fn closed_ghosttext_replays_the_saved_head_as_a_detached_scratch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("session.sqlite");
    let mut s = Session::restore(&db)?;
    s.add(None)?;
    let e = s.active();
    let id = document_id(e).unwrap().to_owned();
    let page_url = "https://browser.example:8443/notes/%E7%8C%AB?draft=1&intent=edit#section";
    let field_id = uuid::Uuid::new_v4();
    e.ghosttext_connected = true;
    e.ghosttext_source = Some(super::super::GhostTextSource {
        host: Some("browser.example".into()),
        page_url: Some(page_url.into()),
        field_id: Some(field_id),
    });
    assert_eq!(e.title(), "👻browser.example");
    e.accept_disk_text("ブラウザー👩‍💻".into());
    keys(e, "i旧案\x1b");
    assert_eq!(e.buffer.text.as_str(), "ブラウザー👩‍💻旧案");
    keys(e, "ui新案\x1bu");
    close(&mut s, &db)?;
    let file = dir.path().join("named.txt");
    fs::write(&file, "on disk")?;
    s.add(Some(file.clone()))?;
    keys(s.active(), "idiscarded \x1b");
    close(&mut s, &db)?;
    drop(s);

    let mut s = Session::restore(&db)?;
    assert!(s.reopen_closed_tab()?);
    assert_eq!(s.active().path, file.canonicalize()?);
    assert_eq!(s.active().buffer.text.as_str(), "on disk");
    assert_eq!(fs::read_to_string(&file)?, "on disk");
    assert!(s.reopen_closed_tab()?);
    assert!(!s.reopen_closed_tab()?);
    let e = s.active();
    assert_eq!(document_id(e), Some(id.as_str()));
    assert_eq!(e.buffer.text.as_str(), "ブラウザー👩‍💻");
    assert!(!e.ghosttext_connected);
    assert_eq!(e.title(), "👻browser.example");
    assert_eq!(e.ghosttext_source.as_ref().unwrap().page_url.as_deref(), Some(page_url));
    assert!(e.path.as_os_str().is_empty());
    keys(e, "U");
    assert_eq!(e.buffer.text.as_str(), "ブラウザー👩‍💻新案");
    assert_eq!(recover_revision(&db, &id, 2)?, "ブラウザー👩‍💻旧案");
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
        let places =
            (0..groups).map(|i| (i * 137 % (bytes / line.len())) * 11 + i % 10).collect::<Vec<_>>();
        for sqlite in [false, true] {
            let mut edits = Vec::new();
            let mut undo = Vec::new();
            let mut redo = Vec::new();
            let mut save = Vec::new();
            let mut checkpoint = Vec::new();
            let mut reopen = Vec::new();
            let mut capacity = 0;
            for _ in 0..5 {
                let dir = tempfile::tempdir()?;
                let path = dir.path().join(if sqlite { "bench.sqlite" } else { "bench.json" });
                let mut s = Session::restore(&path)?;
                s.add(None)?;
                s.active().buffer.text = initial.clone().into();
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
                        (UndoStep::New(None), None),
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
                let expected = s.active().buffer.text.clone();
                drop(s);
                let start = Instant::now();
                let restarted = Session::restore(&path)?;
                reopen.push(millis(start));
                assert_eq!(restarted.tabs[0].buffer.text, expected);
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
    let dir = tempfile::tempdir()?;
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
