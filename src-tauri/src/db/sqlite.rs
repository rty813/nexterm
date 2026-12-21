//! SQLite (bundled, through rusqlite). Calls run on the blocking pool.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, InterruptHandle, OpenFlags};

use super::config::Opts;
use super::model::{ColKind, Column, ResultSet};
use super::value::{self, Param};

pub struct Conn {
    db: Arc<Mutex<Connection>>,
    pub interrupt: Arc<InterruptHandle>,
}

pub async fn open(opts: &Opts) -> Result<Conn> {
    let file = opts.file.clone();
    let read_only = opts.read_only;
    let create = opts.opt_bool("create").unwrap_or(false);
    tokio::task::spawn_blocking(move || {
        let path = Path::new(&file);
        if !path.exists() && (read_only || !create) {
            bail!("数据库文件不存在：{file}");
        }
        let flags = if read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX
        };
        let conn = Connection::open_with_flags(path, flags).with_context(|| format!("无法打开 {file}"))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let interrupt = Arc::new(conn.get_interrupt_handle());
        Ok(Conn { db: Arc::new(Mutex::new(conn)), interrupt })
    })
    .await?
}

fn kind_of(decl: &str) -> ColKind {
    let d = decl.to_ascii_uppercase();
    if d.contains("INT") || d.contains("REAL") || d.contains("FLOA") || d.contains("DOUB") || d.contains("NUM") || d.contains("DEC") {
        ColKind::Number
    } else if d.contains("BLOB") {
        ColKind::Binary
    } else if d.contains("BOOL") {
        ColKind::Bool
    } else if d.contains("DATE") || d.contains("TIME") {
        ColKind::Time
    } else if d.contains("JSON") {
        ColKind::Json
    } else if d.is_empty() {
        ColKind::Other
    } else {
        ColKind::Text
    }
}

fn cell(v: ValueRef<'_>) -> serde_json::Value {
    match v {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => value::int(i),
        ValueRef::Real(f) => value::float(f),
        ValueRef::Text(t) => value::text_bytes(t),
        ValueRef::Blob(b) => value::bytes(b),
    }
}

fn to_sql(p: Param) -> rusqlite::types::Value {
    use rusqlite::types::Value as V;
    match p {
        Param::Null => V::Null,
        Param::Bool(b) => V::Integer(b as i64),
        Param::Int(i) => V::Integer(i),
        Param::Float(f) => V::Real(f),
        Param::Text(s) => V::Text(s),
        Param::Bytes(b) => V::Blob(b),
    }
}

impl Conn {
    pub(super) async fn with<T: Send + 'static>(&self, f: impl FnOnce(&Connection) -> Result<T> + Send + 'static) -> Result<T> {
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || {
            let conn = db.lock().unwrap_or_else(|e| e.into_inner());
            f(&conn)
        })
        .await?
    }

    pub async fn run(&mut self, sql: &str, max_rows: usize) -> Result<Vec<ResultSet>> {
        let sql = sql.to_string();
        self.with(move |conn| {
            let mut stmt = conn.prepare(&sql)?;
            if stmt.column_count() == 0 {
                stmt.raw_execute()?;
                return Ok(vec![ResultSet::affected(conn.changes())]);
            }
            let columns: Vec<Column> = stmt
                .columns()
                .map(|c| {
                    let decl = c.decl_type().unwrap_or("").to_string();
                    Column::new(c.name(), decl.clone(), kind_of(&decl))
                })
                .collect();
            let n = columns.len();
            let mut set = ResultSet { columns, ..Default::default() };
            let mut rows = stmt.raw_query();
            while let Some(row) = rows.next()? {
                if set.rows.len() >= max_rows {
                    set.truncated = true;
                    break;
                }
                set.rows.push((0..n).map(|i| row.get_ref(i).map(cell)).collect::<Result<_, _>>()?);
            }
            Ok(vec![set])
        })
        .await
    }

    pub async fn exec(&mut self, sql: &str, params: Vec<Param>) -> Result<u64> {
        let sql = sql.to_string();
        self.with(move |conn| {
            let mut stmt = conn.prepare(&sql)?;
            let n = stmt.execute(rusqlite::params_from_iter(params.into_iter().map(to_sql)))?;
            Ok(n as u64)
        })
        .await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::config::Engine;
    use crate::models::{DbConfig, ProtocolType, SessionConfig};

    pub(crate) fn opts(file: &Path, create: bool) -> Opts {
        Opts::from_session(&SessionConfig {
            protocol: ProtocolType::Database,
            db: Some(DbConfig {
                engine: "sqlite".into(),
                file: file.display().to_string(),
                options: Some(serde_json::json!({"create": create})),
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap()
    }

    #[tokio::test]
    async fn runs_statements_and_reads_cells() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t.db");
        assert!(open(&opts(&file, false)).await.is_err());
        let mut c = open(&opts(&file, true)).await.unwrap();
        assert_eq!(opts(&file, true).engine, Engine::Sqlite);
        c.run("create table t (id integer primary key, name text, data blob, big integer)", 10).await.unwrap();
        let n = c
            .exec("insert into t (name, data, big) values (?1, ?2, ?3)", vec![Param::Text("é".into()), Param::Bytes(vec![1]), Param::Int(i64::MAX)])
            .await
            .unwrap();
        assert_eq!(n, 1);
        c.run("insert into t (name) values ('b'), ('c')", 10).await.unwrap();
        let sets = c.run("select * from t order by id", 2).await.unwrap();
        assert_eq!(sets[0].columns[0].kind, ColKind::Number);
        assert_eq!(sets[0].rows.len(), 2);
        assert!(sets[0].truncated);
        assert_eq!(sets[0].rows[0][1], serde_json::json!("é"));
        assert_eq!(sets[0].rows[0][2], serde_json::json!({"$bin": "01", "len": 1}));
        assert_eq!(sets[0].rows[0][3], serde_json::json!(i64::MAX.to_string()));
        let upd = c.run("update t set name = 'x' where id > 1", 10).await.unwrap();
        assert_eq!(upd[0].affected, Some(2));

        // Values for the filter editor: distinct, not NULL, `%` / `_` searched literally.
        c.run("insert into t (name) values ('50%_off'), ('50 off'), ('x'), (NULL)", 10).await.unwrap();
        let t = crate::db::model::TableRef { database: "main".into(), schema: String::new(), name: "t".into(), kind: String::new() };
        let all = c.run(&crate::db::dialect::distinct(Engine::Sqlite, &t, "name", "", 100), 100).await.unwrap();
        assert_eq!(all[0].texts(0), vec!["50 off", "50%_off", "x", "é"]);
        let hit = c.run(&crate::db::dialect::distinct(Engine::Sqlite, &t, "name", "0%_", 100), 100).await.unwrap();
        assert_eq!(hit[0].texts(0), vec!["50%_off"]);
    }
}
