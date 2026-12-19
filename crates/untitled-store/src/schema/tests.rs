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
use crate::suggestions::record;
use crate::{
    chat, ime, load,
    session::{open_database, run},
};

fn sql(path: &Path, statements: &[&str]) -> Result<i64> {
    run(async {
        let mut db = open_database(path).await?;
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
        let version = if name == "chat" { 2 } else { 1 };
        assert_eq!(sql(&path, &["PRAGMA user_version"])?, version);
        if name == "chat" {
            sql(&path, &["ALTER TABLE messages DROP COLUMN created_at", "PRAGMA user_version"])?;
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
        sql(&path, &["PRAGMA user_version=99", "PRAGMA user_version"])?;
        let before = fs::read(&path)?;
        assert!(open().unwrap_err().to_string().contains("version 99"));
        assert_eq!(fs::read(&path)?, before);
    }
    Ok(())
}

#[test]
fn legacy_move_recovers_committed_rows_from_wal() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("source.sqlite");
    let db = dir.path().join("session.sqlite");
    session(&source)?;
    run(async {
        let mut conn = open_database(&source).await?;
        for sql in [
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
