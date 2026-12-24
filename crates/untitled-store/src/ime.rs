//! Bounded IME learning, independent of document checkpoints.
#[cfg(test)]
use std::fs::write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs::OpenOptions,
    io::{Error, Result},
    path::Path,
};

#[cfg(test)]
use tempfile::tempdir;
use toasty::{
    Db, Executor,
    schema::Load,
    sql::{query, statement},
};
use toasty_driver_sqlite::Sqlite;
use tokio::runtime::{Builder, Runtime};
pub use untitled_ime_history::{LIMIT, PHRASE_LIMIT, Phrase, Rows};

use super::schema::migrate_wal;

pub struct Store {
    db: Db,
    runtime: Runtime,
}

const CREATE: &[&str] = &[
    "CREATE TABLE candidates (
        id INTEGER PRIMARY KEY, reading TEXT NOT NULL UNIQUE, spelling TEXT NOT NULL)",
    "CREATE TABLE boundaries (
        id INTEGER PRIMARY KEY, prefix TEXT NOT NULL, suffix TEXT NOT NULL,
        split INTEGER NOT NULL, UNIQUE(prefix, suffix))",
    "CREATE TABLE phrases (
        id INTEGER PRIMARY KEY, reading TEXT NOT NULL, spelling TEXT NOT NULL UNIQUE,
        confirmations INTEGER NOT NULL, last_confirmed INTEGER NOT NULL)",
];
const MIGRATIONS: &[&[&str]] = &[&[
    "SELECT id, reading, spelling FROM candidates LIMIT 0",
    "SELECT id, prefix, suffix, split FROM boundaries LIMIT 0",
    "SELECT id, reading, spelling, confirmations, last_confirmed FROM phrases LIMIT 0",
]];

impl Store {
    pub fn open(session: &Path) -> Result<(Self, Rows)> {
        let mut store = Self::connect(session)?;
        let rows = store
            .runtime
            .block_on(async {
                let mut tx = store.db.transaction().await?;
                let rows = read_rows(&mut tx, [0; 3]).await?;
                tx.commit().await?;
                Ok::<_, toasty::Error>(rows)
            })
            .map_err(Error::other)?;
        Ok((store, rows))
    }

    fn connect(session: &Path) -> Result<Self> {
        let path = session.with_file_name("ime.sqlite");
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        OpenOptionsExt::mode(&mut options, 0o600);
        options.create(true).append(true).open(&path)?;
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let db = runtime
            .block_on(async {
                let mut db = Db::builder().max_pool_size(1).build(Sqlite::open(&path)).await?;
                migrate_wal(&mut db, "ime", CREATE, MIGRATIONS).await?;
                Ok::<_, toasty::Error>(db)
            })
            .map_err(Error::other)?;
        Ok(Self { db, runtime })
    }

    /// Each phrase in a local batch represents one confirmation. A merge may
    /// have changed the stored total since the composing editor saw it.
    pub fn learn(&mut self, changes: &Rows) -> Result<()> {
        self.runtime
            .block_on(async {
                let mut tx = self.db.transaction().await?;
                save_rows(&mut tx, changes, true).await?;
                tx.commit().await
            })
            .map_err(Error::other)
    }

    /// Reconcile local writes since the last exchange and checkpoint the resulting
    /// replica together. REPLACE always allocates an increasing id, even on trim.
    /// These cursors are local only; never replay imported rows as fresh learning.
    pub fn replicate<T>(
        session: &Path,
        reconcile: impl FnOnce(Option<&str>, Rows) -> Result<(String, Option<Rows>, T)>,
    ) -> Result<T> {
        let mut store = Self::connect(session)?;
        store.runtime.block_on(async {
            let mut tx = store.db.transaction().await.map_err(Error::other)?;
            // Optional checkpoint, independent of the versioned learning tables.
            statement(
                "CREATE TABLE IF NOT EXISTS ime_replica (
                id INTEGER PRIMARY KEY, state TEXT NOT NULL, candidate INTEGER NOT NULL,
                boundary INTEGER NOT NULL, phrase INTEGER NOT NULL)",
            )
            .exec(&mut tx)
            .await
            .map_err(Error::other)?;
            let previous =
                query("SELECT state, candidate, boundary, phrase FROM ime_replica WHERE id=1")
                    .exec(&mut tx)
                    .await
                    .map_err(Error::other)?
                    .pop();
            let mut cursors = [0; 3];
            let state = if let Some(row) = previous {
                let mut r = row.into_record();
                for (i, cursor) in cursors.iter_mut().enumerate() {
                    *cursor = i64::load(r[i + 1].take()).map_err(Error::other)?;
                }
                Some(String::load(r[0].take()).map_err(Error::other)?)
            } else {
                None
            };
            let pending = read_rows(&mut tx, cursors).await.map_err(Error::other)?;
            let (next, changes, result) = reconcile(state.as_deref(), pending)?;
            if let Some(rows) = changes {
                save_rows(&mut tx, &rows, false).await.map_err(Error::other)?;
            }
            if state.as_ref() != Some(&next) {
                statement(
                    "REPLACE INTO ime_replica SELECT 1, ?1,
                    coalesce((SELECT max(id) FROM candidates),0),
                    coalesce((SELECT max(id) FROM boundaries),0),
                    coalesce((SELECT max(id) FROM phrases),0)",
                )
                .bind(next)
                .exec(&mut tx)
                .await
                .map_err(Error::other)?;
            }
            tx.commit().await.map_err(Error::other)?;
            Ok(result)
        })
    }
}

async fn read_rows(tx: &mut dyn Executor, cursors: [i64; 3]) -> toasty::Result<Rows> {
    let mut rows = Rows::default();
    for row in
        query("SELECT reading, spelling FROM candidates WHERE id > ?2 ORDER BY id DESC LIMIT ?1")
            .bind(LIMIT as i64)
            .bind(cursors[0])
            .exec(tx)
            .await?
    {
        let mut r = row.into_record();
        rows.candidates
            .push_front((String::load(r[0].take())?, String::load(r[1].take())?));
    }
    for row in query(
        "SELECT prefix, suffix, split FROM boundaries WHERE id > ?2 ORDER BY id DESC LIMIT ?1",
    )
    .bind(LIMIT as i64)
    .bind(cursors[1])
    .exec(tx)
    .await?
    {
        let mut r = row.into_record();
        rows.boundaries.push_front((
            String::load(r[0].take())?,
            String::load(r[1].take())?,
            i64::load(r[2].take())? != 0,
        ));
    }
    for row in query(
        "SELECT reading, spelling, confirmations, last_confirmed
                              FROM phrases WHERE id > ?2 ORDER BY id DESC LIMIT ?1",
    )
    .bind(PHRASE_LIMIT as i64)
    .bind(cursors[2])
    .exec(tx)
    .await?
    {
        let mut r = row.into_record();
        rows.phrases.push_front(Phrase {
            reading: String::load(r[0].take())?,
            text: String::load(r[1].take())?,
            confirmations: i64::load(r[2].take())?,
            last_confirmed: i64::load(r[3].take())?,
        });
    }
    Ok(rows)
}

async fn save_rows(tx: &mut dyn Executor, changes: &Rows, local: bool) -> toasty::Result<()> {
    // REPLACE assigns a fresh id, preserving order even within one commit.
    for (reading, spelling) in &changes.candidates {
        statement("REPLACE INTO candidates(reading, spelling) VALUES (?1, ?2)")
            .bind(reading)
            .bind(spelling)
            .exec(tx)
            .await?;
    }
    for (prefix, suffix, split) in &changes.boundaries {
        statement("REPLACE INTO boundaries(prefix, suffix, split) VALUES (?1, ?2, ?3)")
            .bind(prefix)
            .bind(suffix)
            .bind(i64::from(*split))
            .exec(tx)
            .await?;
    }
    for p in &changes.phrases {
        let sql = if local {
            "REPLACE INTO phrases(reading, spelling, confirmations, last_confirmed)
             VALUES (?1, ?2, min(9223372036854775807, 1 + coalesce(
                (SELECT confirmations FROM phrases WHERE reading = ?1 AND spelling = ?2), 0)), ?3)"
        } else {
            "REPLACE INTO phrases(reading, spelling, confirmations, last_confirmed)
             VALUES (?1, ?2, ?4, ?3)"
        };
        let stmt = statement(sql).bind(&p.reading).bind(&p.text).bind(p.last_confirmed);
        let stmt = if local { stmt } else { stmt.bind(p.confirmations) };
        stmt.exec(tx).await?;
    }
    if !changes.candidates.is_empty() {
        trim(tx, "candidates", LIMIT).await?;
    }
    if !changes.boundaries.is_empty() {
        trim(tx, "boundaries", LIMIT).await?;
    }
    if !changes.phrases.is_empty() {
        trim(tx, "phrases", PHRASE_LIMIT).await?;
    }
    Ok(())
}

async fn trim(tx: &mut dyn Executor, table: &'static str, limit: usize) -> toasty::Result<()> {
    statement(format!(
        "DELETE FROM {table} WHERE id <= (
        SELECT id FROM {table} ORDER BY id DESC LIMIT 1 OFFSET ?1)"
    ))
    .bind(limit as i64)
    .exec(tx)
    .await?;
    Ok(())
}

#[test]
fn history_is_bounded_and_independent_of_the_session_and_legacy_json() -> Result<()> {
    let dir = tempdir()?;
    let session = dir.path().join("session.sqlite");
    let legacy = dir.path().join("ime-history-v1.json");
    let json = r#"{"candidates":[["へんかん","返還"]],"boundaries":[]}"#;
    write(&legacy, json)?;
    let (mut store, mut rows) = Store::open(&session)?;
    assert!(rows.candidates.is_empty());
    for i in 0..=PHRASE_LIMIT {
        rows.phrases.push_back(Phrase {
            reading: format!("よみ{i}"),
            text: format!("表記{i}"),
            confirmations: 1,
            last_confirmed: 100,
        });
    }
    store.learn(&rows)?;
    let stored = store
        .runtime
        .block_on(query("SELECT id FROM phrases").exec(&mut store.db))
        .map_err(Error::other)?;
    assert_eq!(stored.len(), PHRASE_LIMIT);
    drop(store);
    let (_, loaded) = Store::open(&session)?;
    assert_eq!(loaded.phrases[0].text, "表記1");
    assert_eq!(loaded.phrases.back().unwrap().text, format!("表記{PHRASE_LIMIT}"));
    assert_eq!(std::fs::read_to_string(legacy)?, json);
    assert!(!session.exists());
    Ok(())
}
