use std::{fs, io::Result, path::Path, sync::mpsc};

use tempfile::tempdir;
use toasty::sql::query;

use super::scalar;
use crate::{chat, ime, load, open_database, run, suggestions};

fn sql(path: &Path, statements: &[&str]) -> Result<i64> {
    run(async {
        let mut db = open_database(path).await?;
        let (&last, setup) = statements.split_last().unwrap();
        for &statement in setup {
            query(statement).exec(&mut db).await.unwrap();
        }
        scalar(query(last).exec(&mut db).await.unwrap()).map_err(std::io::Error::other)
    })
}

fn session(path: &Path) -> Result<()> {
    load::<(), ()>(path, |_| vec![], |_, _, _| unreachable!()).map(drop)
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
                let (_, events) = mpsc::channel();
                suggestions::record(&db, events)
            }
            _ => unreachable!(),
        };
        open()?;
        assert_eq!(sql(&path, &["PRAGMA user_version"])?, 1);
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
        open()?;
        assert_eq!(sql(&path, &["PRAGMA user_version"])?, 1);
        assert_eq!(sql(&path, &[check])?, 1);
        sql(&path, &["PRAGMA user_version=99", "PRAGMA user_version"])?;
        let before = fs::read(&path)?;
        assert!(open().unwrap_err().to_string().contains("version 99"));
        assert_eq!(fs::read(&path)?, before);
    }
    Ok(())
}
