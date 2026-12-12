use super::{jsonl::MAX_LINE, messages, App, Session};
use rusqlite::{types::ValueRef, Connection, OpenFlags, Result, Row};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(150))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    Ok(db)
}

fn decode(row: &Row, index: usize) -> Option<Value> {
    let bytes = row.get_ref(index).ok()?.as_bytes().ok()?;
    if bytes.len() > MAX_LINE {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

// agy versions store summaries either as individual columns or JSON in a
// metadata/value column. Never interpolate a column or table supplied by a store.
fn fields(row: &Row) -> Value {
    let mut data = serde_json::Map::new();
    for (i, name) in row.as_ref().column_names().enumerate() {
        let value = match row.get_ref(i) {
            Ok(ValueRef::Integer(n)) => n.into(),
            Ok(ValueRef::Real(n)) => n.into(),
            Ok(ValueRef::Text(bytes) | ValueRef::Blob(bytes)) if bytes.len() <= MAX_LINE => {
                let Ok(s) = std::str::from_utf8(bytes) else {
                    continue;
                };
                if matches!(
                    name,
                    "metadata" | "summary" | "value" | "data" | "summary_json" | "workspaces"
                ) && s.trim_start().starts_with(['{', '['])
                {
                    serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.to_owned()))
                } else {
                    Value::String(s.to_owned())
                }
            }
            _ => continue,
        };
        data.insert(name.to_owned(), value);
    }
    Value::Object(data)
}

pub(super) fn sessions(path: &Path, app: App) -> Result<Vec<Session>> {
    let db = open(path)?;
    let mut result = Vec::new();
    let queries: &[&str] = if app == App::Opencode {
        &["SELECT * FROM session"]
    } else {
        &[
            "SELECT * FROM conversation_summaries",
            "SELECT * FROM conversations",
            "SELECT * FROM summaries",
            "SELECT * FROM metadata",
            "SELECT * FROM kv",
        ]
    };
    let mut latest = if app == App::Opencode {
        db.prepare("SELECT data FROM message WHERE session_id=?1 ORDER BY time_created DESC,id DESC LIMIT 8").ok()
    } else {
        None
    };
    for sql in queries {
        let Ok(mut stmt) = db.prepare(sql) else {
            continue;
        };
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let Some(mut s) = Session::summary(app, &fields(row), "") else {
                continue;
            };
            if let Some(latest) = latest.as_mut() {
                let mut msgs = latest.query([&s.id])?;
                let mut recent = Vec::new();
                while let Some(m) = msgs.next()? {
                    if let Some(v) = decode(m, 0) {
                        recent.push(v);
                    }
                }
                for v in recent.iter().rev() {
                    s.stats(v);
                }
            }
            result.push(s);
        }
        break;
    }
    Ok(result)
}

pub(super) fn messages(path: &Path, id: &str, page: &mut messages::Page) -> Result<()> {
    let db = open(path)?;
    // Read parts for one message at a time so SQLite never sorts an entire
    // joined transcript (including potentially large tool results) for page one.
    let mut messages = db.prepare(
        "SELECT id,data FROM message WHERE session_id=?1 ORDER BY time_created DESC,id DESC",
    )?;
    let mut parts = db.prepare(
        "SELECT data,time_created FROM part WHERE message_id=?1 ORDER BY time_created DESC,id DESC",
    )?;
    let mut rows = messages.query([id])?;
    while let Some(row) = rows.next()? {
        let Some(message) = decode(row, 1) else {
            continue;
        };
        let mut inner = parts.query([row.get::<_, String>(0)?])?;
        while let Some(part) = inner.next()? {
            let Some(value) = decode(part, 0) else {
                continue;
            };
            if page.add(messages::opencode(&message, &value, part.get(1)?)) {
                return Ok(());
            }
        }
    }
    Ok(())
}
