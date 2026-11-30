//! PostgreSQL and servers speaking its protocol (Redshift, openGauss, Greenplum).
//!
//! Statements run over the simple-query protocol, which returns every value as the
//! server's text and several result sets per statement; the column types come from
//! describing the statement afterwards (best effort).

use std::sync::Arc;

use anyhow::{Context, Result};
use futures_util::future::BoxFuture;
use futures_util::StreamExt;
use serde_json::Value;
use tokio_postgres::config::SslMode;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{CancelToken, Client, NoTls, SimpleQueryMessage};

use super::config::{Opts, TlsMode};
use super::model::{ColKind, Column, ResultSet};
use super::transport::Dialer;
use super::value::{self, Param};

pub struct Conn {
    pub client: Client,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn config(opts: &Opts, database: &str) -> tokio_postgres::Config {
    let mut c = tokio_postgres::Config::new();
    c.user(if opts.user.is_empty() { "postgres" } else { &opts.user });
    if !opts.password.is_empty() {
        c.password(opts.password.as_bytes());
    }
    let db = if database.is_empty() { &opts.database } else { database };
    if !db.is_empty() {
        c.dbname(db);
    }
    if opts.variant != "redshift" {
        c.application_name("Nexterm");
    }
    if opts.read_only {
        c.options("-c default_transaction_read_only=on");
    }
    c.connect_timeout(opts.connect_timeout);
    c.ssl_mode(match opts.tls.mode {
        TlsMode::Disable => SslMode::Disable,
        TlsMode::Prefer => SslMode::Prefer,
        _ => SslMode::Require,
    });
    c
}

/// Boxed with owned inputs: rustc cannot prove the borrowing future `Send` (connect_raw's
/// TLS bounds), see CLAUDE.md.
pub fn open(opts: &Opts, dialer: &Arc<Dialer>, database: &str) -> BoxFuture<'static, Result<Conn>> {
    Box::pin(open_owned(opts.clone(), Arc::clone(dialer), database.to_string()))
}

async fn open_owned(opts: Opts, dialer: Arc<Dialer>, database: String) -> Result<Conn> {
    let cfg = config(&opts, &database);
    let work = async {
        let stream = dialer.dial(&opts.host, opts.port).await?;
        if opts.tls.mode == TlsMode::Disable {
            let connect: BoxFuture<'_, _> = Box::pin(cfg.connect_raw(stream, NoTls));
            let (client, conn) = connect.await?;
            let task = tokio::spawn(async move {
                let _ = conn.await;
            });
            Ok::<_, anyhow::Error>(Conn { client, task })
        } else {
            let tls = postgres_native_tls::TlsConnector::new(opts.tls.connector()?, &opts.host);
            let connect: BoxFuture<'_, _> = Box::pin(cfg.connect_raw(stream, tls));
            let (client, conn) = connect.await?;
            let task = tokio::spawn(async move {
                let _ = conn.await;
            });
            Ok(Conn { client, task })
        }
    };
    tokio::time::timeout(opts.connect_timeout, work).await.context("连接超时")?
}

/// Ask the server to cancel what `token`'s connection is running.
pub fn cancel(opts: &Opts, dialer: &Arc<Dialer>, token: &CancelToken) -> BoxFuture<'static, Result<()>> {
    Box::pin(cancel_owned(opts.clone(), Arc::clone(dialer), token.clone()))
}

async fn cancel_owned(opts: Opts, dialer: Arc<Dialer>, token: CancelToken) -> Result<()> {
    let stream = dialer.dial(&opts.host, opts.port).await?;
    if opts.tls.mode == TlsMode::Disable {
        let f: BoxFuture<'_, _> = Box::pin(token.cancel_query_raw(stream, NoTls));
        f.await?;
    } else {
        let tls = postgres_native_tls::TlsConnector::new(opts.tls.connector()?, &opts.host);
        let f: BoxFuture<'_, _> = Box::pin(token.cancel_query_raw(stream, tls));
        f.await?;
    }
    Ok(())
}

fn kind_of(t: &Type) -> ColKind {
    match *t {
        Type::INT2 | Type::INT4 | Type::INT8 | Type::OID | Type::FLOAT4 | Type::FLOAT8 | Type::NUMERIC => ColKind::Number,
        Type::BOOL => ColKind::Bool,
        Type::BYTEA => ColKind::Binary,
        Type::JSON | Type::JSONB => ColKind::Json,
        Type::DATE | Type::TIME | Type::TIMETZ | Type::TIMESTAMP | Type::TIMESTAMPTZ | Type::INTERVAL => ColKind::Time,
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UUID | Type::CHAR => ColKind::Text,
        _ => ColKind::Other,
    }
}

fn cell(text: Option<&str>, t: Option<&Type>) -> Value {
    let Some(s) = text else { return Value::Null };
    match t {
        Some(&Type::INT2) | Some(&Type::INT4) | Some(&Type::INT8) | Some(&Type::OID) => value::int_text(s),
        Some(&Type::FLOAT4) | Some(&Type::FLOAT8) => value::float_text(s),
        Some(&Type::BOOL) => Value::Bool(s == "t" || s == "true"),
        Some(&Type::BYTEA) => match s.strip_prefix("\\x").and_then(value::unhex) {
            Some(b) => value::bytes(&b),
            None => value::text(s.to_string()),
        },
        _ => value::text(s.to_string()),
    }
}

impl Conn {
    pub async fn run(&mut self, sql: &str, max_rows: usize) -> Result<Vec<ResultSet>> {
        let stream = self.client.simple_query_raw(sql).await?;
        futures_util::pin_mut!(stream);
        let mut out: Vec<ResultSet> = Vec::new();
        let mut current: Option<ResultSet> = None;
        while let Some(msg) = stream.next().await {
            match msg? {
                SimpleQueryMessage::RowDescription(cols) => {
                    current = Some(ResultSet {
                        columns: cols.iter().map(|c| Column::new(c.name(), "", ColKind::Other)).collect(),
                        ..Default::default()
                    });
                }
                SimpleQueryMessage::Row(row) => {
                    let set = current.get_or_insert_with(|| ResultSet {
                        columns: row.columns().iter().map(|c| Column::new(c.name(), "", ColKind::Other)).collect(),
                        ..Default::default()
                    });
                    if set.rows.len() >= max_rows {
                        set.truncated = true;
                        continue;
                    }
                    set.rows.push((0..row.len()).map(|i| row.get(i).map(str::to_string).map(Value::String).unwrap_or(Value::Null)).collect());
                }
                SimpleQueryMessage::CommandComplete(n) => match current.take() {
                    Some(set) => out.push(set),
                    None => out.push(ResultSet::affected(n)),
                },
                _ => {}
            }
        }
        if let Some(set) = current.take() {
            out.push(set);
        }
        // Types of a row-returning statement, to show and edit its values properly.
        if out.len() == 1 && !out[0].columns.is_empty() {
            if let Ok(stmt) = self.client.prepare(sql).await {
                if stmt.columns().len() == out[0].columns.len() {
                    let types: Vec<Type> = stmt.columns().iter().map(|c| c.type_().clone()).collect();
                    let set = &mut out[0];
                    for (c, t) in set.columns.iter_mut().zip(&types) {
                        c.db_type = t.name().to_string();
                        c.kind = kind_of(t);
                    }
                    for row in &mut set.rows {
                        for (v, t) in row.iter_mut().zip(&types) {
                            if let Value::String(s) = v {
                                *v = cell(Some(s), Some(t));
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// Parameters are sent as text; the statement casts them (`dialect::placeholder`).
    pub async fn exec(&mut self, sql: &str, params: Vec<Param>) -> Result<u64> {
        let texts: Vec<Option<String>> = params.iter().map(Param::as_text).collect();
        let refs: Vec<&(dyn ToSql + Sync)> = texts.iter().map(|t| t as &(dyn ToSql + Sync)).collect();
        Ok(self.client.execute(sql, &refs).await?)
    }

    pub async fn ping(&mut self) -> bool {
        !self.client.is_closed() && self.client.simple_query("").await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_values_by_type() {
        assert_eq!(cell(Some("12"), Some(&Type::INT4)), serde_json::json!(12));
        assert_eq!(cell(Some("9007199254740993"), Some(&Type::INT8)), serde_json::json!("9007199254740993"));
        assert_eq!(cell(Some("t"), Some(&Type::BOOL)), serde_json::json!(true));
        assert_eq!(cell(Some("\\x0aff"), Some(&Type::BYTEA)), serde_json::json!({"$bin": "0aff", "len": 2}));
        assert_eq!(cell(Some("1.50"), Some(&Type::NUMERIC)), serde_json::json!("1.50"));
        assert_eq!(cell(None, Some(&Type::TEXT)), Value::Null);
    }
}
