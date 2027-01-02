//! Foreign keys between ordinary tables. References local to a source
//! namespace follow the destination namespace. External names stay explicit.
use super::{catalog, dialect::string, ident, qualified, text, Engine, SqlConn, Table, TableRef};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct ForeignKey {
    pub name: String,
    fields: Vec<String>,
    /// Nonempty for references into another schema (database in MySQL).
    namespace: String,
    pub parent: String,
    referenced: Vec<String>,
    update: String,
    delete: String,
    attrs: String,
}

impl ForeignKey {
    pub fn report(&self) -> Vec<String> {
        let parent = if self.local() { self.parent.clone() } else { format!("{}.{}", self.namespace, self.parent) };
        vec![
            format!("{} ({})", self.name, self.fields.join(", ")),
            format!("{parent} ({})", self.referenced.join(", ")),
            self.update.clone(),
            self.delete.clone(),
        ]
    }

    pub fn local(&self) -> bool {
        self.namespace.is_empty()
    }

    pub fn uses(&self, column: &str) -> bool {
        self.fields.iter().any(|f| f == column)
    }

    pub fn definition(&self, e: Engine, destination: &TableRef) -> String {
        self.definition_to(e, destination, &self.parent)
    }

    /// `definition`, with the referenced table under another name.
    pub fn definition_to(&self, e: Engine, destination: &TableRef, parent: &str) -> String {
        let mut target = destination.clone();
        parent.clone_into(&mut target.name);
        if !self.local() {
            if e == Engine::Mysql {
                target.database.clone_from(&self.namespace);
            } else {
                target.schema.clone_from(&self.namespace);
            }
        }
        let list = |cols: &[String]| cols.iter().map(|n| ident(e, n)).collect::<Vec<_>>().join(", ");
        let refs = if self.referenced.iter().any(String::is_empty) { String::new() } else { format!(" ({})", list(&self.referenced)) };
        // SQL Server foreign keys must use a two-part name. SQLite permits
        // only a local table name in a REFERENCES clause.
        if matches!(e, Engine::Sqlserver | Engine::Sqlite) {
            target.database.clear();
        }
        let mut sql = format!("FOREIGN KEY ({}) REFERENCES {}{refs}", list(&self.fields), qualified(e, &target));
        if self.attrs.contains("MATCH FULL") {
            sql.push_str(" MATCH FULL");
        }
        sql.push_str(&format!(" ON DELETE {} ON UPDATE {}", self.delete, self.update));
        if self.attrs.contains("DEFERRABLE") {
            sql.push_str(" DEFERRABLE");
        }
        if self.attrs.contains("INITIALLY DEFERRED") {
            sql.push_str(" INITIALLY DEFERRED");
        }
        if self.attrs.contains("NOT VALID") {
            sql.push_str(" NOT VALID");
        }
        sql
    }
}

fn action(s: String) -> Result<String> {
    let rule = match s.as_str() {
        "a" | "NO ACTION" | "NO_ACTION" => "NO ACTION",
        "c" | "CASCADE" => "CASCADE",
        "r" | "RESTRICT" => "RESTRICT",
        "n" | "SET NULL" | "SET_NULL" => "SET NULL",
        "d" | "SET DEFAULT" | "SET_DEFAULT" => "SET DEFAULT",
        _ => anyhow::bail!("tools:catalog"),
    };
    Ok(rule.into())
}

pub(super) async fn read(db: &mut SqlConn, e: Engine, t: &TableRef) -> Result<Vec<ForeignKey>> {
    let d = string(e, &t.database);
    let schema = string(e, &t.schema);
    let table = string(e, &t.name);
    let sql = match e {
        Engine::Sqlite => format!(
            "SELECT id, \"from\", '', \"table\", \"to\", on_update, on_delete, '' \
             FROM pragma_foreign_key_list({table},{d}) ORDER BY id,seq"
        ),
        Engine::Mysql => format!(
            "SELECT k.CONSTRAINT_NAME,k.COLUMN_NAME,k.REFERENCED_TABLE_SCHEMA,k.REFERENCED_TABLE_NAME,k.REFERENCED_COLUMN_NAME, \
             r.UPDATE_RULE,r.DELETE_RULE,'' FROM information_schema.KEY_COLUMN_USAGE k \
             JOIN information_schema.REFERENTIAL_CONSTRAINTS r ON r.CONSTRAINT_SCHEMA=k.CONSTRAINT_SCHEMA \
             AND r.CONSTRAINT_NAME=k.CONSTRAINT_NAME AND r.TABLE_NAME=k.TABLE_NAME \
             WHERE k.TABLE_SCHEMA={d} AND k.TABLE_NAME={table} AND k.REFERENCED_TABLE_NAME IS NOT NULL \
             ORDER BY k.CONSTRAINT_NAME,k.ORDINAL_POSITION"
        ),
        Engine::Postgres => format!(
            "SELECT k.conname,a.attname,m.nspname,r.relname,b.attname,k.confupdtype::text,k.confdeltype::text, \
             concat_ws(' ',CASE WHEN k.confmatchtype='f' THEN 'MATCH FULL' END,CASE WHEN k.condeferrable THEN 'DEFERRABLE' END, \
             CASE WHEN k.condeferred THEN 'INITIALLY DEFERRED' END,CASE WHEN NOT k.convalidated THEN 'NOT VALID' END), \
             to_jsonb(k)->>'confdelsetcols' \
             FROM pg_constraint k JOIN pg_class c ON c.oid=k.conrelid JOIN pg_namespace n ON n.oid=c.relnamespace \
             JOIN pg_class r ON r.oid=k.confrelid JOIN pg_namespace m ON m.oid=r.relnamespace \
             CROSS JOIN LATERAL generate_subscripts(k.conkey,1) AS pos(i) \
             JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=k.conkey[pos.i] \
             JOIN pg_attribute b ON b.attrelid=r.oid AND b.attnum=k.confkey[pos.i] \
             WHERE k.contype='f' AND n.nspname={schema} AND c.relname={table} ORDER BY k.conname,pos.i"
        ),
        Engine::Sqlserver => format!(
            "SELECT k.name,a.name,SCHEMA_NAME(r.schema_id),r.name,b.name,k.update_referential_action_desc,k.delete_referential_action_desc,'' \
             FROM sys.foreign_keys k JOIN sys.foreign_key_columns f ON f.constraint_object_id=k.object_id \
             JOIN sys.tables r ON r.object_id=f.referenced_object_id JOIN sys.columns a ON a.object_id=f.parent_object_id AND a.column_id=f.parent_column_id \
             JOIN sys.columns b ON b.object_id=f.referenced_object_id AND b.column_id=f.referenced_column_id \
             WHERE k.parent_object_id=OBJECT_ID({}) ORDER BY k.name,f.constraint_column_id",string(e,&qualified(e,t))
        ),
        _ => anyhow::bail!("tools:engine"),
    };
    let namespace = if e == Engine::Mysql { &t.database } else { &t.schema };
    let mut keys = BTreeMap::new();
    for row in catalog::query(db, &sql).await? {
        ensure!(row.get(8).is_none_or(serde_json::Value::is_null), "tools:unsupportedConstraint");
        let name = text(row.first());
        let referenced = text(row.get(2));
        let entry = keys.entry(name.clone()).or_insert(ForeignKey {
            name,
            fields: vec![],
            parent: text(row.get(3)),
            referenced: vec![],
            namespace: if referenced == *namespace { String::new() } else { referenced },
            update: action(text(row.get(5)))?,
            delete: action(text(row.get(6)))?,
            attrs: text(row.get(7)),
        });
        entry.fields.push(text(row.get(1)));
        entry.referenced.push(text(row.get(4)));
    }
    let mut keys = keys.into_values().collect::<Vec<_>>();
    if e == Engine::Sqlite {
        // SQLite numbers the constraints in reverse declaration order.
        // Match by columns so adding a constraint doesn't rename all others.
        for k in &mut keys {
            k.name = format!("{} → {}", k.fields.join(", "), k.parent);
        }
    }
    Ok(keys)
}

/// The tables whose foreign keys reference `t`, as (schema or MySQL database, name).
pub(super) async fn inbound(db: &mut SqlConn, e: Engine, t: &TableRef) -> Result<Vec<(String, String)>> {
    let d = string(e, &t.database);
    let schema = string(e, &t.schema);
    let table = string(e, &t.name);
    let sql = match e {
        Engine::Sqlite => format!(
            "SELECT DISTINCT '', m.name FROM {}.sqlite_master m JOIN pragma_foreign_key_list(m.name,{d}) f \
             WHERE m.type='table' AND f.\"table\"={table} COLLATE NOCASE",
            ident(e, &t.database)
        ),
        Engine::Mysql => format!(
            "SELECT DISTINCT TABLE_SCHEMA,TABLE_NAME FROM information_schema.KEY_COLUMN_USAGE \
             WHERE REFERENCED_TABLE_SCHEMA={d} AND REFERENCED_TABLE_NAME={table}"
        ),
        Engine::Postgres => format!(
            "SELECT DISTINCT n.nspname,c.relname FROM pg_constraint k JOIN pg_class c ON c.oid=k.conrelid \
             JOIN pg_namespace n ON n.oid=c.relnamespace JOIN pg_class r ON r.oid=k.confrelid JOIN pg_namespace m ON m.oid=r.relnamespace \
             WHERE k.contype='f' AND m.nspname={schema} AND r.relname={table}"
        ),
        Engine::Sqlserver => format!(
            "SELECT DISTINCT SCHEMA_NAME(c.schema_id),c.name FROM sys.foreign_keys k JOIN sys.tables c ON c.object_id=k.parent_object_id \
             WHERE k.referenced_object_id=OBJECT_ID({})",
            string(e, &qualified(e, t))
        ),
        _ => anyhow::bail!("tools:engine"),
    };
    Ok(catalog::query(db, &sql).await?.iter().map(|r| (text(r.first()), text(r.get(1)))).collect())
}

/// Stable parent-before-child order. Cycles between selected tables require
/// a separate migration plan. Never disable integrity checks to force them.
pub(super) fn ordered(tables: Vec<Table>) -> Result<Vec<Table>> {
    let mut waiting = HashMap::<String, Vec<usize>>::new();
    let mut counts = vec![0usize; tables.len()];
    let mut available = std::collections::VecDeque::new();
    let all = tables.iter().map(|t| t.at.name.as_str()).collect::<std::collections::HashSet<_>>();
    for (i, t) in tables.iter().enumerate() {
        for parent in t.parents().filter(|p| *p != t.at.name && all.contains(*p)) {
            counts[i] += 1;
            waiting.entry(parent.to_owned()).or_default().push(i);
        }
        if counts[i] == 0 {
            available.push_back(i);
        }
    }
    let mut tables = tables.into_iter().map(Some).collect::<Vec<_>>();
    let mut out = vec![];
    while let Some(i) = available.pop_front() {
        let table = tables[i].take().context("tools:catalog")?;
        for child in waiting.remove(&table.at.name).unwrap_or_default() {
            counts[child] -= 1;
            if counts[child] == 0 {
                available.push_back(child);
            }
        }
        out.push(table);
    }
    ensure!(out.len() == tables.len(), "tools:cycle");
    Ok(out)
}
