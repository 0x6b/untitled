//! Bounded IME learning, independent of document checkpoints.
use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::{Error, Result},
    path::Path,
};

use toasty::{
    Db, Executor,
    schema::Load,
    sql::{query, statement},
};
use toasty_driver_sqlite::{JournalMode, Sqlite};
use tokio::runtime::{Builder, Runtime};

pub const LIMIT: usize = 512;
pub const PHRASE_LIMIT: usize = 256;

#[derive(Clone)]
pub struct Phrase {
    pub reading: String,
    pub text: String,
    pub confirmations: i64,
    pub last_confirmed: i64,
}

/// Oldest first, so a batch can be replayed in insertion order.
#[derive(Default)]
pub struct Rows {
    pub candidates: VecDeque<(String, String)>,
    pub boundaries: VecDeque<(String, String, bool)>,
    pub phrases: VecDeque<Phrase>,
}

pub struct Store {
    db: Db,
    runtime: Runtime,
}

impl Store {
    pub fn open(session: &Path) -> Result<(Self, Rows)> {
        let path = session.with_file_name("ime.sqlite");
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.create(true).append(true).open(&path)?;
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let (db, rows) = runtime
            .block_on(async {
                let mut db = Db::builder()
                    .max_pool_size(1)
                    .build(Sqlite::open(&path).journal_mode(JournalMode::Wal))
                    .await?;
                let mut tx = db.transaction().await?;
                statement(
                    "CREATE TABLE IF NOT EXISTS candidates (
                id INTEGER PRIMARY KEY, reading TEXT NOT NULL UNIQUE, spelling TEXT NOT NULL)",
                )
                .exec(&mut tx)
                .await?;
                statement(
                    "CREATE TABLE IF NOT EXISTS boundaries (
                id INTEGER PRIMARY KEY, prefix TEXT NOT NULL, suffix TEXT NOT NULL,
                split INTEGER NOT NULL, UNIQUE(prefix, suffix))",
                )
                .exec(&mut tx)
                .await?;
                statement(
                    "CREATE TABLE IF NOT EXISTS phrases (
                id INTEGER PRIMARY KEY, reading TEXT NOT NULL, spelling TEXT NOT NULL UNIQUE,
                confirmations INTEGER NOT NULL, last_confirmed INTEGER NOT NULL)",
                )
                .exec(&mut tx)
                .await?;
                let mut rows = Rows::default();
                for row in
                    query("SELECT reading, spelling FROM candidates ORDER BY id DESC LIMIT ?1")
                        .bind(LIMIT as i64)
                        .exec(&mut tx)
                        .await?
                {
                    let mut r = row.into_record();
                    rows.candidates
                        .push_front((String::load(r[0].take())?, String::load(r[1].take())?));
                }
                for row in
                    query("SELECT prefix, suffix, split FROM boundaries ORDER BY id DESC LIMIT ?1")
                        .bind(LIMIT as i64)
                        .exec(&mut tx)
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
                              FROM phrases ORDER BY id DESC LIMIT ?1",
                )
                .bind(PHRASE_LIMIT as i64)
                .exec(&mut tx)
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
                tx.commit().await?;
                Ok::<_, toasty::Error>((db, rows))
            })
            .map_err(Error::other)?;
        Ok((Self { db, runtime }, rows))
    }

    pub fn save(&mut self, changes: &Rows) -> Result<()> {
        self.runtime
            .block_on(async {
                let mut tx = self.db.transaction().await?;
                // REPLACE assigns a fresh id, preserving order even within one commit.
                for (reading, spelling) in &changes.candidates {
                    statement("REPLACE INTO candidates(reading, spelling) VALUES (?1, ?2)")
                        .bind(reading)
                        .bind(spelling)
                        .exec(&mut tx)
                        .await?;
                }
                for (prefix, suffix, split) in &changes.boundaries {
                    statement("REPLACE INTO boundaries(prefix, suffix, split) VALUES (?1, ?2, ?3)")
                        .bind(prefix)
                        .bind(suffix)
                        .bind(i64::from(*split))
                        .exec(&mut tx)
                        .await?;
                }
                for p in &changes.phrases {
                    statement(
                        "REPLACE INTO phrases(reading, spelling, confirmations, last_confirmed)
                           VALUES (?1, ?2, ?3, ?4)",
                    )
                    .bind(&p.reading)
                    .bind(&p.text)
                    .bind(p.confirmations)
                    .bind(p.last_confirmed)
                    .exec(&mut tx)
                    .await?;
                }
                if !changes.candidates.is_empty() {
                    trim(&mut tx, "candidates", LIMIT).await?;
                }
                if !changes.boundaries.is_empty() {
                    trim(&mut tx, "boundaries", LIMIT).await?;
                }
                if !changes.phrases.is_empty() {
                    trim(&mut tx, "phrases", PHRASE_LIMIT).await?;
                }
                tx.commit().await
            })
            .map_err(Error::other)
    }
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
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("session-v3.sqlite");
    let legacy = dir.path().join("ime-history-v1.json");
    let json = r#"{"candidates":[["へんかん","返還"]],"boundaries":[]}"#;
    std::fs::write(&legacy, json)?;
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
    store.save(&rows)?;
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
