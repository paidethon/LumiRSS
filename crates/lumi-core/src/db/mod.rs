use std::fs;
use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use rusqlite::Connection;

use crate::error::{ErrorCode, LumiError, LumiResult};

pub mod control;
pub mod user;

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn open_wal_connection(path: &Path) -> LumiResult<Connection> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5_000))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(conn)
}

pub fn ensure_schema_kind(conn: &Connection, expected: &str) -> LumiResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_meta (
            key TEXT PRIMARY KEY NOT NULL,
            value TEXT NOT NULL
        );",
    )?;

    let existing: Option<String> = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_kind'",
            [],
            |row| row.get(0),
        )
        .map(Some)
        .or_else(|err| match err {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;

    match existing {
        None => {
            conn.execute(
                "INSERT INTO schema_meta (key, value) VALUES ('schema_kind', ?1)",
                [expected],
            )?;
            Ok(())
        }
        Some(actual) if actual == expected => Ok(()),
        Some(actual) => Err(LumiError::new(
            ErrorCode::SchemaMismatch,
            format!("Database schema_kind mismatch: expected '{expected}', found '{actual}'"),
        )),
    }
}
