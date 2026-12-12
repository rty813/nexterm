//! Bounded, read-only requests shared by the desktop, node and phone.
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Semaphore;

pub fn validate(req: &Value) -> Result<(), String> {
    if !matches!(req["op"].as_str(), Some("list" | "messages"))
        || req["q"].as_str().unwrap_or("").len() > 1024
        || req
            .get("offset")
            .is_some_and(|v| !matches!(v.as_u64(), Some(0..=1_000_000)))
        || req
            .get("limit")
            .is_some_and(|v| !matches!(v.as_u64(), Some(1..=100)))
        || req.get("q").is_some_and(|v| !v.is_string())
        || req.get("fullText").is_some_and(|v| !v.is_boolean())
        || req.to_string().len() > 4096
    {
        return Err("Invalid Agent history request".into());
    }
    if let Some(pid) = req.get("shellPid") {
        if req["op"] != "list" || req["app"] != "codex"
            || !matches!(pid.as_u64(), Some(2..=4194304))
            || ["q", "id", "offset", "fullText"].iter().any(|k| req.get(*k).is_some())
        {
            return Err("Invalid Agent shell".into());
        }
    }
    if req["op"] == "messages" || req.get("id").is_some() {
        let id = req["id"].as_str().unwrap_or("");
        if !matches!(
            req["app"].as_str(),
            Some("codex" | "claude" | "agy" | "opencode")
        ) || id.is_empty()
            || id.len() > 256
            || matches!(id, "." | "..")
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err("Invalid Agent session".into());
        }
    }
    Ok(())
}

pub async fn read(req: Value) -> Result<Value, String> {
    validate(&req)?;
    static READS: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();
    let permit = READS
        .get_or_init(|| Arc::new(Semaphore::new(3)))
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        crate::agent_history::query(req)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Leave room for the RPC envelope and encryption in a 1 MiB frame.
pub fn transport_page(mut page: Value) -> Result<Value, String> {
    if page.to_string().len() < 800_000 {
        return Ok(page);
    }
    if let Some(rows) = page["messages"].as_array_mut() {
        let limit = 600_000 / rows.len().max(1);
        for row in rows {
            if let Some(body) = row["text"].as_str() {
                if body.len() > limit {
                    let end = body
                        .char_indices()
                        .find(|(i, _)| *i >= limit)
                        .map_or(body.len(), |(i, _)| i);
                    row["text"] = Value::String(format!("{}\n[…]", &body[..end]));
                }
            }
        }
    }
    if page.to_string().len() >= 800_000 {
        return Err("Agent page too large".into());
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_known_history_requests() {
        for id in ["", "../../etc/passwd", "-foo;echo", "a\nb"] {
            assert!(validate(&json!({"op":"messages","app":"codex","id":id})).is_err());
        }
        assert!(validate(&json!({"op":"messages","app":"codex","id":"thread-23"})).is_ok());
        assert!(validate(&json!({"op":"list","app":"codex","shellPid":4321})).is_ok());
        assert!(validate(&json!({"op":"list","app":"codex","shellPid":"42"})).is_err());
        assert!(validate(&json!({"op":"list","app":"claude","shellPid":4321})).is_err());
        assert!(validate(&json!({"op":"resume"})).is_err());
        let v = transport_page(json!({"messages":[{"text":"示".repeat(400000)}]})).unwrap();
        assert!(v["messages"][0]["text"].as_str().unwrap().ends_with("[…]"));
    }
}
