#[cfg(test)]
use std::error::Error;
#[cfg(all(test, unix))]
use std::os::unix::fs::symlink;
use std::{fs, io, result::Result};

#[cfg(test)]
use serde_json::to_vec;
use tempfile::tempdir;
#[cfg(test)]
use untitled_app::editor;

use super::*;

#[test]
fn restore_keeps_scratch_history_chat_and_ime_but_excludes_device_identity() -> io::Result<()> {
    use untitled_store::{chat, device_identity, ime, save_device_identity};

    use crate::restore::Plan;

    let dir = tempdir()?;
    let roots = roots(&dir.path().canonicalize()?);
    fs::create_dir_all(&roots.state)?;
    let db = roots.state.join("session.sqlite");
    let mut session = editor::session::Session::restore(&db)?;
    session.add(None)?;
    session.active().paste_markdown(Ok("原稿".into()));
    session.persist(&db)?;
    let document = session.active().persistent_document_id().unwrap();
    let uuid = untitled_store::revisions(&db, document)?[&1].uuid;
    let mut thread = chat::Thread {
        document: Some(document.into()),
        draft: "未送信".into(),
        ..Default::default()
    };
    drop(session);
    chat::Store::open(&chat::path(&db))?.save(&mut thread)?;
    let mut learning = ime::Rows::default();
    learning.candidates.push_back(("げんこう".into(), "原稿".into()));
    ime::Store::open(&db)?.0.learn(&learning)?;
    assert_eq!(device_identity(&db)?, None);
    let old = b"fake-previous-node-state";
    let current = b"fake-current-node-state";
    save_device_identity(&db, Some(old.repeat(1024)))?;
    save_device_identity(&db, Some(current.to_vec()))?;
    let error = database("state/session.sqlite", &fs::read(&db)?).unwrap_err();
    assert!(error.to_string().contains("device identity"));
    let bytes = create(&roots)?;
    let archive = inspect(&bytes)?;
    let copy = &archive.files["state/session.sqlite"];
    assert!(!copy.windows(old.len()).any(|w| w == old));
    assert!(!copy.windows(current.len()).any(|w| w == current));
    assert_eq!(device_identity(&db)?, Some(current.to_vec()));
    Plan::new(&roots)?.apply(&archive)?;
    assert_eq!(device_identity(&db)?, None);
    let mut session = editor::session::Session::restore(&db)?;
    assert_eq!(session.active().buffer.text(), "原稿");
    let document = session.active().persistent_document_id().unwrap();
    assert_eq!(untitled_store::revisions(&db, document)?[&1].uuid, uuid);
    assert_eq!(
        chat::Store::open(&chat::path(&db))?
            .latest(Some(document))?
            .unwrap()
            .draft,
        "未送信"
    );
    assert_eq!(ime::Store::open(&db)?.1.candidates, learning.candidates);
    Ok(())
}

fn roots(dir: &Path) -> Roots {
    Roots {
        state: dir.join("state/untitled"),
        data: dir.join("data/untitled"),
        config: dir.join("config/untitled"),
    }
}

#[test]
fn round_trip_only_selected_files() -> io::Result<()> {
    let dir = tempdir()?;
    let roots = roots(dir.path());
    assert!(create(&roots).is_err());
    fs::create_dir_all(&roots.state)?;
    fs::create_dir_all(&roots.data)?;
    let skill = roots.config.join("ed/skills/日本語");
    fs::create_dir_all(skill.join("references/deep"))?;
    fs::create_dir_all(skill.join("assets"))?;
    fs::write(skill.join("SKILL.md"), "skill")?;
    fs::write(skill.join("assets/picture"), [0, 255])?;
    fs::write(skill.join("references/deep/file"), "reference")?;
    fs::write(skill.join("script"), "ignored")?;
    fs::write(roots.config.join("ed/ED.md"), "hello")?;
    fs::write(roots.data.join("ime-dictionary.tsv"), "dictionary")?;
    fs::write(roots.state.join("rune-font.json"), "{}")?;
    fs::write(roots.state.join("suggestions.sqlite"), "ignored")?;
    let contents = inspect(&create(&roots)?)?;
    assert_eq!(contents.files.len(), 7);
    assert!(contents.files["config/ed/"].is_empty());
    assert_eq!(contents.files["config/ed/skills/日本語/assets/picture"], [0, 255]);
    assert_eq!(contents.files["config/ed/skills/日本語/references/deep/file"], b"reference");
    assert_eq!(contents.app, env!("CARGO_PKG_VERSION"));
    assert_eq!(contents.filekey, FILEKEY);
    Ok(())
}

#[test]
fn committed_wal_survives_without_migration_or_sidecars() -> Result<(), Box<dyn Error>> {
    let dir = tempdir()?;
    let roots = roots(dir.path());
    fs::create_dir_all(&roots.state)?;
    let path = roots.state.join("chat.sqlite");
    let db = Connection::open(&path)?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
        CREATE TABLE threads(id, document, draft, updated);
        CREATE TABLE messages(thread_id, position, role, body);
        INSERT INTO threads VALUES(1, NULL, 'draft', 1)",
    )?;
    let before = fs::read(&path)?;
    let wal = fs::read(path.with_extension("sqlite-wal"))?;
    let contents = inspect(&create(&roots)?)?;
    assert_eq!(fs::read(&path)?, before);
    assert_eq!(fs::read(path.with_extension("sqlite-wal"))?, wal);
    assert_eq!(contents.files.len(), 1);
    let restored = dir.path().join("restored.sqlite");
    fs::write(&restored, &contents.files["state/chat.sqlite"])?;
    let restored = Connection::open(restored)?;
    assert_eq!(
        restored.query_row("SELECT draft FROM threads", [], |r| r.get::<_, String>(0))?,
        "draft"
    );
    assert_eq!(restored.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?, 0);
    drop(db);
    create(&roots)?;
    assert!(!path.with_extension("sqlite-wal").exists());
    assert!(!path.with_extension("sqlite-shm").exists());
    Ok(())
}

#[test]
fn version_three_archive_upgrades_after_restore_and_keeps_the_original()
-> Result<(), Box<dyn Error>> {
    use crate::restore::Plan;

    let dir = tempdir()?;
    let roots = roots(&dir.path().canonicalize()?);
    fs::create_dir_all(&roots.state)?;
    let path = roots.state.join("session.sqlite");
    let mut session = editor::session::Session::restore(&path)?;
    session.add(None)?;
    session.active().paste_markdown(Ok("旧稿".into()));
    session.persist(&path)?;
    let id = session.active().persistent_document_id().unwrap().to_owned();
    drop(session);
    Connection::open(&path)?.execute_batch(
        "CREATE TABLE legacy AS SELECT document,id,parent,delta,created_at,updated_at FROM nodes;
         DROP TABLE nodes;
         ALTER TABLE legacy RENAME TO nodes;
         DROP TABLE device_identity;
         PRAGMA user_version=3",
    )?;
    let archive = inspect(&create(&roots)?)?;
    Plan::new(&roots)?.apply(&archive)?;
    let mut session = editor::session::Session::restore(&path)?;
    assert_eq!(session.active().buffer.text(), "旧稿");
    let uuid = untitled_store::revisions(&path, &id)?[&1].uuid;
    assert_eq!(uuid.get_version_num(), 7);
    assert_eq!(editor::archive::read(&path, &id, 1)?, "旧稿");
    let original = Connection::open(roots.state.join("session.pre-uuid.sqlite"))?;
    assert_eq!(original.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?, 3);
    Ok(())
}

#[test]
fn legacy_session_is_only_a_fallback() -> Result<(), Box<dyn Error>> {
    let dir = tempdir()?;
    let roots = roots(dir.path());
    fs::create_dir_all(&roots.state)?;
    let path = roots.state.join("session-v3.sqlite");
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TABLE workspaces(id, state, created_at, updated_at);
        CREATE TABLE documents(id, current, active_tip, undo_len, disk, disk_undo_len, last, closed, state, created_at, updated_at);
        CREATE TABLE nodes(document, id, parent, delta, created_at, updated_at);
        CREATE TABLE file_bindings(path, document, created_at, updated_at)")?;
    assert!(inspect(&create(&roots)?)?.files.contains_key("state/session.sqlite"));
    assert!(path.exists());
    db.execute_batch("PRAGMA user_version=3")?;
    assert!(create(&roots).is_err());
    db.execute_batch(
        "CREATE TABLE saved_blobs(document, revision, path, saved_at, hash_kind, blob_id)",
    )?;
    inspect(&create(&roots)?)?;
    db.execute_batch("PRAGMA user_version=4")?;
    assert!(create(&roots).is_err());
    db.execute_batch("PRAGMA user_version=0")?;
    Connection::open(roots.state.join("session.sqlite"))?
        .execute_batch("CREATE TABLE other(id)")?;
    assert!(create(&roots).is_err());
    Ok(())
}

#[test]
fn rejects_invalid_entries_even_with_valid_checksums() -> io::Result<()> {
    for path in [
        "state/private.json",
        "config/ed/skills/x/assets/../../x",
        "/absolute",
        "config/ed/skills/x/references/a\\b",
        "state/rune-font.json",
    ] {
        let files = vec![Entry::new(path, b"one")?];
        let manifest = Manifest {
            archive_version: 1,
            app: env!("CARGO_PKG_VERSION").into(),
            filekey: FILEKEY.into(),
            created: Timestamp::now().to_string(),
            absent: absent(&files),
            files,
            exclusions: EXCLUSIONS.iter().map(|&s| s.into()).collect(),
        };
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(path, SimpleFileOptions::default())?;
        zip.write_all(if path == "state/rune-font.json" { b"two" } else { b"one" })?;
        zip.start_file("manifest.json", SimpleFileOptions::default())?;
        zip.write_all(&to_vec(&manifest)?)?;
        assert!(inspect(&zip.finish()?.into_inner()).is_err(), "{path}");
    }
    assert!(inspect(b"invalid").is_err());
    Ok(())
}

#[test]
fn rejects_duplicate_zip_names_and_forged_sizes() -> io::Result<()> {
    let dir = tempdir()?;
    let roots = roots(dir.path());
    let assets = roots.config.join("ed/skills/x/assets");
    fs::create_dir_all(&assets)?;
    fs::write(assets.join("first"), b"value")?;
    fs::write(assets.join("other"), b"value")?;
    let mut bytes = create(&roots)?;
    let mut zip = ZipArchive::new(Cursor::new(&bytes))?;
    let entry = zip.by_name("config/ed/skills/x/assets/other")?;
    let offset = entry.central_header_start() as usize;
    drop(entry);
    drop(zip);
    let mut forged = bytes.clone();
    forged[offset + 24..offset + 28].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(inspect(&forged).is_err());
    let start = offset + 46 + "config/ed/skills/x/assets/".len();
    bytes[start..start + 5].copy_from_slice(b"first");
    assert!(inspect(&bytes).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn refuses_linked_skills() -> io::Result<()> {
    let dir = tempdir()?;
    let roots = roots(dir.path());
    let skills = roots.config.join("ed/skills");
    fs::create_dir_all(&skills)?;
    symlink(dir.path(), skills.join("link"))?;
    assert!(create(&roots).is_err());
    Ok(())
}
