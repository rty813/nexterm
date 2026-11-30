//! MySQL and servers speaking its protocol (MariaDB, TiDB, OceanBase, Doris, StarRocks).

use std::sync::Arc;

use anyhow::{Context, Result};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::Queryable;
use mysql_async::{OptsBuilder, Params, SslOpts, Value as MyValue};
use serde_json::Value;

use super::config::{Opts, TlsMode};
use super::model::{ColKind, Column, ResultSet};
use super::value::{self, Param};

pub struct Conn {
    pub conn: mysql_async::Conn,
}

/// `forward`: the local port that leads to the server (jump host / proxy), else direct.
pub async fn open(opts: &Opts, forward: Option<u16>, database: &str) -> Result<Conn> {
    let database = if database.is_empty() { opts.database.as_str() } else { database };
    let attempt = |tls: bool| {
        let mut b = OptsBuilder::default()
            .ip_or_hostname(if forward.is_some() { "127.0.0.1".to_string() } else { opts.host.clone() })
            .tcp_port(forward.unwrap_or(opts.port))
            .user((!opts.user.is_empty()).then(|| opts.user.clone()))
            .pass((!opts.password.is_empty()).then(|| opts.password.clone()))
            .db_name((!database.is_empty()).then(|| database.to_string()))
            .prefer_socket(false)
            .stmt_cache_size(0)
            // Matched rather than changed rows, so an edit that leaves a row as it was counts.
            .client_found_rows(true);
        if opts.read_only {
            b = b.init(vec!["SET SESSION TRANSACTION READ ONLY"]);
        }
        if tls {
            let mut ssl = SslOpts::default()
                .with_danger_accept_invalid_certs(!opts.tls.mode.checks_chain())
                .with_danger_skip_domain_validation(opts.tls.mode != TlsMode::VerifyFull);
            if let Some(ca) = &opts.tls.ca_file {
                ssl = ssl.with_root_certs(vec![ca.clone().into()]);
            }
            if forward.is_some() {
                ssl = ssl.with_danger_tls_hostname_override(Some(opts.host.clone()));
            }
            b = b.ssl_opts(ssl);
        }
        b
    };
    let connect = |b: OptsBuilder| async move {
        tokio::time::timeout(opts.connect_timeout, mysql_async::Conn::new(b))
            .await
            .context("连接超时")?
            .map_err(anyhow::Error::from)
    };
    let conn = match opts.tls.mode {
        TlsMode::Disable => connect(attempt(false)).await?,
        // Servers without TLS: go on in plain text, as the mysql client does by default.
        TlsMode::Prefer => match connect(attempt(true)).await {
            Ok(c) => c,
            Err(e) if format!("{e:#}").to_ascii_lowercase().contains("ssl") || format!("{e:#}").contains("TLS") => connect(attempt(false)).await?,
            Err(e) => return Err(e),
        },
        _ => connect(attempt(true)).await?,
    };
    Ok(Conn { conn })
}

fn type_name(t: ColumnType) -> &'static str {
    use ColumnType::*;
    match t {
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => "decimal",
        MYSQL_TYPE_TINY => "tinyint",
        MYSQL_TYPE_SHORT => "smallint",
        MYSQL_TYPE_LONG => "int",
        MYSQL_TYPE_INT24 => "mediumint",
        MYSQL_TYPE_LONGLONG => "bigint",
        MYSQL_TYPE_FLOAT => "float",
        MYSQL_TYPE_DOUBLE => "double",
        MYSQL_TYPE_NULL => "null",
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "date",
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "time",
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => "datetime",
        MYSQL_TYPE_YEAR => "year",
        MYSQL_TYPE_BIT => "bit",
        MYSQL_TYPE_JSON => "json",
        MYSQL_TYPE_ENUM => "enum",
        MYSQL_TYPE_SET => "set",
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB => "blob",
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING => "varchar",
        MYSQL_TYPE_STRING => "char",
        MYSQL_TYPE_GEOMETRY => "geometry",
        _ => "",
    }
}

fn column(c: &mysql_async::Column) -> Column {
    use ColumnType::*;
    let t = c.column_type();
    let binary = c.character_set() == 63 && c.flags().contains(ColumnFlags::BINARY_FLAG);
    let kind = match t {
        MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONGLONG | MYSQL_TYPE_YEAR
        | MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE | MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => ColKind::Number,
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 | MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE | MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2
        | MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => ColKind::Time,
        MYSQL_TYPE_JSON => ColKind::Json,
        MYSQL_TYPE_BIT | MYSQL_TYPE_GEOMETRY => ColKind::Binary,
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB | MYSQL_TYPE_VARCHAR
        | MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_STRING
            if binary =>
        {
            ColKind::Binary
        }
        _ => ColKind::Text,
    };
    let name = match (type_name(t), binary) {
        ("blob", false) => "text",
        ("varchar", true) => "varbinary",
        ("char", true) => "binary",
        (n, _) => n,
    };
    let unsigned = c.flags().contains(ColumnFlags::UNSIGNED_FLAG) && kind == ColKind::Number;
    Column::new(c.name_str(), if unsigned { format!("{name} unsigned") } else { name.to_string() }, kind)
}

fn cell(v: MyValue, col: &mysql_async::Column, kind: ColKind) -> Value {
    use ColumnType::*;
    match v {
        MyValue::NULL => Value::Null,
        MyValue::Int(i) => value::int(i),
        MyValue::UInt(u) => value::uint(u),
        MyValue::Float(f) => value::float(f as f64),
        MyValue::Double(f) => value::float(f),
        MyValue::Bytes(b) => match col.column_type() {
            MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONGLONG | MYSQL_TYPE_YEAR => {
                value::int_text(&String::from_utf8_lossy(&b))
            }
            MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => value::float_text(&String::from_utf8_lossy(&b)),
            MYSQL_TYPE_BIT if b.len() <= 8 => value::uint(b.iter().fold(0u64, |acc, x| (acc << 8) | *x as u64)),
            _ if kind == ColKind::Binary => value::bytes(&b),
            _ => value::text_bytes(&b),
        },
        other => Value::String(other.as_sql(true).trim_matches('\'').to_string()),
    }
}

fn param(p: Param) -> MyValue {
    match p {
        Param::Null => MyValue::NULL,
        Param::Bool(b) => MyValue::Int(b as i64),
        Param::Int(i) => MyValue::Int(i),
        Param::Float(f) => MyValue::Double(f),
        Param::Text(s) => MyValue::Bytes(s.into_bytes()),
        Param::Bytes(b) => MyValue::Bytes(b),
    }
}

impl Conn {
    pub async fn run(&mut self, sql: &str, max_rows: usize) -> Result<Vec<ResultSet>> {
        let mut res = self.conn.query_iter(sql).await?;
        let mut out = Vec::new();
        for _ in 0..10_000 {
            let cols: Arc<[mysql_async::Column]> = res.columns().unwrap_or_else(|| Arc::from(Vec::new()));
            if cols.is_empty() {
                out.push(ResultSet::affected(res.affected_rows()));
                let _ = res.next().await?;
            } else {
                let columns: Vec<Column> = cols.iter().map(column).collect();
                let mut set = ResultSet { columns, ..Default::default() };
                while let Some(row) = res.next().await? {
                    if set.rows.len() >= max_rows {
                        set.truncated = true;
                        continue;
                    }
                    let values = row.unwrap();
                    set.rows.push(values.into_iter().enumerate().map(|(i, v)| cell(v, &cols[i], set.columns[i].kind)).collect());
                }
                out.push(set);
            }
            if res.is_empty() {
                break;
            }
        }
        Ok(out)
    }

    pub async fn exec(&mut self, sql: &str, params: Vec<Param>) -> Result<u64> {
        let params = if params.is_empty() { Params::Empty } else { Params::Positional(params.into_iter().map(param).collect()) };
        self.conn.exec_drop(sql, params).await?;
        Ok(self.conn.affected_rows())
    }

    pub fn id(&self) -> u32 {
        self.conn.id()
    }

    pub async fn ping(&mut self) -> bool {
        self.conn.ping().await.is_ok()
    }
}
