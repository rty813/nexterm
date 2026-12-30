//! Metadata for comparing and reproducing ordinary tables. The grid's metadata
//! is intentionally best effort. Here an incomplete index or a truncated
//! definition must never be interpreted as a missing object.

use std::collections::BTreeMap;

use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::Value;

use super::{
    dialect::{self, string},
    ident, qualified, text, Engine, SqlConn, TableRef,
};
use crate::db::model::flag;
use crate::db::sqltext::{Lexer, Tok};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Column {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub identity: String,
    pub generated: String,
    pub comment: String,
    /// Native single-column definition (without its name), when available.
    pub definition: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Index {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    /// Constraint-owned indexes can't just be dropped with DROP INDEX.
    pub constraint: bool,
    pub partial: bool,
    /// SQL after the table name, including sort, prefix, expression and predicate.
    pub suffix: String,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Table {
    pub at: TableRef,
    pub comment: String,
    pub columns: Vec<Column>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<super::relations::ForeignKey>,
    pub checks: BTreeMap<String, String>,
    pub native: Option<String>,
    pub storage: String,
}

impl Table {
    pub fn parents(&self) -> impl Iterator<Item = &str> {
        self.foreign_keys.iter().filter(|k| k.local()).map(|k| k.parent.as_str())
    }

    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }

    pub fn keys(&self) -> Vec<Vec<String>> {
        self.indexes
            .iter()
            .filter(|i| {
                i.unique
                    && !i.partial
                    && !i.columns.is_empty()
                    && i.columns.iter().all(|c| !c.is_empty() && self.column(c).is_some_and(|c| i.primary || !c.nullable))
            })
            .map(|i| i.columns.clone())
            .collect()
    }

    pub fn transactional(&self, e: Engine) -> Result<()> {
        if e == Engine::Mysql {
            ensure!(self.storage.eq_ignore_ascii_case("innodb"), "tools:nonTransactional · {}", self.storage);
        }
        Ok(())
    }
}

pub(super) fn complete(row: &[Value]) -> Result<()> {
    ensure!(!row.iter().any(|v| v.get("cut").and_then(Value::as_bool) == Some(true)), "tools:catalog");
    Ok(())
}

pub(super) async fn query(db: &mut SqlConn, sql: &str) -> Result<Vec<Vec<Value>>> {
    let set = db.query(sql).await?;
    ensure!(!set.truncated, "tools:catalog");
    for row in &set.rows {
        complete(row)?;
    }
    Ok(set.rows)
}

fn field(row: &[Value], n: usize) -> Option<String> {
    row.get(n).filter(|v| !v.is_null()).map(|v| text(Some(v)))
}

/// Find the outer column list without mistaking parentheses/commas in
/// identifiers, strings, functions, DECIMAL(p,s), enum definitions, etc.
pub(super) fn body(e: Engine, sql: &str) -> Result<(&str, Vec<&str>)> {
    let (first, entries, _) = parts(e, sql)?;
    Ok((first, entries))
}

/// `body`, and what follows the closing parenthesis.
pub(super) fn parts(e: Engine, sql: &str) -> Result<(&str, Vec<&str>, &str)> {
    let mut lex = Lexer::new(sql, e);
    let mut depth = 0usize;
    let mut first = 0;
    let mut start = 0;
    let mut entries = Vec::new();
    while let Some((tok, i, end)) = lex.next() {
        match tok {
            Tok::Punct(b'(') => {
                if depth == 0 {
                    first = i;
                    start = end;
                }
                depth += 1;
            }
            Tok::Punct(b')') if depth == 1 => {
                entries.push(sql[start..i].trim());
                return Ok((&sql[first..], entries, sql[end..].trim()));
            }
            Tok::Punct(b')') if depth > 1 => depth -= 1,
            Tok::Punct(b',') if depth == 1 => {
                entries.push(sql[start..i].trim());
                start = end;
            }
            _ => {}
        }
    }
    bail!("tools:catalog")
}

pub(super) fn column_definition<'a>(e: Engine, entry: &'a str, name: &str) -> Option<&'a str> {
    let mut lex = Lexer::new(entry, e);
    while let Some((tok, a, b)) = lex.next() {
        if matches!(tok, Tok::Space | Tok::Comment) {
            continue;
        }
        let word = &entry[a..b];
        let quoted = ident(e, name);
        if word == name
            || word == quoted
            || (e == Engine::Sqlite && (word == format!("[{name}]") || word == ident(Engine::Mysql, name) || word == string(e, name)))
        {
            return Some(entry[b..].trim());
        }
        break;
    }
    None
}

fn column_sql(e: Engine, t: &TableRef) -> String {
    let db = string(e, &t.database);
    let name = string(e, &t.name);
    let schema = string(e, &t.schema);
    match e {
        Engine::Sqlite => format!(
            "SELECT name,type,\"notnull\"=0,dflt_value,pk,0,NULL,hidden FROM pragma_table_xinfo({name},{db}) ORDER BY cid"
        ),
        Engine::Mysql => format!(
            "SELECT COLUMN_NAME,COLUMN_TYPE,IS_NULLABLE='YES',COLUMN_DEFAULT,COLUMN_KEY='PRI',EXTRA LIKE '%auto_increment%',COLUMN_COMMENT,GENERATION_EXPRESSION \
             FROM information_schema.COLUMNS WHERE TABLE_SCHEMA={db} AND TABLE_NAME={name} ORDER BY ORDINAL_POSITION"
        ),
        Engine::Postgres => format!(
            "SELECT a.attname,format_type(a.atttypid,a.atttypmod),NOT a.attnotnull,pg_get_expr(d.adbin,d.adrelid),false, \
                COALESCE(to_jsonb(a)->>'attidentity',''),col_description(c.oid,a.attnum),COALESCE(to_jsonb(a)->>'attgenerated',''), \
                pg_get_serial_sequence(quote_ident(n.nspname)||'.'||quote_ident(c.relname),a.attname) \
             FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid JOIN pg_namespace n ON n.oid=c.relnamespace \
             LEFT JOIN pg_attrdef d ON d.adrelid=c.oid AND d.adnum=a.attnum \
             WHERE n.nspname={schema} AND c.relname={name} AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attnum"
        ),
        _ => dialect::list_columns(e, t),
    }
}

async fn indexes(db: &mut SqlConn, e: Engine, t: &TableRef, native: Option<&str>) -> Result<Vec<Index>> {
    let name = string(e, &t.name);
    let schema = string(e, &t.schema);
    let d = string(e, &t.database);
    // One row for each key part. Expressions get an empty column name and
    // partial/filtered indexes are never considered row identities.
    let sql = match e {
        Engine::Postgres => format!(
            "SELECT i.relname,x.indisunique,x.indisprimary,a.attname, \
             EXISTS(SELECT 1 FROM pg_constraint k WHERE k.conrelid=c.oid AND k.conindid=i.oid AND k.contype IN ('u','p','x')), \
             x.indpred IS NOT NULL OR NOT x.indisvalid OR NOT x.indisready, pg_get_indexdef(i.oid) \
             FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace JOIN pg_index x ON x.indrelid=c.oid JOIN pg_class i ON i.oid=x.indexrelid \
             CROSS JOIN LATERAL unnest(x.indkey) WITH ORDINALITY AS j(num,ord) LEFT JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=j.num \
             WHERE n.nspname={schema} AND c.relname={name} AND j.ord<=COALESCE((to_jsonb(x)->>'indnkeyatts')::int,x.indnatts) ORDER BY i.relname,j.ord"
        ),
        Engine::Sqlite => format!(
            "SELECT l.name,l.\"unique\",l.origin='pk',i.name,l.origin!='c',l.partial,s.sql \
             FROM pragma_index_list({name},{d}) l JOIN pragma_index_xinfo(l.name,{d}) i \
             LEFT JOIN {}.sqlite_master s ON s.type='index' AND s.name=l.name WHERE i.\"key\" ORDER BY l.name,i.seqno", ident(e,&t.database)
        ),
        Engine::Mysql => format!(
            "SELECT INDEX_NAME,NON_UNIQUE=0,INDEX_NAME='PRIMARY',COLUMN_NAME,0,SUB_PART IS NOT NULL,NULL \
             FROM information_schema.STATISTICS WHERE TABLE_SCHEMA={d} AND TABLE_NAME={name} ORDER BY INDEX_NAME,SEQ_IN_INDEX"
        ),
        Engine::Sqlserver => {
            let obj = string(e,&qualified(e,t));
            format!(
                "SELECT i.name,i.is_unique,i.is_primary_key,c.name,i.is_unique_constraint,i.has_filter,i.filter_definition,ic.is_descending_key \
                 FROM sys.indexes i JOIN sys.index_columns ic ON ic.object_id=i.object_id AND ic.index_id=i.index_id \
                 JOIN sys.columns c ON c.object_id=ic.object_id AND c.column_id=ic.column_id \
                 WHERE i.object_id=OBJECT_ID({obj}) AND ic.key_ordinal>0 AND i.is_disabled=0 ORDER BY i.name,ic.key_ordinal"
            )
        }
        _ => bail!("tools:engine"),
    };
    let mut all = BTreeMap::new();
    let mut predicates = BTreeMap::new();
    for row in query(db, &sql).await? {
        let n = text(row.first());
        let entry = all.entry(n.clone()).or_insert_with(|| Index {
            name: n,
            columns: vec![],
            unique: flag(row.get(1)),
            primary: flag(row.get(2)),
            constraint: flag(row.get(4)),
            partial: false,
            suffix: String::new(),
        });
        let column = text(row.get(3));
        entry.columns.push(column.clone());
        entry.partial |= flag(row.get(5));
        if e == Engine::Sqlserver {
            if entry.partial {
                predicates.insert(entry.name.clone(), field(&row, 6).context("tools:catalog")?);
            }
            if !entry.suffix.is_empty() {
                entry.suffix.push_str(", ");
            }
            entry.suffix.push_str(&ident(e, &column));
            if flag(row.get(7)) {
                entry.suffix.push_str(" DESC");
            }
        } else if let Some(def) = field(&row, 6) {
            entry.suffix = if e == Engine::Postgres {
                // pg_get_indexdef quotes names that need it. Only an unquoted
                // USING token introduces the access method.
                let mut lexer = Lexer::new(&def, e);
                let mut at = None;
                while let Some((tok, a, b)) = lexer.next() {
                    if tok == Tok::Word && &def[a..b] == "USING" {
                        at = Some(a);
                        break;
                    }
                }
                def[at.context("tools:catalog")?..].to_owned()
            } else {
                body(e, &def)?.0.to_owned()
            };
        }
    }
    if e == Engine::Mysql {
        let parts = body(e, native.context("tools:catalog")?)?.1;
        for ix in all.values_mut() {
            let q = ident(e, &ix.name);
            let prefixes = if ix.primary {
                vec!["PRIMARY KEY ".into()]
            } else {
                ["KEY", "UNIQUE KEY", "FULLTEXT KEY", "SPATIAL KEY"].map(|k| format!("{k} {q} ")).to_vec()
            };
            ix.suffix =
                parts.iter().find_map(|part| prefixes.iter().find_map(|p| part.strip_prefix(p))).context("tools:catalog")?.to_owned();
            if !ix.primary {
                for k in ["FULLTEXT", "SPATIAL"] {
                    if parts.iter().any(|p| p.starts_with(&format!("{k} KEY {q} "))) {
                        ix.suffix = format!("{k} {}", ix.suffix);
                    }
                }
            }
        }
    }
    for ix in all.values_mut() {
        if e == Engine::Sqlserver {
            ix.suffix = format!("({})", ix.suffix);
            if let Some(predicate) = predicates.get(&ix.name) {
                ix.suffix.push_str(&format!(" WHERE {predicate}"));
            }
        }
        if ix.suffix.is_empty() {
            ix.suffix = format!("({})", ix.columns.iter().map(|n| ident(e, n)).collect::<Vec<_>>().join(", "));
        }
    }
    Ok(all.into_values().collect())
}

pub(super) async fn read(db: &mut SqlConn, e: Engine, at: TableRef, mut comment: String) -> Result<Table> {
    let mut storage = String::new();
    let native = if matches!(e, Engine::Mysql | Engine::Sqlite) {
        let result = query(db, &dialect::ddl(e, &at).context("tools:catalog")?).await?;
        let ddl = field(result.first().context("tools:catalog")?, usize::from(e == Engine::Mysql)).context("tools:catalog")?;
        ensure!(ddl.trim_start().to_ascii_uppercase().starts_with("CREATE TABLE"), "tools:unsupportedTable");
        Some(ddl)
    } else {
        None
    };
    let mut computed = BTreeMap::new();
    let mut identity = BTreeMap::new();
    let mut scales = BTreeMap::new();
    if e == Engine::Mysql {
        let get = format!(
            "SELECT ENGINE FROM information_schema.TABLES WHERE TABLE_SCHEMA={} AND TABLE_NAME={}",
            string(e, &at.database),
            string(e, &at.name)
        );
        storage = query(db, &get).await?.first().map(|r| text(r.first())).context("tools:catalog")?;
    }
    if e == Engine::Sqlserver {
        let get = format!(
            "SELECT c.name,c.is_computed,cc.definition,c.scale,CONVERT(varchar(42),i.seed_value),CONVERT(varchar(42),i.increment_value),cc.is_persisted \
             FROM sys.columns c LEFT JOIN sys.computed_columns cc ON c.object_id=cc.object_id AND c.column_id=cc.column_id \
             LEFT JOIN sys.identity_columns i ON c.object_id=i.object_id AND c.column_id=i.column_id WHERE c.object_id=OBJECT_ID({})",
            string(e,&qualified(e,&at))
        );
        for r in query(db, &get).await? {
            let name = text(r.first());
            scales.insert(name.clone(), text(r.get(3)));
            if flag(r.get(1)) {
                let mut def = field(&r, 2).context("tools:catalog")?;
                if flag(r.get(6)) {
                    def.push_str(" PERSISTED");
                }
                computed.insert(name, def);
            } else if let (Some(seed), Some(increment)) = (field(&r, 4), field(&r, 5)) {
                ensure!(seed.parse::<i128>().is_ok() && increment.parse::<i128>().is_ok(), "tools:catalog");
                identity.insert(name, format!("IDENTITY({seed},{increment})"));
            }
        }
        let sql = format!("SELECT CAST(value AS nvarchar(4000)) FROM sys.extended_properties WHERE major_id=OBJECT_ID({}) AND minor_id=0 AND name=N'MS_Description'",string(e,&qualified(e,&at)));
        comment = query(db, &sql).await?.first().map(|r| text(r.first())).unwrap_or_default();
    }
    let entries = native.as_ref().map(|ddl| body(e, ddl)).transpose()?.map(|(_, entries)| entries).unwrap_or_default();
    let mut columns = vec![];
    let mut pk = BTreeMap::new();
    for row in query(db, &column_sql(e, &at)).await? {
        let name = text(row.first());
        let def = entries.iter().find_map(|s| column_definition(e, s, &name)).map(str::to_owned);
        if e == Engine::Mysql {
            ensure!(def.is_some(), "tools:catalog · {name}");
        }
        let mut col = Column {
            name: name.clone(),
            ty: text(row.get(1)),
            nullable: flag(row.get(2)),
            default: field(&row, 3),
            identity: String::new(),
            generated: String::new(),
            comment: text(row.get(6)),
            definition: def,
        };
        match e {
            Engine::Sqlite => {
                let pos = row[4].as_u64().context("tools:catalog")?;
                if pos > 0 {
                    pk.insert(pos, name);
                }
                if row[7] != 0 {
                    col.generated = text(row.get(7));
                }
            }
            Engine::Postgres => {
                col.identity = text(row.get(5));
                if field(&row, 8).is_some() && col.identity.is_empty() && col.default.as_deref().is_some_and(|s| s.starts_with("nextval("))
                {
                    col.identity = "serial".into();
                    col.default = None;
                }
                if !text(row.get(7)).is_empty() {
                    col.generated = col.default.take().context("tools:catalog")?;
                }
            }
            Engine::Mysql => {
                if flag(row.get(5)) {
                    col.identity = "auto".into();
                }
                col.generated = text(row.get(7));
            }
            Engine::Sqlserver => {
                if matches!(col.ty.as_str(), "datetime2" | "time" | "datetimeoffset") {
                    let scale = scales.get(&name).context("tools:catalog")?.parse::<u8>()?;
                    col.ty = format!("{}({scale})", col.ty);
                }
                if let Some(expr) = computed.remove(&name) {
                    col.generated = expr;
                } else if matches!(col.ty.as_str(), "timestamp" | "rowversion") {
                    col.generated = col.ty.clone();
                } else if flag(row.get(5)) {
                    col.identity = identity.remove(&name).context("tools:catalog")?;
                }
            }
            _ => unreachable!(),
        }
        columns.push(col);
    }
    ensure!(!columns.is_empty(), "tools:catalog");
    let mut indexes = indexes(db, e, &at, native.as_deref()).await?;
    // INTEGER PRIMARY KEY has no sqlite_autoindex. Preserve the key ordinal
    // even when the table's physical column order differs.
    if !pk.is_empty() && !indexes.iter().any(|i| i.primary) {
        let columns = pk.into_values().collect::<Vec<_>>();
        let suffix = format!("({})", columns.iter().map(|n| ident(e, n)).collect::<Vec<_>>().join(", "));
        indexes.push(Index { name: "PRIMARY".into(), columns, primary: true, unique: true, constraint: true, partial: false, suffix });
    }
    indexes.sort_by_key(|i| !i.primary);
    let foreign_keys = super::relations::read(db, e, &at).await?;
    let mut checks = BTreeMap::new();
    if e == Engine::Sqlserver {
        let sql = format!(
            "SELECT name,definition FROM sys.check_constraints WHERE parent_object_id=OBJECT_ID({}) AND is_disabled=0",
            string(e, &qualified(e, &at))
        );
        for row in query(db, &sql).await? {
            checks.insert(text(row.first()), format!("CHECK {}", field(&row, 1).context("tools:catalog")?));
        }
    }
    if e == Engine::Postgres {
        let sql = format!(
            "SELECT k.conname,pg_get_constraintdef(k.oid) FROM pg_constraint k JOIN pg_class c ON c.oid=k.conrelid \
            JOIN pg_namespace n ON n.oid=c.relnamespace WHERE k.contype='c' AND n.nspname={} AND c.relname={}",
            string(e, &at.schema),
            string(e, &at.name)
        );
        for row in query(db, &sql).await? {
            checks.insert(text(row.first()), text(row.get(1)));
        }
    }
    Ok(Table { at, columns, indexes, foreign_keys, checks, comment, native, storage })
}
