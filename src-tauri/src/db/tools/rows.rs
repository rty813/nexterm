//! A single SELECT streams original values through a bounded channel. No
//! OFFSET paging, grid size limit, JSON number conversion, or cut-cell values.
use anyhow::{bail, ensure, Context, Result};
use futures_util::TryStreamExt;
use mysql_async::{
    consts::{ColumnFlags, ColumnType},
    prelude::Queryable,
    Value as MyValue,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio_util::sync::CancellationToken;

use super::{dialect, ident, qualified, Engine, Job, SqlConn, Table};
use crate::db::{
    mssql,
    value::{self, Param},
};

pub(super) type Row = Vec<Param>;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Filter {
    pub column: String,
    pub op: String,
    #[serde(default)]
    pub value: String,
}

impl Filter {
    fn condition(&self, e: Engine, table: &Table) -> Result<String> {
        ensure!(table.column(&self.column).is_some(), "tools:column · {}", self.column);
        let col = ident(e, &self.column);
        match self.op.as_str() {
            "isNull" => Ok(format!("{col} IS NULL")),
            "notNull" => Ok(format!("{col} IS NOT NULL")),
            "=" | "<>" | "<" | "<=" | ">" | ">=" | "LIKE" => {
                ensure!(!self.value.contains('\0'), "tools:filter");
                Ok(format!("{col} {} {}", self.op, dialect::string(e, &self.value)))
            }
            _ => bail!("tools:filter"),
        }
    }
}

pub(super) fn select(e: Engine, table: &Table, columns: &[String], filters: &[Filter], lock: bool, limit: Option<usize>) -> Result<String> {
    ensure!(!columns.is_empty() && columns.iter().all(|n| table.column(n).is_some()), "tools:column");
    let names = columns.iter().map(|n| ident(e, n)).collect::<Vec<_>>().join(", ");
    let mut sql = "SELECT ".to_string();
    if let (Some(n), Engine::Sqlserver) = (limit, e) {
        sql.push_str(&format!("TOP ({n}) "));
    }
    sql.push_str(&format!("{names} FROM {}", qualified(e, &table.at)));
    if lock && e == Engine::Sqlserver {
        sql.push_str(" WITH (UPDLOCK, HOLDLOCK)");
    }
    if !filters.is_empty() {
        let parts = filters.iter().map(|f| f.condition(e, table)).collect::<Result<Vec<_>>>()?;
        sql.push_str(" WHERE ");
        sql.push_str(&parts.join(" AND "));
    }
    if let Some(n) = limit.filter(|_| e != Engine::Sqlserver) {
        sql.push_str(&format!(" LIMIT {n}"));
    }
    if lock && matches!(e, Engine::Postgres | Engine::Mysql) {
        sql.push_str(" FOR UPDATE");
    }
    Ok(sql)
}

fn mysql_cell(cell: MyValue, c: &mysql_async::Column) -> Result<Param> {
    use ColumnType::*;
    Ok(match cell {
        MyValue::NULL => Param::Null,
        MyValue::Bytes(b) => match c.column_type() {
            MYSQL_TYPE_BIT => Param::Bytes(b),
            MYSQL_TYPE_GEOMETRY => bail!("tools:unsupportedColumn"),
            MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONGLONG | MYSQL_TYPE_YEAR => {
                let s = String::from_utf8(b)?;
                s.parse::<i64>().map(Param::Int).unwrap_or(Param::Text(s))
            }
            MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => Param::Float(String::from_utf8(b)?.parse()?),
            MYSQL_TYPE_DECIMAL
            | MYSQL_TYPE_NEWDECIMAL
            | MYSQL_TYPE_TIMESTAMP
            | MYSQL_TYPE_DATE
            | MYSQL_TYPE_NEWDATE
            | MYSQL_TYPE_TIME
            | MYSQL_TYPE_DATETIME
            | MYSQL_TYPE_TIMESTAMP2
            | MYSQL_TYPE_DATETIME2
            | MYSQL_TYPE_TIME2
            | MYSQL_TYPE_JSON => Param::Text(String::from_utf8(b)?),
            _ if c.character_set() == 63 && c.flags().contains(ColumnFlags::BINARY_FLAG) => Param::Bytes(b),
            _ => Param::Text(String::from_utf8(b)?),
        },
        MyValue::Int(i) => Param::Int(i),
        MyValue::UInt(i) => i64::try_from(i).map(Param::Int).unwrap_or_else(|_| Param::Text(i.to_string())),
        MyValue::Float(f) => Param::Float(f as f64),
        MyValue::Double(f) => Param::Float(f),
        _ => bail!("tools:unsupportedColumn"),
    })
}

async fn stream(db: &mut SqlConn, sql: &str, tx: Sender<Row>) -> Result<()> {
    match db {
        SqlConn::Sqlite(c) => {
            let sql = sql.to_owned();
            c.with(move |conn| {
                use rusqlite::types::ValueRef;
                let mut stmt = conn.prepare(&sql)?;
                ensure!(stmt.readonly(), "tools:filter");
                let width = stmt.column_count();
                let mut rows = stmt.raw_query();
                while let Some(r) = rows.next()? {
                    let mut row = Vec::with_capacity(width);
                    for i in 0..width {
                        row.push(match r.get_ref(i)? {
                            ValueRef::Null => Param::Null,
                            ValueRef::Integer(n) => Param::Int(n),
                            ValueRef::Real(f) if f.is_finite() => Param::Float(f),
                            ValueRef::Real(_) => bail!("tools:unsupportedColumn"),
                            ValueRef::Text(b) => Param::Text(std::str::from_utf8(b)?.to_owned()),
                            ValueRef::Blob(b) => Param::Bytes(b.to_vec()),
                        });
                    }
                    if tx.blocking_send(row).is_err() {
                        break;
                    }
                }
                Ok(())
            })
            .await?;
        }
        SqlConn::Mysql(c) => {
            let mut stream = c.conn.query_iter(sql).await?;
            let columns = stream.columns().context("tools:column")?;
            while let Some(r) = stream.next().await? {
                let row = r.unwrap().into_iter().zip(columns.iter()).map(|(v, c)| mysql_cell(v, c)).collect::<Result<Row>>()?;
                if tx.send(row).await.is_err() {
                    break;
                }
            }
        }
        SqlConn::Postgres(c) => {
            let stream = c.client.simple_query_raw(sql).await?;
            futures_util::pin_mut!(stream);
            while let Some(msg) = stream.try_next().await? {
                if let tokio_postgres::SimpleQueryMessage::Row(r) = msg {
                    let row = (0..r.len()).map(|i| r.get(i).map(|s| Param::Text(s.to_owned())).unwrap_or(Param::Null)).collect();
                    if tx.send(row).await.is_err() {
                        break;
                    }
                }
            }
        }
        SqlConn::Mssql(c) => {
            use tiberius::ColumnData;
            let mut stream = c.client.simple_query(sql).await?;
            while let Some(item) = stream.try_next().await? {
                if let tiberius::QueryItem::Row(r) = item {
                    let row = r
                        .cells()
                        .map(|(_, cell)| {
                            Ok(match cell {
                                ColumnData::String(Some(s)) => Param::Text(s.to_string()),
                                ColumnData::Binary(Some(b)) => Param::Bytes(b.to_vec()),
                                ColumnData::Xml(Some(x)) => Param::Text(x.to_string()),
                                ColumnData::I64(Some(i)) => Param::Int(*i),
                                _ => Param::from_cell(&mssql::cell(cell)).map_err(anyhow::Error::msg)?,
                            })
                        })
                        .collect::<Result<Row>>()?;
                    if tx.send(row).await.is_err() {
                        break;
                    }
                }
            }
        }
        _ => bail!("tools:engine"),
    }
    Ok(())
}

pub(super) async fn scan<T, F, Fut>(db: &mut SqlConn, sql: &str, token: &CancellationToken, consumer: F) -> Result<T>
where
    F: FnOnce(Receiver<Row>) -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let (tx, rx) = mpsc::channel(4);
    let work = async {
        let ((), result) = tokio::try_join!(stream(db, sql, tx), consumer(rx))?;
        Ok(result)
    };
    tokio::select! {
        _ = token.cancelled() => bail!("tools:cancelled"),
        result = work => result,
    }
}

pub(super) fn size(row: &Row) -> usize {
    row.iter()
        .map(|v| {
            std::mem::size_of::<Param>()
                + match v {
                    Param::Text(s) => s.len(),
                    Param::Bytes(b) => b.len(),
                    _ => 0,
                }
        })
        .sum()
}

/// Bound a comparison by both rows and actual bytes. Never compare a prefix
/// of a table or treat the rest as target-only deletions.
pub(super) async fn collect(job: &Job, db: &mut SqlConn, sql: &str, table: &str, side: &'static str) -> Result<Vec<Row>> {
    scan(db, sql, &job.token, |mut rx| async move {
        let mut rows = Vec::new();
        let mut bytes = 0;
        while let Some(row) = rx.recv().await {
            bytes += size(&row);
            ensure!(rows.len() < MAX_COMPARE && bytes <= 32 * 1024 * 1024, "tools:limit");
            rows.push(row);
            if rows.len() % 1000 == 0 {
                job.report(table, rows.len(), side)?;
            }
        }
        job.report(table, rows.len(), side)?;
        Ok(rows)
    })
    .await
}

pub(super) const MAX_COMPARE: usize = 50_000;

pub(super) fn literal(e: Engine, v: &Param) -> String {
    match v {
        Param::Bytes(bytes) if e == Engine::Mysql => format!("X'{}'", value::hex(bytes)),
        Param::Text(s) if e == Engine::Sqlite && s.contains('\0') => format!("CAST(X'{}' AS TEXT)", value::hex(s.as_bytes())),
        Param::Text(s) if e == Engine::Mysql && s.contains('\0') => format!("CONVERT(X'{}' USING utf8mb4)", value::hex(s.as_bytes())),
        Param::Float(n) if e == Engine::Sqlite && n.fract() == 0.0 => format!("{n:.1}"),
        _ => dialect::literal(e, v),
    }
}

/// Bind the actual values. In PostgreSQL the driver's text parameters need
/// the target's catalog type for casts, including arrays, UUIDs and bytea.
pub(super) fn bind(e: Engine, table: &Table, name: &str, position: usize) -> Result<String> {
    let col = table.column(name).context("tools:column")?;
    Ok(dialect::placeholder(e, position, &col.ty))
}

pub(super) fn insert_prefix(e: Engine, table: &Table, columns: &[String]) -> String {
    let names = columns.iter().map(|c| ident(e, c)).collect::<Vec<_>>().join(", ");
    let override_id = if e == Engine::Postgres && table.columns.iter().any(|c| c.identity == "a" && columns.contains(&c.name)) {
        " OVERRIDING SYSTEM VALUE"
    } else {
        ""
    };
    format!("INSERT INTO {} ({names}){override_id} VALUES ", qualified(e, &table.at))
}
