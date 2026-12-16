use std::path::Path;

use rusqlite::{Connection, OpenFlags, Result, params};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::json;

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Role {
    User,
    Assistant,
}

impl rusqlite::types::FromSql for Role {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        match value.as_str()? {
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            _ => Err(rusqlite::types::FromSqlError::Other(
                "invalid message role".into(),
            )),
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ConversationPage {
    conversation_id: i64,
    messages: Vec<PastMessage>,
}

#[derive(Serialize, JsonSchema)]
struct PastMessage {
    position: i64,
    role: Role,
    text: String,
    next_cursor: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ConversationHit {
    conversation_id: i64,
    position: i64,
    role: Role,
    excerpt: String,
    truncated: bool,
}

pub fn context(
    path: &Path,
    id: i64,
    position: i64,
    radius: i64,
    cursor: i64,
) -> Result<ConversationPage> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut statement = db.prepare(
        "SELECT position, role, substr(body, ?4 + 1, 8192), length(body) - ?4 > 8192
             FROM messages WHERE thread_id = ?1 AND position BETWEEN ?2 AND ?3 ORDER BY position",
    )?;
    let radius = if cursor == 0 { radius } else { 0 };
    let messages = statement
        .query_map(
            params![
                id,
                position - radius,
                position.saturating_add(radius),
                cursor
            ],
            |row| {
                let more = row.get::<_, bool>(3)?;
                Ok(PastMessage {
                    position: row.get(0)?,
                    role: row.get(1)?,
                    text: row.get(2)?,
                    next_cursor: more.then(|| cursor + 8192),
                })
            },
        )?
        .collect::<Result<Vec<_>>>()?;
    if !messages.iter().any(|m| m.position == position) {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(ConversationPage {
        conversation_id: id,
        messages,
    })
}

pub fn search(
    path: &Path,
    exclude: i64,
    documents: &[String],
    query: &str,
    cursor: i64,
) -> Result<Vec<ConversationHit>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut statement = db.prepare(
            "SELECT t.id, m.position, m.role,
                    substr(m.body, max(1, min(length(m.body) - 399, instr(m.body, ?1) - 120)), 400),
                    length(m.body) > 400
             FROM threads t JOIN messages m ON m.thread_id = t.id
             WHERE t.id != ?2 AND t.document IN (SELECT value FROM json_each(?3)) AND instr(m.body, ?1) > 0
             ORDER BY t.updated DESC, m.position DESC LIMIT 11 OFFSET ?4",
        )?;
    statement
        .query_map(
            params![query, exclude, json!(documents).to_string(), cursor],
            |row| {
                Ok(ConversationHit {
                    conversation_id: row.get(0)?,
                    position: row.get(1)?,
                    role: row.get(2)?,
                    excerpt: row.get(3)?,
                    truncated: row.get(4)?,
                })
            },
        )?
        .collect()
}
