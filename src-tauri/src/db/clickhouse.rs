//! ClickHouse over its HTTP interface. Through a jump host or proxy the requests go to the
//! pane's local SOCKS5 proxy (`transport::socks_shim`), which keeps the Host header and
//! TLS name real.

use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use serde_json::Value;

use super::config::{Opts, TlsMode};
use super::model::{ColKind, Column, ResultSet};
use super::transport::Shim;
use super::value;

#[derive(Clone)]
pub struct Conn {
    http: reqwest::Client,
    url: String,
    user: String,
    pass: String,
    pub database: String,
    read_only: bool,
    /// The query running now, for `KILL QUERY`.
    pub running: Arc<Mutex<Option<String>>>,
}

pub fn open(opts: &Opts, shim: Option<&Shim>, database: &str) -> Result<Conn> {
    let https = opts.opt_bool("https").unwrap_or(false) || opts.tls.mode.is_on();
    let mut b = reqwest::Client::builder().connect_timeout(opts.connect_timeout).tcp_nodelay(true);
    b = match shim {
        Some(s) => b.proxy(reqwest::Proxy::all(format!("socks5h://{}:{}@127.0.0.1:{}", s.user, s.pass, s.listener.port))?),
        None => b.no_proxy(),
    };
    if https {
        if !opts.tls.mode.checks_chain() {
            b = b.danger_accept_invalid_certs(true);
        }
        if opts.tls.mode != TlsMode::VerifyFull {
            b = b.danger_accept_invalid_hostnames(true);
        }
        if let Some(ca) = &opts.tls.ca_file {
            let pem = std::fs::read(ca).with_context(|| format!("无法读取 CA 证书 {}", ca.display()))?;
            for cert in reqwest::Certificate::from_pem_bundle(&pem)? {
                b = b.add_root_certificate(cert);
            }
        }
    }
    let host = if opts.host.contains(':') && !opts.host.starts_with('[') { format!("[{}]", opts.host) } else { opts.host.clone() };
    Ok(Conn {
        http: b.build()?,
        url: format!("{}://{}:{}/", if https { "https" } else { "http" }, host, opts.port),
        user: if opts.user.is_empty() { "default".into() } else { opts.user.clone() },
        pass: opts.password.clone(),
        database: if database.is_empty() { opts.database.clone() } else { database.to_string() },
        read_only: opts.read_only,
        running: Arc::default(),
    })
}

fn kind_of(t: &str) -> ColKind {
    let t = t.strip_prefix("Nullable(").and_then(|s| s.strip_suffix(')')).unwrap_or(t);
    let t = t.strip_prefix("LowCardinality(").and_then(|s| s.strip_suffix(')')).unwrap_or(t);
    if t.starts_with("Int") || t.starts_with("UInt") || t.starts_with("Float") || t.starts_with("Decimal") {
        ColKind::Number
    } else if t == "Bool" {
        ColKind::Bool
    } else if t.starts_with("Date") {
        ColKind::Time
    } else if t.starts_with("Array") || t.starts_with("Map") || t.starts_with("Tuple") || t.starts_with("JSON") || t.starts_with("Object") {
        ColKind::Json
    } else {
        ColKind::Text
    }
}

fn cell(v: Value, kind: ColKind) -> Value {
    match v {
        Value::String(s) if kind == ColKind::Number && !s.contains('.') => value::int_text(&s),
        Value::String(s) => value::text(s),
        v @ (Value::Array(_) | Value::Object(_)) => Value::String(v.to_string()),
        v => v,
    }
}

/// Percent-encode a query string value.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Parse `JSONCompactEachRowWithNamesAndTypes` output.
fn parse(body: &str, max_rows: usize) -> Option<ResultSet> {
    let mut lines = body.lines().filter(|l| !l.trim().is_empty());
    let names: Vec<String> = serde_json::from_str(lines.next()?).ok()?;
    let types: Vec<String> = serde_json::from_str(lines.next()?).ok()?;
    if names.len() != types.len() {
        return None;
    }
    let columns: Vec<Column> = names.iter().zip(&types).map(|(n, t)| Column::new(n, t, kind_of(t))).collect();
    let mut set = ResultSet { columns, ..Default::default() };
    for line in lines {
        if set.rows.len() >= max_rows {
            set.truncated = true;
            break;
        }
        let row: Vec<Value> = serde_json::from_str(line).ok()?;
        set.rows.push(row.into_iter().enumerate().map(|(i, v)| cell(v, set.columns.get(i).map(|c| c.kind).unwrap_or(ColKind::Other))).collect());
    }
    Some(set)
}

impl Conn {
    async fn post(&self, sql: &str, settings: &[(&str, String)]) -> Result<String> {
        let mut query: Vec<(&str, String)> = settings.to_vec();
        if !self.database.is_empty() {
            query.push(("database", self.database.clone()));
        }
        if self.read_only {
            query.push(("readonly", "2".into()));
        }
        let qs = query.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect::<Vec<_>>().join("&");
        let resp = self
            .http
            .post(format!("{}?{qs}", self.url))
            .header("X-ClickHouse-User", &self.user)
            .header("X-ClickHouse-Key", &self.pass)
            .body(sql.to_string())
            .send()
            .await
            .context("无法连接 ClickHouse")?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!("{}", text.trim());
        }
        Ok(text)
    }

    pub async fn run(&mut self, sql: &str, max_rows: usize) -> Result<Vec<ResultSet>> {
        let id = uuid::Uuid::new_v4().to_string();
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
        let settings = [
            ("query_id", id),
            ("default_format", "JSONCompactEachRowWithNamesAndTypes".into()),
            ("output_format_json_quote_64bit_integers", "1".into()),
            ("output_format_json_quote_decimals", "1".into()),
            ("max_result_rows", (max_rows + 1).to_string()),
            ("result_overflow_mode", "break".into()),
        ];
        let body = self.post(sql, &settings).await;
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let body = body?;
        if body.trim().is_empty() {
            return Ok(vec![ResultSet::default()]);
        }
        Ok(vec![parse(&body, max_rows).unwrap_or_else(|| ResultSet {
            columns: vec![Column::new("result", "String", ColKind::Text)],
            rows: body.lines().take(max_rows).map(|l| vec![Value::String(l.to_string())]).collect(),
            ..Default::default()
        })])
    }

    pub async fn kill(&self) {
        let Some(id) = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        let sql = format!("KILL QUERY WHERE query_id = '{}' ASYNC", id.replace('\'', ""));
        let mut c = self.clone();
        c.read_only = false;
        let _ = c.post(&sql, &[]).await;
    }

    pub async fn ping(&mut self) -> bool {
        self.post("SELECT 1", &[]).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compact_rows() {
        let body = "[\"id\",\"name\",\"tags\"]\n[\"UInt64\",\"String\",\"Array(String)\"]\n[\"18446744073709551615\",\"a\",[\"x\"]]\n[\"2\",\"b\",[]]\n";
        let set = parse(body, 10).unwrap();
        assert_eq!(set.columns[0].kind, ColKind::Number);
        assert_eq!(set.rows[0][0], serde_json::json!("18446744073709551615"));
        assert_eq!(set.rows[1][0], serde_json::json!(2));
        assert_eq!(set.rows[0][2], serde_json::json!("[\"x\"]"));
        assert!(parse(body, 1).unwrap().truncated);
        assert!(parse("not json", 1).is_none());
    }
}
