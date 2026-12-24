//! One ordered event stream per window. NES never overlaps requests in a window.
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(test)]
use std::sync::mpsc::channel;
use std::{
    fs::OpenOptions,
    io::{Error, Result},
    path::Path,
    sync::mpsc::Receiver,
};

use jiff::Timestamp;
use serde_json::value::RawValue;
#[cfg(test)]
use tempfile::tempdir;
use toasty::{
    Db,
    schema::{Load, db::Type},
    sql::{query, statement},
};
use toasty_driver_sqlite::Sqlite;

use super::{schema::migrate_wal, session::run};

pub enum Event {
    Request(Box<RawValue>),
    Response { body: Option<Box<RawValue>>, latency_ms: i64, error: Option<String> },
    Displayed,
    Decided(&'static str),
}

const CREATE: &[&str] = &["CREATE TABLE suggestions (
    id INTEGER PRIMARY KEY, requested_at TEXT NOT NULL, request TEXT NOT NULL,
    response TEXT, latency_ms INTEGER, error TEXT, displayed_at TEXT, decided_at TEXT,
    outcome TEXT NOT NULL DEFAULT 'pending',
    model TEXT AS (coalesce(response ->> 'model', request ->> 'model')),
    reasoning_effort TEXT AS (coalesce(response ->> '$.reasoning.effort', request ->> '$.reasoning.effort')),
    service_tier TEXT AS (coalesce(response ->> 'service_tier', request ->> 'service_tier')),
    input_tokens INTEGER AS (response ->> '$.usage.input_tokens'),
    output_tokens INTEGER AS (response ->> '$.usage.output_tokens'),
    cached_tokens INTEGER AS (response ->> '$.usage.input_tokens_details.cached_tokens'),
    cache_write_tokens INTEGER AS (response ->> '$.usage.input_tokens_details.cache_write_tokens')
)"];
const MIGRATIONS: &[&[&str]] =
    &[&["SELECT id, requested_at, request, response, latency_ms, error,
    displayed_at, decided_at, outcome, model, reasoning_effort, service_tier, input_tokens,
    output_tokens, cached_tokens, cache_write_tokens FROM suggestions LIMIT 0"]];

pub fn record(session: &Path, events: Receiver<(Timestamp, Event)>) -> Result<()> {
    let path = session.with_file_name("suggestions.sqlite");
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    OpenOptionsExt::mode(&mut options, 0o600);
    options.create(true).append(true).open(&path)?;
    run(async {
        let mut db = Db::builder()
            .max_pool_size(1)
            .build(Sqlite::open(&path))
            .await
            .map_err(Error::other)?;
        migrate_wal(&mut db, "suggestions", CREATE, MIGRATIONS)
            .await
            .map_err(Error::other)?;
        let mut id = 0;
        for (at, event) in events {
            let at = at.to_string();
            let update = match event {
                Event::Request(body) => {
                    let mut rows = query("INSERT INTO suggestions(requested_at, request) VALUES (?1, ?2) RETURNING id")
                        .bind(at).bind(Box::<str>::from(body).into_string()).exec(&mut db).await.map_err(Error::other)?;
                    let row = rows.pop().ok_or_else(|| Error::other("Missing suggestion id"))?;
                    id = i64::load(row.into_record()[0].take()).map_err(Error::other)?;
                    continue;
                }
                Event::Response { body, latency_ms, error } => statement(
                    "UPDATE suggestions SET response=?2, latency_ms=?3, error=?4 WHERE id=?1",
                )
                .bind(id)
                .bind_typed(body.map(|v| Box::<str>::from(v).into_string()), Type::Text)
                .bind(latency_ms)
                .bind_typed(error, Type::Text),
                Event::Displayed => statement("UPDATE suggestions SET displayed_at=?2 WHERE id=?1")
                    .bind(id)
                    .bind(at),
                Event::Decided(outcome) => {
                    statement("UPDATE suggestions SET decided_at=?2, outcome=?3 WHERE id=?1")
                        .bind(id)
                        .bind(at)
                        .bind(outcome)
                }
            };
            update.exec(&mut db).await.map_err(Error::other)?;
        }
        Ok(())
    })
}

#[test]
fn decisions_and_usage_stay_with_their_request() {
    use serde_json::from_str;

    let dir = tempdir().unwrap();
    let (tx, rx) = channel();
    let response = r#"{"model":"actual", "usage":{"input_tokens_details":{
        "cached_tokens":1024, "cache_write_tokens":57
    }}, "unknown":{"id":123456789012345678901234567890}}"#;
    for event in [
        Event::Request(from_str(r#"{"model":"alias", "reasoning":{"effort":"none"}}"#).unwrap()),
        Event::Response {
            body: Some(from_str(response).unwrap()),
            latency_ms: 321,
            error: None,
        },
        Event::Displayed,
        Event::Decided("accepted"),
        Event::Request(from_str(r#"{"model":"other"}"#).unwrap()),
        Event::Response {
            body: None,
            latency_ms: 8000,
            error: Some("timeout".into()),
        },
        Event::Decided("error"),
    ] {
        tx.send((Timestamp::now(), event)).unwrap();
    }
    drop(tx);
    record(&dir.path().join("session.sqlite"), rx).unwrap();
    run(async {
        let mut db = Db::builder()
            .build(Sqlite::open(dir.path().join("suggestions.sqlite")))
            .await
            .map_err(Error::other)?;
        let rows = query(
            "SELECT id FROM suggestions WHERE decided_at IS NOT NULL AND (
                (id=1 AND model='actual' AND reasoning_effort='none' AND outcome='accepted'
                    AND displayed_at IS NOT NULL AND latency_ms=321 AND cached_tokens=1024
                    AND cache_write_tokens=57 AND error IS NULL AND response=?1)
                OR (id=2 AND model='other' AND outcome='error' AND displayed_at IS NULL
                    AND response IS NULL AND cached_tokens IS NULL AND error='timeout'))",
        )
        .bind(response)
        .exec(&mut db)
        .await
        .map_err(Error::other)?;
        assert_eq!(rows.len(), 2);
        Ok(())
    })
    .unwrap();
}
