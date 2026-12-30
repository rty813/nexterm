//! One connection to a SQL engine, and the catalog (tree, table structure) on top of it.

use std::sync::Arc;

use anyhow::{bail, Result};
use futures_util::future::BoxFuture;

use super::clickhouse;
use super::config::Engine;
use super::dialect;
use super::model::{flag, text, ColumnInfo, IndexInfo, ResultSet, TableInfo, TableRef, TreeNode};
use super::mssql;
use super::mysql;
use super::postgres;
use super::sqlite;
use super::value::Param;
use super::Ctx;

pub enum SqlConn {
    Sqlite(sqlite::Conn),
    Mysql(mysql::Conn),
    Postgres(postgres::Conn),
    Mssql(mssql::Conn),
    Clickhouse(clickhouse::Conn),
}

/// How to stop what a connection is running, from outside it.
pub enum Cancel {
    /// Only by dropping the connection.
    None,
    Sqlite(Arc<rusqlite::InterruptHandle>),
    Mysql(u32),
    Postgres(tokio_postgres::CancelToken),
    Clickhouse(clickhouse::Conn),
}

impl SqlConn {
    /// Open a connection to `database` (empty: the session's default).
    pub fn open<'a>(ctx: &'a Ctx, database: &'a str) -> BoxFuture<'a, Result<Self>> {
        Box::pin(Self::open_inner(ctx, database))
    }

    async fn open_inner(ctx: &Ctx, database: &str) -> Result<Self> {
        let o = &ctx.opts;
        Ok(match o.engine {
            Engine::Sqlite => SqlConn::Sqlite(sqlite::open(o).await?),
            Engine::Mysql => SqlConn::Mysql(mysql::open(o, ctx.forward.as_ref().map(|l| l.port), database).await?),
            Engine::Postgres => SqlConn::Postgres(postgres::open(o, &ctx.dialer, database).await?),
            Engine::Sqlserver => SqlConn::Mssql(mssql::open(o, &ctx.dialer, database).await?),
            Engine::Clickhouse => SqlConn::Clickhouse(clickhouse::open(o, ctx.shim.as_ref(), database)?),
            Engine::Redis | Engine::Mongodb => bail!("not a SQL engine"),
        })
    }

    pub fn cancel_handle(&self) -> Cancel {
        match self {
            SqlConn::Sqlite(c) => Cancel::Sqlite(Arc::clone(&c.interrupt)),
            SqlConn::Mysql(c) => Cancel::Mysql(c.id()),
            SqlConn::Postgres(c) => Cancel::Postgres(c.client.cancel_token()),
            SqlConn::Mssql(_) => Cancel::None,
            SqlConn::Clickhouse(c) => Cancel::Clickhouse(c.clone()),
        }
    }

    /// Run one statement; at most `max_rows` rows of each result are kept.
    pub fn run<'a>(&'a mut self, sql: &'a str, max_rows: usize) -> BoxFuture<'a, Result<Vec<ResultSet>>> {
        Box::pin(self.run_inner(sql, max_rows))
    }

    async fn run_inner(&mut self, sql: &str, max_rows: usize) -> Result<Vec<ResultSet>> {
        match self {
            SqlConn::Sqlite(c) => c.run(sql, max_rows).await,
            SqlConn::Mysql(c) => c.run(sql, max_rows).await,
            SqlConn::Postgres(c) => c.run(sql, max_rows).await,
            SqlConn::Mssql(c) => c.run(sql, max_rows).await,
            SqlConn::Clickhouse(c) => c.run(sql, max_rows).await,
        }
    }

    /// The first result of a statement.
    pub async fn query(&mut self, sql: &str) -> Result<ResultSet> {
        self.query_limited(sql, 100_000).await
    }

    pub async fn query_limited(&mut self, sql: &str, max_rows: usize) -> Result<ResultSet> {
        Ok(self.run(sql, max_rows).await?.into_iter().find(|r| !r.columns.is_empty()).unwrap_or_default())
    }

    /// A statement with parameters (`dialect::placeholder`); the affected rows.
    pub fn exec<'a>(&'a mut self, sql: &'a str, params: Vec<Param>) -> BoxFuture<'a, Result<u64>> {
        Box::pin(self.exec_inner(sql, params))
    }

    async fn exec_inner(&mut self, sql: &str, params: Vec<Param>) -> Result<u64> {
        match self {
            SqlConn::Sqlite(c) => c.exec(sql, params).await,
            SqlConn::Mysql(c) => c.exec(sql, params).await,
            SqlConn::Postgres(c) => c.exec(sql, params).await,
            SqlConn::Mssql(c) => c.exec(sql, params).await,
            SqlConn::Clickhouse(_) => bail!("ClickHouse 不支持带参数的修改"),
        }
    }

    /// Whether the connection still works (after it sat idle).
    pub fn ping(&mut self) -> BoxFuture<'_, bool> {
        Box::pin(self.ping_inner())
    }

    async fn ping_inner(&mut self) -> bool {
        match self {
            SqlConn::Sqlite(_) => true,
            SqlConn::Mysql(c) => c.ping().await,
            SqlConn::Postgres(c) => c.ping().await,
            SqlConn::Mssql(c) => c.ping().await,
            SqlConn::Clickhouse(c) => c.ping().await,
        }
    }

    /// Point the connection at another database, where one connection can.
    pub async fn use_database(&mut self, engine: Engine, db: &str) -> Result<()> {
        if let SqlConn::Clickhouse(c) = self {
            c.database = db.to_string();
            return Ok(());
        }
        if let Some(sql) = dialect::use_database(engine, db) {
            self.run(&sql, 0).await?;
        }
        Ok(())
    }
}

/// Children of a tree node: `path` is [] (databases), [db] or [db, schema].
pub async fn tree(conn: &mut SqlConn, engine: Engine, path: &[String]) -> Result<Vec<TreeNode>> {
    let schemas = matches!(engine, Engine::Postgres | Engine::Sqlserver);
    match path {
        [] => {
            let set = conn.query(dialect::list_databases(engine)).await?;
            Ok(set.texts(0).into_iter().map(|n| TreeNode::new(n, "database", false)).collect())
        }
        [db] if schemas => {
            let set = conn.query(&dialect::list_schemas(engine, db)).await?;
            Ok(set.texts(0).into_iter().map(|n| TreeNode::new(n, "schema", false)).collect())
        }
        [db] => tables(conn, engine, db, "").await,
        [db, schema] if schemas => tables(conn, engine, db, schema).await,
        _ => Ok(Vec::new()),
    }
}

async fn tables(conn: &mut SqlConn, engine: Engine, db: &str, schema: &str) -> Result<Vec<TreeNode>> {
    let set = conn.query(&dialect::list_tables(engine, db, schema)).await?;
    Ok(set
        .rows
        .iter()
        .map(|r| {
            let kind = if text(r.get(1)) == "view" { "view" } else { "table" };
            let mut node = TreeNode::new(text(r.first()), kind, true);
            node.detail = Some(text(r.get(2))).filter(|d| !d.is_empty());
            node
        })
        .collect())
}

pub async fn table_info(conn: &mut SqlConn, engine: Engine, variant: &str, t: &TableRef) -> Result<TableInfo> {
    let cols = conn.query(&dialect::list_columns(engine, t)).await?;
    if cols.rows.is_empty() {
        bail!("找不到表 {}", t.name);
    }
    let mut columns: Vec<ColumnInfo> = cols
        .rows
        .iter()
        .map(|r| ColumnInfo {
            name: text(r.first()),
            db_type: text(r.get(1)),
            nullable: flag(r.get(2)),
            default: Some(text(r.get(3))).filter(|d| !d.is_empty()),
            key: flag(r.get(4)),
            auto: flag(r.get(5)),
            comment: Some(text(r.get(6))).filter(|d| !d.is_empty()),
        })
        .collect();
    if let Some(sql) = dialect::list_generated(engine, t) {
        if let Ok(set) = conn.query(&sql).await {
            let names = set.texts(0);
            for c in columns.iter_mut().filter(|c| names.contains(&c.name)) {
                c.auto = true;
            }
        }
    }
    let mut indexes: Vec<IndexInfo> = Vec::new();
    let sql = dialect::list_indexes(engine, t);
    if !sql.is_empty() {
        if let Ok(set) = conn.query(&sql).await {
            for r in &set.rows {
                let name = text(r.first());
                match indexes.last_mut().filter(|i| i.name == name) {
                    Some(i) => i.columns.push(text(r.get(3))),
                    None => indexes.push(IndexInfo { name, unique: flag(r.get(1)), primary: flag(r.get(2)), columns: vec![text(r.get(3))] }),
                }
            }
        }
    }
    let ddl = match dialect::ddl(engine, t) {
        Some(sql) => conn.query(&sql).await.ok().and_then(|set| {
            let i = if matches!(engine, Engine::Mysql | Engine::Clickhouse) && set.columns.len() > 1 { 1 } else { 0 };
            set.rows.first().map(|r| text(r.get(i))).filter(|s| !s.is_empty())
        }),
        None => None,
    };
    let looks_like_view = ddl.as_deref().is_some_and(|d| {
        let d = d.trim_start().to_ascii_uppercase();
        !d.starts_with("CREATE TABLE") && d.split_whitespace().take(6).any(|w| w == "VIEW")
    });
    let kind = match t.kind.as_str() {
        "view" | "table" => t.kind.clone(),
        _ if looks_like_view => "view".into(),
        _ => "table".into(),
    };
    let mut info = TableInfo { kind, columns, indexes, ddl, ..Default::default() };
    pick_row_key(&mut info, engine, variant);
    Ok(info)
}

/// The columns that identify a row, or why there are none.
pub fn pick_row_key(info: &mut TableInfo, engine: Engine, variant: &str) {
    if !engine.editable(variant) {
        info.read_only_reason = Some("engine".into());
        return;
    }
    if info.kind == "view" {
        info.read_only_reason = Some("view".into());
        return;
    }
    let pk: Vec<String> = info.columns.iter().filter(|c| c.key).map(|c| c.name.clone()).collect();
    let pk = match info.indexes.iter().find(|i| i.primary) {
        Some(i) if !i.columns.is_empty() && i.columns.iter().all(|c| pk.contains(c)) && i.columns.len() == pk.len() => i.columns.clone(),
        _ => pk,
    };
    if !pk.is_empty() {
        info.row_key = pk;
        return;
    }
    let not_null = |c: &String| info.columns.iter().any(|col| &col.name == c && !col.nullable);
    if let Some(i) = info.indexes.iter().find(|i| i.unique && !i.columns.is_empty() && i.columns.iter().all(not_null)) {
        info.row_key = i.columns.clone();
        return;
    }
    let without_rowid = info.ddl.as_deref().is_some_and(|d| d.to_ascii_uppercase().contains("WITHOUT ROWID"));
    if engine == Engine::Sqlite && !without_rowid {
        info.row_key = vec!["__rowid__".into()];
        info.rowid = true;
        return;
    }
    info.read_only_reason = Some("noKey".into());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, key: bool, nullable: bool) -> ColumnInfo {
        ColumnInfo { name: name.into(), key, nullable, ..Default::default() }
    }

    #[test]
    fn row_keys() {
        let mut t = TableInfo { kind: "table".into(), columns: vec![col("a", false, false), col("b", true, false)], ..Default::default() };
        pick_row_key(&mut t, Engine::Mysql, "");
        assert_eq!(t.row_key, vec!["b"]);
        let mut t = TableInfo {
            kind: "table".into(),
            columns: vec![col("a", false, false), col("b", false, true)],
            indexes: vec![
                IndexInfo { name: "u1".into(), columns: vec!["b".into()], unique: true, primary: false },
                IndexInfo { name: "u2".into(), columns: vec!["a".into()], unique: true, primary: false },
            ],
            ..Default::default()
        };
        pick_row_key(&mut t, Engine::Postgres, "");
        assert_eq!(t.row_key, vec!["a"]);
        let mut t = TableInfo { kind: "table".into(), columns: vec![col("a", false, true)], ..Default::default() };
        pick_row_key(&mut t, Engine::Sqlite, "");
        assert!(t.rowid);
        let mut t = TableInfo { kind: "table".into(), columns: vec![col("a", false, true)], ..Default::default() };
        pick_row_key(&mut t, Engine::Postgres, "");
        assert_eq!(t.read_only_reason.as_deref(), Some("noKey"));
        let mut t = TableInfo { kind: "table".into(), columns: vec![col("a", true, false)], ..Default::default() };
        pick_row_key(&mut t, Engine::Clickhouse, "");
        assert!(t.row_key.is_empty());
    }
}
