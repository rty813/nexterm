//! Saving grid edits: each change becomes one statement with bound parameters, all run in
//! one transaction. Every UPDATE / DELETE has to touch exactly one row, otherwise the whole
//! transaction is rolled back (the row changed or vanished meanwhile, or the key is not
//! unique after all).

use std::collections::HashMap;

use anyhow::{bail, Result};

use super::config::Engine;
use super::dialect::{self, ident, literal, placeholder};
use super::model::{RowEdit, TableRef};
use super::sql::SqlConn;
use super::value::Param;

/// The column name the grid uses for SQLite's hidden rowid.
pub const ROWID: &str = "__rowid__";

#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    pub sql: String,
    pub params: Vec<Param>,
    /// The statement with the values written in (shown before saving; never executed).
    pub preview: String,
    pub expect_one: bool,
}

struct Builder<'a> {
    engine: Engine,
    types: &'a HashMap<String, String>,
    sql: String,
    preview: String,
    params: Vec<Param>,
}

impl<'a> Builder<'a> {
    fn push(&mut self, s: &str) {
        self.sql.push_str(s);
        self.preview.push_str(s);
    }

    fn column(&mut self, name: &str) {
        let n = if name == ROWID { "rowid".to_string() } else { ident(self.engine, name) };
        self.push(&n);
    }

    fn value(&mut self, column: &str, p: Param) {
        let t = self.types.get(column).map(String::as_str).unwrap_or("");
        self.params.push(p.clone());
        self.sql.push_str(&placeholder(self.engine, self.params.len(), t));
        self.preview.push_str(&literal(self.engine, &p));
    }

    fn where_key(&mut self, key: &serde_json::Map<String, serde_json::Value>) -> Result<()> {
        if key.is_empty() {
            bail!("缺少行的主键，不能修改");
        }
        self.push(" WHERE ");
        for (i, (col, v)) in key.iter().enumerate() {
            if i > 0 {
                self.push(" AND ");
            }
            self.column(col);
            match Param::from_cell(v).map_err(anyhow::Error::msg)? {
                Param::Null => self.push(" IS NULL"),
                p => {
                    self.push(" = ");
                    self.value(col, p);
                }
            }
        }
        Ok(())
    }

    fn done(self, expect_one: bool) -> Planned {
        Planned { sql: self.sql, params: self.params, preview: self.preview, expect_one }
    }
}

/// The statements for `edits`. `types`: column → declared type (PostgreSQL casts parameters).
pub fn plan(engine: Engine, table: &TableRef, types: &HashMap<String, String>, edits: &[RowEdit]) -> Result<Vec<Planned>> {
    let name = dialect::qualified(engine, table);
    let mut out = Vec::new();
    for edit in edits {
        let mut b = Builder { engine, types, sql: String::new(), preview: String::new(), params: Vec::new() };
        match edit {
            RowEdit::Update { key, set } => {
                if set.is_empty() {
                    continue;
                }
                b.push(&format!("UPDATE {name} SET "));
                for (i, (col, v)) in set.iter().enumerate() {
                    if col == ROWID {
                        bail!("不能修改 rowid");
                    }
                    if i > 0 {
                        b.push(", ");
                    }
                    b.column(col);
                    b.push(" = ");
                    b.value(col, Param::from_cell(v).map_err(anyhow::Error::msg)?);
                }
                b.where_key(key)?;
                out.push(b.done(true));
            }
            RowEdit::Insert { values } => {
                let values: Vec<(&String, &serde_json::Value)> = values.iter().filter(|(c, _)| c.as_str() != ROWID).collect();
                if values.is_empty() {
                    b.push(&match engine {
                        Engine::Mysql => format!("INSERT INTO {name} () VALUES ()"),
                        _ => format!("INSERT INTO {name} DEFAULT VALUES"),
                    });
                } else {
                    b.push(&format!("INSERT INTO {name} ("));
                    for (i, (col, _)) in values.iter().enumerate() {
                        if i > 0 {
                            b.push(", ");
                        }
                        b.column(col);
                    }
                    b.push(") VALUES (");
                    for (i, (col, v)) in values.iter().enumerate() {
                        if i > 0 {
                            b.push(", ");
                        }
                        b.value(col, Param::from_cell(v).map_err(anyhow::Error::msg)?);
                    }
                    b.push(")");
                }
                out.push(b.done(false));
            }
            RowEdit::Delete { key } => {
                b.push(&format!("DELETE FROM {name}"));
                b.where_key(key)?;
                out.push(b.done(true));
            }
        }
    }
    Ok(out)
}

/// Run planned statements in one transaction. Returns the rows changed.
pub async fn apply(conn: &mut SqlConn, engine: Engine, planned: &[Planned]) -> Result<u64> {
    conn.run(dialect::begin(engine), 0).await?;
    let mut total = 0;
    for (i, p) in planned.iter().enumerate() {
        let result = conn.exec(&p.sql, p.params.clone()).await;
        let failure = match result {
            Ok(n) if p.expect_one && n != 1 => Some(format!("第 {} 条修改影响了 {n} 行（应为 1 行），所有修改已撤销。数据可能已被别人修改，请刷新后重试", i + 1)),
            Ok(n) => {
                total += n;
                None
            }
            Err(e) => Some(format!("第 {} 条修改失败，所有修改已撤销：{e:#}", i + 1)),
        };
        if let Some(msg) = failure {
            let _ = conn.run(dialect::rollback(engine), 0).await;
            bail!(msg);
        }
    }
    if let Err(e) = conn.run(dialect::commit(engine), 0).await {
        let _ = conn.run(dialect::rollback(engine), 0).await;
        return Err(e);
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn plans_statements_with_parameters() {
        let t = TableRef { database: "d".into(), schema: "s".into(), name: "t".into(), kind: String::new() };
        let types: HashMap<String, String> = [("id".to_string(), "integer".to_string()), ("name".to_string(), "text".to_string())].into();
        let edits = vec![
            RowEdit::Update { key: map(json!({"id": 1})), set: map(json!({"name": "O'Brien"})) },
            RowEdit::Insert { values: map(json!({"id": 2, "name": null})) },
            RowEdit::Delete { key: map(json!({"id": 3, "name": null})) },
            RowEdit::Update { key: map(json!({"id": 4})), set: map(json!({})) },
        ];
        let p = plan(Engine::Postgres, &t, &types, &edits).unwrap();
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].sql, "UPDATE \"s\".\"t\" SET \"name\" = $1::text::text WHERE \"id\" = $2::text::integer");
        assert_eq!(p[0].preview, "UPDATE \"s\".\"t\" SET \"name\" = 'O''Brien' WHERE \"id\" = 1");
        assert_eq!(p[0].params, vec![Param::Text("O'Brien".into()), Param::Int(1)]);
        assert!(p[0].expect_one && !p[1].expect_one);
        assert_eq!(p[2].sql, "DELETE FROM \"s\".\"t\" WHERE \"id\" = $1::text::integer AND \"name\" IS NULL");

        let p = plan(Engine::Sqlite, &t, &types, &[RowEdit::Delete { key: map(json!({"__rowid__": 7})) }]).unwrap();
        assert_eq!(p[0].sql, "DELETE FROM \"d\".\"t\" WHERE rowid = ?1");
        let p = plan(Engine::Mysql, &t, &types, &[RowEdit::Insert { values: map(json!({})) }]).unwrap();
        assert_eq!(p[0].sql, "INSERT INTO `d`.`t` () VALUES ()");
        assert!(plan(Engine::Mysql, &t, &types, &[RowEdit::Delete { key: map(json!({})) }]).is_err());
    }

    #[tokio::test]
    async fn applies_in_one_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let o = crate::db::sqlite::tests::opts(&dir.path().join("e.db"), true);
        let mut conn = SqlConn::Sqlite(crate::db::sqlite::open(&o).await.unwrap());
        conn.run("create table t (id integer primary key, name text)", 0).await.unwrap();
        conn.run("insert into t values (1, 'a'), (2, 'b')", 0).await.unwrap();
        let t = TableRef { database: "main".into(), schema: String::new(), name: "t".into(), kind: String::new() };
        let types = HashMap::new();
        let ok = plan(Engine::Sqlite, &t, &types, &[
            RowEdit::Update { key: map(json!({"id": 1})), set: map(json!({"name": "x"})) },
            RowEdit::Insert { values: map(json!({"id": 3, "name": "c"})) },
        ])
        .unwrap();
        assert_eq!(apply(&mut conn, Engine::Sqlite, &ok).await.unwrap(), 2);
        // The second change matches no row: the first one is undone too.
        let bad = plan(Engine::Sqlite, &t, &types, &[
            RowEdit::Update { key: map(json!({"id": 2})), set: map(json!({"name": "y"})) },
            RowEdit::Delete { key: map(json!({"id": 99})) },
        ])
        .unwrap();
        assert!(apply(&mut conn, Engine::Sqlite, &bad).await.is_err());
        let rows = conn.query("select name from t order by id").await.unwrap();
        assert_eq!(rows.texts(0), vec!["x", "b", "c"]);
    }
}
