//! SQL Server (TDS through tiberius, TLS through SChannel).

use std::sync::Arc;

use anyhow::{bail, Context, Result};
use futures_util::TryStreamExt;
use serde_json::Value;
use tiberius::{AuthMethod, ColumnData, EncryptionLevel, FromSql, Query, QueryItem};
use tokio_util::compat::{Compat, TokioAsyncReadCompatExt};

use super::config::{Opts, TlsMode};
use super::model::{ColKind, Column, ResultSet};
use super::sqltext::{self, Kind};
use super::transport::Dialer;
use super::value::{self, Param};
use crate::net::BoxedStream;

pub struct Conn {
    pub client: tiberius::Client<Compat<BoxedStream>>,
}

fn config(opts: &Opts, host: &str, port: u16, database: &str) -> Result<tiberius::Config> {
    let mut c = tiberius::Config::new();
    c.host(host);
    c.port(port);
    let db = if database.is_empty() { &opts.database } else { database };
    if !db.is_empty() {
        c.database(db);
    }
    c.application_name("Nexterm");
    match opts.opt_str("auth").as_str() {
        "windows" => {
            #[cfg(windows)]
            {
                if opts.user.is_empty() {
                    c.authentication(AuthMethod::Integrated);
                } else {
                    c.authentication(AuthMethod::windows(&opts.user, &opts.password));
                }
            }
            #[cfg(not(windows))]
            bail!("Windows 身份验证只能在 Windows 上使用");
        }
        _ => c.authentication(AuthMethod::sql_server(&opts.user, &opts.password)),
    }
    c.encryption(match opts.tls.mode {
        TlsMode::Disable => EncryptionLevel::Off,
        TlsMode::Prefer => EncryptionLevel::On,
        _ => EncryptionLevel::Required,
    });
    if opts.tls.mode.checks_chain() {
        if let Some(ca) = &opts.tls.ca_file {
            c.trust_cert_ca(ca.display().to_string());
        }
    } else {
        c.trust_cert();
    }
    if opts.read_only {
        c.readonly(true);
    }
    Ok(c)
}

pub async fn open(opts: &Opts, dialer: &Arc<Dialer>, database: &str) -> Result<Conn> {
    let work = async {
        let (mut host, mut port) = (opts.host.clone(), opts.port);
        // Azure SQL may send the client to another node once.
        for _ in 0..2 {
            let cfg = config(opts, &host, port, database)?;
            let stream = dialer.dial(&host, port).await?;
            match tiberius::Client::connect(cfg, stream.compat()).await {
                Ok(client) => return Ok(Conn { client }),
                Err(tiberius::error::Error::Routing { host: h, port: p }) => {
                    host = h;
                    port = p;
                }
                Err(e) => return Err(anyhow::Error::from(e)),
            }
        }
        bail!("SQL Server 重定向次数过多")
    };
    tokio::time::timeout(opts.connect_timeout, work).await.context("连接超时")?
}

fn kind_of(name: &str) -> ColKind {
    let n = name.to_ascii_lowercase();
    if n.starts_with("int") || n.contains("float") || n.contains("decimal") || n.contains("numeric") || n.contains("money") {
        ColKind::Number
    } else if n.starts_with("bit") {
        ColKind::Bool
    } else if n.contains("date") || n.contains("time") {
        ColKind::Time
    } else if n.contains("binary") || n.contains("image") || n == "udt" {
        ColKind::Binary
    } else {
        ColKind::Text
    }
}

pub(super) fn cell(data: &ColumnData<'static>) -> Value {
    match data {
        ColumnData::U8(v) => v.map(|x| Value::from(x)).unwrap_or(Value::Null),
        ColumnData::I16(v) => v.map(|x| Value::from(x)).unwrap_or(Value::Null),
        ColumnData::I32(v) => v.map(|x| Value::from(x)).unwrap_or(Value::Null),
        ColumnData::I64(v) => v.map(value::int).unwrap_or(Value::Null),
        ColumnData::F32(v) => v.map(|x| value::float(x as f64)).unwrap_or(Value::Null),
        ColumnData::F64(v) => v.map(value::float).unwrap_or(Value::Null),
        ColumnData::Bit(v) => v.map(Value::Bool).unwrap_or(Value::Null),
        ColumnData::String(v) => v.as_ref().map(|s| value::text(s.to_string())).unwrap_or(Value::Null),
        ColumnData::Guid(v) => v.map(|g| Value::String(g.to_string().to_uppercase())).unwrap_or(Value::Null),
        ColumnData::Binary(v) => v.as_ref().map(|b| value::bytes(b)).unwrap_or(Value::Null),
        ColumnData::Numeric(v) => v.map(|n| Value::String(n.to_string())).unwrap_or(Value::Null),
        ColumnData::Xml(v) => v.as_ref().map(|x| value::text(x.to_string())).unwrap_or(Value::Null),
        ColumnData::Date(_) => chrono::NaiveDate::from_sql(data).ok().flatten().map(|d| Value::String(d.to_string())).unwrap_or(Value::Null),
        ColumnData::Time(_) => chrono::NaiveTime::from_sql(data).ok().flatten().map(|d| Value::String(d.to_string())).unwrap_or(Value::Null),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => chrono::NaiveDateTime::from_sql(data)
            .ok()
            .flatten()
            .map(|d| Value::String(d.format("%Y-%m-%d %H:%M:%S%.f").to_string()))
            .unwrap_or(Value::Null),
        ColumnData::DateTimeOffset(_) => chrono::DateTime::<chrono::Utc>::from_sql(data)
            .ok()
            .flatten()
            .map(|d| Value::String(d.to_rfc3339()))
            .unwrap_or(Value::Null),
    }
}

impl Conn {
    pub async fn run(&mut self, sql: &str, max_rows: usize) -> Result<Vec<ResultSet>> {
        let info = sqltext::classify(sql, super::config::Engine::Sqlserver);
        let first = sql.trim_start().split_whitespace().next().unwrap_or("").to_ascii_uppercase();
        if info.kind == Kind::Write && matches!(first.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE") && !sql.to_ascii_uppercase().contains("OUTPUT") {
            let n = self.client.execute(sql, &[]).await?.total();
            return Ok(vec![ResultSet::affected(n)]);
        }
        let mut stream = self.client.simple_query(sql).await?;
        let mut out: Vec<ResultSet> = Vec::new();
        while let Some(item) = stream.try_next().await? {
            match item {
                QueryItem::Metadata(meta) => out.push(ResultSet {
                    columns: meta
                        .columns()
                        .iter()
                        .map(|c| {
                            let t = format!("{:?}", c.column_type()).to_ascii_lowercase();
                            Column::new(c.name(), t.clone(), kind_of(&t))
                        })
                        .collect(),
                    ..Default::default()
                }),
                QueryItem::Row(row) => {
                    let Some(set) = out.last_mut() else { continue };
                    if set.rows.len() >= max_rows {
                        set.truncated = true;
                        continue;
                    }
                    set.rows.push(row.cells().map(|(_, d)| cell(d)).collect());
                }
            }
        }
        if out.is_empty() {
            out.push(ResultSet::default());
        }
        Ok(out)
    }

    pub async fn exec(&mut self, sql: &str, params: Vec<Param>) -> Result<u64> {
        let mut q = Query::new(sql.to_string());
        for p in params {
            match p {
                Param::Null => q.bind(Option::<String>::None),
                Param::Bool(b) => q.bind(b),
                Param::Int(i) => q.bind(i),
                Param::Float(f) => q.bind(f),
                Param::Text(s) => q.bind(s),
                Param::Bytes(b) => q.bind(b),
            }
        }
        Ok(q.execute(&mut self.client).await?.total())
    }

    pub async fn ping(&mut self) -> bool {
        match self.client.simple_query("SELECT 1").await {
            Ok(s) => s.into_results().await.is_ok(),
            Err(_) => false,
        }
    }
}
