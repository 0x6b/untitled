#[cfg(test)]
use std::sync::mpsc::channel;
use std::{
    fs,
    io::{Error, Result},
    path::Path,
};

use tempfile::tempdir;
use toasty::sql::query;

use super::scalar;
#[cfg(test)]
use crate::history_rows;
#[cfg(test)]
use crate::suggestions::record;
use crate::{chat, ime, load, session::open_database, sqlite::run};

fn sql(path: &Path, statements: &[&str]) -> Result<i64> {
    run(path, async |driver| {
        let mut db = open_database(driver).await?;
        let (&last, setup) = statements.split_last().unwrap();
        for &statement in setup {
            query(statement).exec(&mut db).await.unwrap();
        }
        scalar(query(last).exec(&mut db).await.unwrap()).map_err(Error::other)
    })
}

fn session(path: &Path) -> Result<()> {
    load::<(), ()>(path, |()| vec![], |_, _, _| unreachable!()).map(drop)
}

#[test]
fn stores_adopt_unversioned_data_and_refuse_newer_versions() -> Result<()> {
    let dir = tempdir()?;
    let db = dir.path().join("session.sqlite");
    for name in ["session", "chat", "ime", "suggestions"] {
        let path = db.with_file_name(format!("{name}.sqlite"));
        let open = || match name {
            "session" => session(&db),
            "chat" => chat::Store::open(&path).map(drop),
            "ime" => ime::Store::open(&db).map(drop),
            "suggestions" => {
                let (_, events) = channel();
                record(&db, events)
            }
            _ => unreachable!(),
        };
        open()?;
        // For this test there are no other users of the file. Once the last
        // SQLite connection closes, neither WAL sidecar should remain.
        let assert_closed = || {
            for suffix in ["-wal", "-shm"] {
                let sidecar = path.with_file_name(format!("{name}.sqlite{suffix}"));
                assert!(!sidecar.try_exists().unwrap(), "{} is still open", sidecar.display());
            }
        };
        assert_closed();
        let version = match name {
            "session" => 5,
            "chat" => 11,
            _ => 1,
        };
        assert_eq!(sql(&path, &["PRAGMA user_version"])?, version);
        if name == "session" {
            sql(
                &path,
                &["DROP TABLE device_identity", "DROP TABLE saved_blobs", "PRAGMA user_version"],
            )?;
        }
        if name == "chat" {
            sql(
                &path,
                &[
                    "DROP TABLE manuscript_turns",
                    "DROP TABLE research",
                    "ALTER TABLE threads DROP COLUMN parent_research",
                    "ALTER TABLE threads DROP COLUMN btw_snapshot",
                    "ALTER TABLE threads DROP COLUMN btw_parent",
                    "DROP TABLE review_items",
                    "ALTER TABLE threads DROP COLUMN parent_decisions",
                    "DROP TABLE skill_uses",
                    "DROP TABLE message_targets",
                    "ALTER TABLE threads DROP COLUMN parent_message_count",
                    "ALTER TABLE threads DROP COLUMN parent_thread_id",
                    "ALTER TABLE threads DROP COLUMN title_source",
                    "ALTER TABLE threads DROP COLUMN title",
                    "ALTER TABLE threads DROP COLUMN replied",
                    "ALTER TABLE messages DROP COLUMN created_at",
                    "PRAGMA user_version",
                ],
            )?;
        }
        let (insert, check) = match name {
            "session" => (
                "INSERT INTO workspaces VALUES (0, CAST('null' AS BLOB), 1, 1)",
                "SELECT count(*) FROM workspaces WHERE id=0",
            ),
            "chat" => (
                "INSERT INTO threads VALUES (1, NULL, 'draft', 1)",
                "SELECT count(*) FROM threads WHERE draft='draft'",
            ),
            "ime" => (
                "INSERT INTO candidates VALUES (1, 'よみ', '読み')",
                "SELECT count(*) FROM candidates WHERE spelling='読み'",
            ),
            _ => (
                "INSERT INTO suggestions(requested_at, request) VALUES ('now', '{}')",
                "SELECT count(*) FROM suggestions WHERE request='{}'",
            ),
        };
        assert_eq!(sql(&path, &[insert, "PRAGMA user_version=0", "PRAGMA user_version"])?, 0);
        if name == "session" {
            fs::rename(&path, db.with_file_name("session-v3.sqlite"))?;
        }
        open()?;
        assert_eq!(sql(&path, &["PRAGMA user_version"])?, version);
        assert_eq!(sql(&path, &[check])?, 1);
        sql(&path, &["PRAGMA journal_mode=WAL", "PRAGMA user_version=99", "PRAGMA user_version"])?;
        assert_closed();
        let before = fs::read(&path)?;
        assert!(open().unwrap_err().to_string().contains("version 99"));
        assert_closed();
        assert_eq!(fs::read(&path)?, before);
    }
    Ok(())
}

#[test]
fn saved_blob_migration_keeps_branches_without_inventing_saves() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("session.sqlite");
    session(&path)?;
    sql(
        &path,
        &[
            "DROP TABLE device_identity",
            "DROP TABLE saved_blobs",
            "ALTER TABLE nodes RENAME TO new_nodes",
            "CREATE TABLE nodes AS SELECT document,id,parent,delta,created_at,updated_at FROM new_nodes",
            "DROP TABLE new_nodes",
            "INSERT INTO nodes VALUES ('doc',1,0,x'01',1,1),
                ('doc',2,1,x'02',2,2), ('doc',3,1,x'03',3,3)",
            "PRAGMA user_version=2",
            "PRAGMA user_version",
        ],
    )?;
    session(&path)?;
    assert_eq!(sql(&path, &["PRAGMA user_version"])?, 5);
    let backup = dir.path().join("session.pre-uuid.sqlite");
    assert_eq!(sql(&backup, &["PRAGMA user_version"])?, 2);
    assert_eq!(sql(&backup, &["SELECT count(*) FROM nodes"])?, 3);
    let valid = "SELECT count(DISTINCT uuid) FROM nodes WHERE length(uuid)=16
                 AND substr(hex(uuid),13,1)='7' AND substr(hex(uuid),17,1) IN ('8','9','A','B')";
    assert_eq!(sql(&path, &[valid])?, 3);
    assert_eq!(sql(&path, &["SELECT count(*) FROM saved_blobs"])?, 0);
    let branches = "SELECT count(*) FROM nodes WHERE document='doc' AND parent=1
                    AND delta IN (x'02',x'03')";
    assert_eq!(sql(&path, &[branches])?, 2);
    sql(
        &path,
        &[
            "INSERT INTO saved_blobs VALUES ('doc',2,'a.md',4,'sha1',zeroblob(20)),
                ('doc',3,'a.md',5,'sha1',zeroblob(20))",
            "PRAGMA user_version",
        ],
    )?;
    session(&path)?;
    assert_eq!(sql(&path, &["SELECT count(*) FROM saved_blobs"])?, 2);
    // The deliberately invalid deltas above must not be decoded for listing.
    let rows = history_rows(&path, "doc", Path::new("a.md"))?;
    assert_eq!(rows.len(), 3);
    assert_eq!((rows[0].revision, rows[0].parent, rows[0].time), (3, 1, 3));
    assert_eq!(rows[0].blob, Some(vec![0; 20]));
    assert_eq!(rows[1].time, 2);
    assert_eq!(rows[2].time, 1);
    assert_eq!(rows[2].blob, None);
    let other = history_rows(&path, "doc", Path::new("b.md"))?;
    assert_eq!(other[0].time, 3);
    assert!(other.iter().all(|row| row.blob.is_none()));
    Ok(())
}

#[test]
fn workspace_backups_are_required_once_before_upgrading() -> Result<()> {
    let dir = tempdir()?;
    let parent = dir.path().join("user's data");
    fs::create_dir(&parent)?;
    for (name, version, current) in [("session", 1, 5), ("chat", 6, 11)] {
        let path = parent.join(format!("{name}.sqlite"));
        let backup = parent.join(format!("{name}.pre-workspace.sqlite"));
        let open = || match name {
            "session" => session(&path),
            _ => chat::Store::open(&path).map(drop),
        };
        open()?;
        open()?;
        assert!(!backup.exists());
        sql(&path, &["PRAGMA user_version=99", "PRAGMA user_version"])?;
        assert!(open().is_err());
        assert!(!backup.exists());

        let downgrade = |change: &str| {
            let stamp = format!("PRAGMA user_version={version}");
            let mut setup = vec![change];
            if name == "session" {
                setup.push("DROP TABLE device_identity");
                setup.push("DROP TABLE saved_blobs");
            }
            if name == "chat" {
                setup.push("DROP TABLE manuscript_turns");
                setup.push("ALTER TABLE review_items DROP COLUMN path");
                setup.push("DROP TABLE research");
                setup.push("ALTER TABLE threads DROP COLUMN parent_research");
                setup.push("DROP TABLE message_targets");
                setup.push("ALTER TABLE threads DROP COLUMN btw_parent");
                setup.push("ALTER TABLE threads DROP COLUMN btw_snapshot");
            }
            setup.extend([stamp.as_str(), "PRAGMA user_version"]);
            sql(&path, &setup)
        };
        downgrade("CREATE TABLE marker AS SELECT 42 AS value")?;
        fs::create_dir(&backup)?;
        assert!(open().is_err());
        assert_eq!(sql(&path, &["PRAGMA user_version"])?, version);
        fs::remove_dir(&backup)?;
        open()?;
        assert_eq!(sql(&path, &["PRAGMA user_version"])?, current);
        assert_eq!(sql(&backup, &["PRAGMA user_version"])?, version);
        assert_eq!(sql(&backup, &["SELECT value FROM marker"])?, 42);

        // A retry after publication must keep the original snapshot.
        let before = fs::read(&backup)?;
        downgrade("UPDATE marker SET value=43")?;
        open()?;
        assert_eq!(fs::read(&backup)?, before);
    }
    Ok(())
}

#[test]
fn title_migration_preserves_conversations_and_restore_order() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("chat.sqlite");
    sql(
        &path,
        &[
            "CREATE TABLE threads (id INTEGER PRIMARY KEY, document TEXT, draft TEXT NOT NULL, updated INTEGER NOT NULL UNIQUE)",
            "CREATE TABLE messages (thread_id INTEGER REFERENCES threads(id), position INTEGER, role TEXT, body TEXT, created_at INTEGER, PRIMARY KEY(thread_id, position))",
            "INSERT INTO threads VALUES (9, 'doc', '未送信', 1), (3, 'doc', '次', 2)",
            "INSERT INTO messages VALUES (9, 0, 'user', '> 雨\n\n推敲して', 17), (9, 1, 'assistant', '結び', 18)",
            "PRAGMA user_version=2",
            "PRAGMA user_version",
        ],
    )?;
    let mut store = chat::Store::open(&path)?;
    let rows = store.summaries()?;
    assert_eq!(rows[1].title, "推敲して");
    assert!(rows.iter().all(|r| r.title_source.is_none()));
    assert!(!store.claim_initial_title(9)?);
    assert!(store.claim_initial_title(3)?);
    assert!(store.set_title(9, "雨の日", false)?);
    assert_eq!(store.summaries()?[1].title_source.as_deref(), Some("auto"));
    assert!(store.set_title(9, " 結びを直す ", true)?);
    drop(store);
    let mut store = chat::Store::open(&path)?;
    assert!(!store.claim_initial_title(3)?);
    assert!(!store.set_title(9, "遅れた候補", false)?);
    let rows = store.summaries()?;
    assert_eq!((rows[0].id, rows[1].id), (3, 9));
    assert_eq!(rows[1].title, "結びを直す");
    assert_eq!(rows[1].title_source.as_deref(), Some("manual"));
    assert_eq!(store.latest(Some("doc"))?.unwrap().id, 3);
    let old = store.load(9)?;
    assert_eq!(old.draft, "未送信");
    assert_eq!(old.messages[0].content, "> 雨\n\n推敲して");
    assert_eq!(old.messages[1].content, "結び");
    assert_eq!(old.messages[1].created_at, Some(18));
    Ok(())
}

#[test]
fn legacy_move_recovers_committed_rows_from_wal() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("source.sqlite");
    let db = dir.path().join("session.sqlite");
    session(&source)?;
    run(&source, async |driver| {
        let mut conn = open_database(driver).await?;
        for sql in [
            "DROP TABLE device_identity",
            "DROP TABLE saved_blobs",
            "PRAGMA user_version=0",
            "PRAGMA journal_mode=WAL",
            "INSERT INTO workspaces VALUES (0, CAST('null' AS BLOB), 17, 18)",
        ] {
            query(sql).exec(&mut conn).await.unwrap();
        }
        // Capture a crash before the last connection closes and checkpoints the WAL.
        for suffix in ["", "-wal"] {
            fs::copy(
                dir.path().join(format!("source.sqlite{suffix}")),
                dir.path().join(format!("session-v3.sqlite{suffix}")),
            )?;
        }
        Ok(())
    })?;
    session(&db)?;
    assert_eq!(sql(&db, &["SELECT updated_at FROM workspaces WHERE id=0"])?, 18);
    let backup = dir.path().join("session.pre-workspace.sqlite");
    assert_eq!(sql(&backup, &["PRAGMA user_version"])?, 0);
    assert_eq!(sql(&backup, &["SELECT updated_at FROM workspaces WHERE id=0"])?, 18);
    Ok(())
}

#[test]
fn unknown_legacy_schema_is_not_moved_or_stamped() -> Result<()> {
    let dir = tempdir()?;
    let old = dir.path().join("session-v3.sqlite");
    let db = dir.path().join("session.sqlite");
    sql(&old, &["CREATE TABLE unrelated(id INTEGER)", "PRAGMA user_version"])?;
    let before = fs::read(&old)?;
    assert!(session(&db).is_err());
    assert!(!db.exists());
    assert_eq!(fs::read(&old)?, before);
    Ok(())
}
