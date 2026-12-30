//! The table designer: the structure tab sends the table as it should be, and this module
//! works out the statements that turn the current table into it. The webview never sends
//! statements: a preview and the apply after it both compute them from the same request, and
//! `stamp` ties them to the structure the user was looking at.
//!
//! MySQL gets one ALTER TABLE (its DDL has no transactions, a single statement is all or
//! nothing); the other engines run their statements in one transaction. SQLite cannot change
//! a column in place, so those changes rebuild the table (https://sqlite.org/lang_altertable.html).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use tauri::State;
use tokio_util::sync::CancellationToken;

use super::catalog::{self, Column, Index, Table};
use super::dialect::{self, string};
use super::schema::{comment_value, create_index, drop_index};
use super::{err, ident, qualified, text, value, Endpoint, Engine, PaneDb, Site, TableRef};
use crate::db::model::flag;
use crate::db::sqltext::{Lexer, Tok};
use crate::AppContext;

/// A key part of an index.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    name: String,
    /// MySQL prefix length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    length: Option<u32>,
    #[serde(default)]
    desc: bool,
}

/// The table as the designer shows it.
#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Design {
    stamp: String,
    name: String,
    comment: String,
    columns: Vec<DesignColumn>,
    primary: Vec<String>,
    /// The key has options the designer does not know: it stays as it is.
    primary_locked: bool,
    indexes: Vec<DesignIndex>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
struct DesignColumn {
    name: String,
    #[serde(rename = "type")]
    ty: String,
    nullable: bool,
    /// SQL text (`'abc'`, `0`, `CURRENT_TIMESTAMP`); the expression of a generated column.
    default: Option<String>,
    auto: bool,
    comment: String,
    generated: bool,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
struct DesignIndex {
    name: String,
    unique: bool,
    parts: Vec<Part>,
    /// Expressions, predicates, FULLTEXT and so on: only its name can change.
    fixed: bool,
    /// Part of the table's own definition: cannot change at all.
    locked: bool,
    /// Belongs to a UNIQUE constraint, which knows no descending columns.
    constraint: bool,
    definition: String,
}

/// The table as it should become.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Wanted {
    name: String,
    #[serde(default)]
    comment: String,
    columns: Vec<WantedColumn>,
    #[serde(default)]
    primary: Vec<String>,
    #[serde(default)]
    indexes: Vec<WantedIndex>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct WantedColumn {
    /// Its name now; none for a new column.
    #[serde(default)]
    orig: Option<String>,
    name: String,
    #[serde(rename = "type")]
    ty: String,
    nullable: bool,
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    auto: bool,
    #[serde(default)]
    comment: String,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct WantedIndex {
    #[serde(default)]
    orig: Option<String>,
    name: String,
    unique: bool,
    /// Columns by their new names.
    #[serde(default)]
    parts: Vec<Part>,
}

/// What changing a table needs beyond the comparison's catalog.
#[derive(Default, Serialize)]
struct Details {
    /// SQL Server: collation and default constraint of each column.
    columns: BTreeMap<String, MsColumn>,
    /// Indexes with options that creating them again would lose (SQL Server: included columns,
    /// fill factor, compression, …; PostgreSQL: exclusion constraints, tablespace, clustering,
    /// replica identity, comment).
    special: BTreeSet<String>,
    /// PostgreSQL constraints checked late: ` DEFERRABLE …` by index name.
    deferrable: BTreeMap<String, &'static str>,
    /// SQL Server: disabled indexes. The catalog leaves them out, but their names are taken.
    disabled: BTreeSet<String>,
    /// SQL Server: the columns that have a comment, even an empty one ("": the table).
    commented: BTreeSet<String>,
    /// SQLite: the tables whose foreign keys refer to this one.
    children: Vec<String>,
    /// SQLite: the table's triggers, lost with the old table when rebuilding.
    triggers: Vec<String>,
}

#[derive(Default, Serialize)]
struct MsColumn {
    collation: String,
    default_name: String,
    system_named: bool,
}

#[derive(Debug, Default, PartialEq)]
struct Plan {
    /// SQLite rebuilds the table: what has to be set before the transaction (foreign_keys has
    /// no effect inside one). `apply` always sets it, as it plans inside the transaction.
    before: Vec<String>,
    statements: Vec<String>,
    /// SQLite: foreign keys may break without the statements failing.
    check: bool,
}

impl Plan {
    /// The statements as shown. What sets something before the transaction needs the whole
    /// frame: the text can be copied and run, and must not leave foreign keys switched off.
    fn script(self) -> Vec<String> {
        if self.before.is_empty() {
            return self.statements;
        }
        let end = ["COMMIT", "PRAGMA foreign_keys = ON"].map(str::to_owned);
        self.before.into_iter().chain(["BEGIN IMMEDIATE".to_owned()]).chain(self.statements).chain(end).collect()
    }
}

// ---- column definitions ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Type,
    /// CHARACTER SET / COLLATE.
    Charset,
    Generated,
    Null,
    NotNull,
    Default,
    OnUpdate,
    Auto,
    Comment,
    Check,
    Primary,
    /// UNIQUE and REFERENCES.
    Constraint,
    /// Version comments (`/*!80023 INVISIBLE */`) and MariaDB's words, kept as they are.
    Other,
}

#[derive(Clone, Debug, PartialEq)]
struct Clause {
    kind: Kind,
    text: String,
}

/// Split a column definition (without its name) into its clauses, so that one can change
/// while everything the designer does not show stays.
fn clauses(e: Engine, def: &str) -> Vec<Clause> {
    let mysql = e == Engine::Mysql;
    let mut toks = Vec::new();
    let mut lex = Lexer::new(def, e);
    while let Some(t) = lex.next() {
        toks.push(t);
    }
    let word = |i: usize| match toks.get(i) {
        Some((Tok::Word, a, b)) => def[*a..*b].to_ascii_uppercase(),
        _ => String::new(),
    };
    let following = |i: usize| (i + 1..toks.len()).find(|j| !matches!(toks[*j].0, Tok::Space | Tok::Comment)).map(word).unwrap_or_default();
    let mut out: Vec<Clause> = Vec::new();
    let mut depth = 0usize;
    let mut prev = String::new();
    // After CONSTRAINT and its name: the next keyword belongs to the same clause.
    let mut named = false;
    for (i, (tok, a, b)) in toks.iter().enumerate() {
        let s = &def[*a..*b];
        if *tok == Tok::Comment {
            if mysql && s.starts_with("/*") && depth == 0 {
                out.push(Clause { kind: Kind::Other, text: s.to_owned() });
                prev.clear();
            } else if let Some(c) = out.last_mut() {
                // `KEY/* */DESC` are two words without the comment as well.
                c.text.push(' ');
            }
            continue;
        }
        let w = word(i);
        let current = out.last().map(|c| c.kind);
        let start = if depth > 0 || w.is_empty() || (mysql && out.is_empty()) {
            None
        } else {
            match w.as_str() {
                "NOT" if following(i) == "NULL" => Some(Kind::NotNull),
                "NULL" if !matches!(prev.as_str(), "NOT" | "DEFAULT" | "SET") => Some(Kind::Null),
                "DEFAULT" if prev != "SET" => Some(Kind::Default),
                "COLLATE" => Some(Kind::Charset),
                "CHARACTER" | "CHARSET" if mysql => Some(Kind::Charset),
                "GENERATED" => Some(Kind::Generated),
                "AS" if current != Some(Kind::Generated) => Some(Kind::Generated),
                "ON" if mysql && following(i) == "UPDATE" => Some(Kind::OnUpdate),
                "AUTO_INCREMENT" if mysql => Some(Kind::Auto),
                "COMMENT" if mysql => Some(Kind::Comment),
                "INVISIBLE" | "WITHOUT" if mysql => Some(Kind::Other),
                "CHECK" => Some(Kind::Check),
                "PRIMARY" => Some(Kind::Primary),
                "UNIQUE" | "REFERENCES" => Some(Kind::Constraint),
                "CONSTRAINT" => Some(Kind::Constraint),
                _ => None,
            }
        };
        match start {
            Some(kind) if named => {
                if let Some(c) = out.last_mut() {
                    c.kind = kind;
                }
                named = false;
            }
            Some(kind) => {
                named = w == "CONSTRAINT";
                out.push(Clause { kind, text: String::new() });
            }
            None if out.is_empty() || (current == Some(Kind::Other) && *tok != Tok::Space) => {
                if *tok == Tok::Space {
                    continue;
                }
                out.push(Clause { kind: if out.is_empty() { Kind::Type } else { Kind::Other }, text: String::new() });
            }
            None => {}
        }
        match tok {
            Tok::Punct(b'(') => depth += 1,
            Tok::Punct(b')') => depth = depth.saturating_sub(1),
            _ => {}
        }
        match tok {
            Tok::Space => {}
            Tok::Word => prev = w,
            _ => prev.clear(),
        }
        if let Some(c) = out.last_mut() {
            c.text.push_str(s);
        }
    }
    for c in &mut out {
        c.text = c.text.trim().to_owned();
    }
    out
}

fn clause(list: &[Clause], kind: Kind) -> Option<&str> {
    list.iter().find(|c| c.kind == kind).map(|c| c.text.as_str())
}

/// Replace a quoted column name inside an expression.
fn rename_in(e: Engine, sql: &str, renames: &[(String, String)]) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut lex = Lexer::new(sql, e);
    while let Some((_, a, b)) = lex.next() {
        let s = &sql[a..b];
        match renames.iter().find(|(old, _)| s == ident(e, old)) {
            Some((_, new)) => out.push_str(&ident(e, new)),
            None => out.push_str(s),
        }
    }
    out
}

/// A type or default typed by the user has to stay one: no second statement, no comment, no
/// comma ending the column, nothing left open.
fn fragment(e: Engine, s: &str) -> bool {
    let probe = format!("{s} ;x");
    let mut lex = Lexer::new(&probe, e);
    let mut depth = 0i32;
    while let Some((tok, a, _)) = lex.next() {
        match tok {
            Tok::Punct(b';') => return a == s.len() + 1 && depth == 0,
            Tok::Comment => return false,
            Tok::Punct(b'(' | b'[') => depth += 1,
            Tok::Punct(b')' | b']') => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            Tok::Punct(b',') if depth == 0 => return false,
            _ => {}
        }
    }
    false
}

/// A default is one expression: a constraint typed after it (`0 CHECK (…)`) is refused.
fn default_only(e: Engine, s: &str) -> bool {
    let mut defaults = 0;
    clauses(e, &format!("x DEFAULT {s}")).iter().skip(1).all(|c| {
        defaults += usize::from(c.kind == Kind::Default);
        match c.kind {
            Kind::Default => defaults == 1,
            Kind::OnUpdate => true,
            Kind::Charset => e == Engine::Postgres,
            _ => false,
        }
    }) && fragment(e, s)
}

/// `(expr)` without the parentheses SQL Server puts around every default.
fn strip_parens(e: Engine, s: &str) -> String {
    let mut s = s.trim();
    while s.starts_with('(') && s.ends_with(')') {
        let mut lex = Lexer::new(s, e);
        let mut depth = 0;
        let mut closes = 0;
        while let Some((tok, a, _)) = lex.next() {
            match tok {
                Tok::Punct(b'(') => depth += 1,
                Tok::Punct(b')') => {
                    depth -= 1;
                    if depth == 0 {
                        closes = a;
                        break;
                    }
                }
                _ => {}
            }
        }
        if closes != s.len() - 1 {
            break;
        }
        s = s[1..s.len() - 1].trim();
    }
    s.to_owned()
}

/// A type without its length / precision, lower case.
fn base_type(ty: &str) -> String {
    let mut depth = 0;
    let mut out = String::new();
    for c in ty.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if depth == 0 => out.push(c.to_ascii_lowercase()),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// PostgreSQL writes `'abc'::character varying`; the literal alone means the same in a
/// column of that type, and still fits after the type changed.
fn strip_cast(default: &str, ty: &str) -> String {
    let e = Engine::Postgres;
    let mut lex = Lexer::new(default, e);
    if let Some((tok, 0, end)) = lex.next() {
        let literal = (tok == Tok::Quoted && default.starts_with('\'')) || default[..end].eq_ignore_ascii_case("null");
        if let Some(cast) = default[end..].strip_prefix("::") {
            if literal && base_type(cast) == base_type(ty) {
                return default[..end].to_owned();
            }
        }
    }
    default.to_owned()
}

fn normal_default(d: Option<&str>) -> Option<String> {
    d.map(str::trim).filter(|d| !d.is_empty() && !d.eq_ignore_ascii_case("null")).map(str::to_owned)
}

fn is_text(ty: &str) -> bool {
    let b = base_type(ty);
    let first = b.split(' ').next().unwrap_or_default();
    matches!(
        first,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set" | "nchar" | "nvarchar" | "ntext" | "sysname" | "character" | "bpchar" | "citext" | "name"
    )
}

/// A column as the designer reads it.
struct Current {
    ty: String,
    nullable: bool,
    default: Option<String>,
    auto: bool,
    generated: Option<String>,
    clauses: Vec<Clause>,
}

fn current(e: Engine, c: &Column) -> Result<Current> {
    let mut out = Current {
        ty: c.ty.clone(),
        nullable: c.nullable,
        default: c.default.clone(),
        auto: !c.identity.is_empty(),
        generated: (!c.generated.is_empty()).then(|| c.generated.clone()),
        clauses: Vec::new(),
    };
    match e {
        Engine::Mysql | Engine::Sqlite => {
            let list = clauses(e, c.definition.as_deref().with_context(|| format!("tools:catalog · {}", c.name))?);
            out.ty = clause(&list, Kind::Type).unwrap_or_default().to_owned();
            let default = clause(&list, Kind::Default).map(|d| after_word(d).to_owned());
            out.default = match (default, clause(&list, Kind::OnUpdate)) {
                (d, None) => d,
                (Some(d), Some(u)) => Some(format!("{d} {u}")),
                (None, Some(u)) => Some(u.to_owned()),
            };
            if let Some(g) = clause(&list, Kind::Generated) {
                out.generated = Some(g.to_owned());
            }
            out.clauses = list;
        }
        Engine::Postgres => out.default = out.default.map(|d| strip_cast(&d, &c.ty)),
        Engine::Sqlserver => out.default = out.default.map(|d| strip_parens(e, &d)),
        _ => bail!("tools:engine"),
    }
    out.default = normal_default(out.default.as_deref());
    Ok(out)
}

/// The text after a clause's first word (`DEFAULT 'x'` → `'x'`, also behind CONSTRAINT n).
fn after_word(clause: &str) -> &str {
    let upper = clause.to_ascii_uppercase();
    let at = if upper.starts_with("CONSTRAINT") { upper.find("DEFAULT").unwrap_or(0) } else { 0 };
    clause[at..].trim_start_matches(|c: char| c.is_ascii_alphabetic()).trim()
}

fn default_sql(d: &str) -> String {
    // MySQL: `ON UPDATE CURRENT_TIMESTAMP` is edited together with the default.
    if d.to_ascii_uppercase().starts_with("ON UPDATE") {
        d.to_owned()
    } else {
        format!("DEFAULT {d}")
    }
}

/// A MySQL / SQLite column definition: the old one with the edited parts replaced.
fn compose(e: Engine, old: &[Clause], w: &WantedColumn, generated: bool, drop_primary: bool, renames: &[(String, String)]) -> String {
    let mysql = e == Engine::Mysql;
    let default = normal_default(w.default.as_deref()).filter(|_| !generated && !w.auto);
    let own_charset = clauses(e, &w.ty).iter().any(|c| c.kind == Kind::Charset);
    let mut out: Vec<String> = Vec::new();
    let mut last: Vec<String> = Vec::new();
    if !w.ty.trim().is_empty() {
        out.push(w.ty.trim().to_owned());
    }
    let null = if w.nullable { "NULL" } else { "NOT NULL" };
    let (mut nullability, mut defaulted, mut auto, mut commented) = (false, false, false, false);
    for c in old {
        match c.kind {
            Kind::Type | Kind::OnUpdate => {}
            Kind::Charset if own_charset || (mysql && !is_text(&w.ty)) => {}
            Kind::Primary if drop_primary => {}
            Kind::Null | Kind::NotNull => {
                nullability = true;
                if (c.kind == Kind::Null) == w.nullable {
                    out.push(c.text.clone());
                } else if mysql || !w.nullable {
                    out.push(null.into());
                }
            }
            Kind::Default => {
                defaulted = true;
                out.extend(default.as_deref().map(default_sql));
            }
            Kind::Auto => {
                auto = true;
                out.extend(w.auto.then(|| "AUTO_INCREMENT".to_owned()));
            }
            Kind::Comment => {
                commented = true;
                if !w.comment.is_empty() {
                    out.push(format!("COMMENT {}", string(e, &w.comment)));
                }
            }
            Kind::Check => last.push(if mysql { rename_in(e, &c.text, renames) } else { c.text.clone() }),
            _ => out.push(c.text.clone()),
        }
    }
    // An old MySQL makes a TIMESTAMP without NULL a NOT NULL column.
    if !nullability && (!w.nullable || (mysql && base_type(&w.ty) == "timestamp")) {
        out.push(null.into());
    }
    if !defaulted {
        out.extend(default.as_deref().map(default_sql));
    }
    if mysql && w.auto && !auto {
        out.push("AUTO_INCREMENT".into());
    }
    if mysql && !commented && !w.comment.is_empty() {
        out.push(format!("COMMENT {}", string(e, &w.comment)));
    }
    out.append(&mut last);
    out.join(" ")
}

// ---- indexes ----

/// The key parts of an index the designer can edit; None when it has anything else.
fn index_parts(e: Engine, ix: &Index) -> Option<Vec<Part>> {
    let suffix = if e == Engine::Postgres { ix.suffix.strip_prefix("USING btree ").unwrap_or(&ix.suffix) } else { &ix.suffix };
    if !suffix.starts_with('(') {
        return None;
    }
    let (_, entries, tail) = catalog::parts(e, suffix).ok()?;
    if !(tail.is_empty() || (e == Engine::Mysql && tail.eq_ignore_ascii_case("USING BTREE"))) || entries.len() != ix.columns.len() {
        return None;
    }
    entries
        .iter()
        .zip(&ix.columns)
        .map(|(entry, name)| {
            let mut lex = Lexer::new(entry, e);
            let (tok, _, end) = lex.next()?;
            if name.is_empty() || !matches!(tok, Tok::Word | Tok::Quoted) {
                return None;
            }
            let mut rest = entry[end..].trim();
            let mut part = Part { name: name.clone(), length: None, desc: false };
            if let Some(r) = rest.strip_prefix('(') {
                let (n, r) = r.split_once(')')?;
                part.length = Some(n.trim().parse().ok()?);
                rest = r.trim();
            }
            match rest.to_ascii_uppercase().as_str() {
                "" | "ASC" => {}
                "DESC" => part.desc = true,
                _ => return None,
            }
            Some(part)
        })
        .collect()
}

fn parts_sql(e: Engine, parts: &[Part]) -> String {
    let list = parts.iter().map(|p| {
        let length = p.length.filter(|_| e == Engine::Mysql).map(|n| format!("({n})")).unwrap_or_default();
        format!("{}{length}{}", ident(e, &p.name), if p.desc { " DESC" } else { "" })
    });
    format!("({})", list.collect::<Vec<_>>().join(", "))
}

fn new_index(e: Engine, w: &WantedIndex, constraint: bool) -> Index {
    Index {
        name: w.name.clone(),
        columns: w.parts.iter().map(|p| p.name.clone()).collect(),
        unique: w.unique,
        primary: false,
        constraint: constraint && w.unique && !w.parts.iter().any(|p| p.desc),
        partial: false,
        suffix: parts_sql(e, &w.parts),
    }
}

/// What happens to the secondary indexes.
#[derive(Default)]
struct IndexPlan<'a> {
    drop: Vec<&'a Index>,
    rename: Vec<(&'a Index, String)>,
    keep: Vec<&'a Index>,
    /// With what follows the definition (` DEFERRABLE`).
    create: Vec<(Index, &'static str)>,
}

// ---- the plan ----

fn version(v: &str) -> (u32, u32, u32) {
    let mut n = v.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).map(|s| s.parse().unwrap_or(0));
    (n.next().unwrap_or(0), n.next().unwrap_or(0), n.next().unwrap_or(0))
}

fn mysql_renames_indexes(v: &str) -> bool {
    if v.to_ascii_lowercase().contains("mariadb") {
        version(v) >= (10, 5, 2)
    } else {
        version(v) >= (5, 7, 0)
    }
}

struct Planner<'a> {
    e: Engine,
    version: &'a str,
    t: &'a Table,
    d: &'a Details,
    w: Wanted,
    /// Current columns by name.
    now: HashMap<&'a str, Current>,
    /// (old, new) of renamed columns.
    renames: Vec<(String, String)>,
    dropped: Vec<&'a Column>,
}

fn same_name(e: Engine, a: &str, b: &str) -> bool {
    if e == Engine::Postgres { a == b } else { a.to_lowercase() == b.to_lowercase() }
}

fn unique_names<'s>(e: Engine, names: impl Iterator<Item = &'s str>, what: &str) -> Result<()> {
    let mut seen = HashSet::new();
    for n in names {
        ensure!(!n.trim().is_empty() && !n.contains('\0'), "design:name");
        let key = if e == Engine::Postgres { n.to_owned() } else { n.to_lowercase() };
        ensure!(seen.insert(key), "design:{what} · {n}");
    }
    Ok(())
}

/// Renames one at a time, among the names in use: a name still taken waits, a cycle goes
/// through a temporary name. Fails when something that is not renamed has the name.
fn rename_steps(e: Engine, mut names: Vec<String>, mut todo: Vec<(String, String)>) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut n = 0;
    for (old, new) in &todo {
        let holder = names.iter().find(|x| *x != old && same_name(e, x, new));
        ensure!(holder.is_none_or(|x| todo.iter().any(|(o, _)| o == x)), "design:nameTaken · {new}");
    }
    while !todo.is_empty() {
        let free = todo.iter().position(|(old, new)| !names.iter().any(|x| x != old && same_name(e, x, new)));
        let (old, new) = match free {
            Some(i) => todo.remove(i),
            None => {
                let mut tmp = String::new();
                while tmp.is_empty() || names.iter().any(|x| same_name(e, x, &tmp)) {
                    n += 1;
                    tmp = format!("__nexterm_tmp_{n}");
                }
                (std::mem::replace(&mut todo[0].0, tmp.clone()), tmp)
            }
        };
        if let Some(x) = names.iter_mut().find(|x| **x == old) {
            x.clone_from(&new);
        }
        out.push((old, new));
    }
    Ok(out)
}

fn plan(e: Engine, version: &str, t: &Table, d: &Details, w: &Wanted) -> Result<Plan> {
    let mut w = w.clone();
    let mut now = HashMap::new();
    for c in &t.columns {
        now.insert(c.name.as_str(), current(e, c)?);
    }
    ensure!(!w.name.trim().is_empty() && !w.name.contains('\0'), "design:name");
    ensure!(!w.columns.is_empty(), "design:noColumns");
    unique_names(e, w.columns.iter().map(|c| c.name.as_str()), "duplicateColumn")?;
    // The key's index stays where it is (or comes back under its name), and so do disabled ones.
    let key = t.indexes.iter().find(|i| i.primary && !w.primary.is_empty() && matches!(e, Engine::Postgres | Engine::Sqlserver));
    let taken = key.map(|i| i.name.as_str()).into_iter().chain(d.disabled.iter().map(String::as_str));
    unique_names(e, w.indexes.iter().map(|i| i.name.as_str()).chain(taken), "duplicateIndex")?;
    if e == Engine::Postgres {
        // The server cuts longer names (NAMEDATALEN) with no more than a notice.
        let columns = w.columns.iter().map(|c| (&c.name, c.orig.as_ref()));
        let indexes = w.indexes.iter().map(|i| (&i.name, i.orig.as_ref()));
        for (name, old) in columns.chain(indexes).chain([(&w.name, Some(&t.at.name))]) {
            ensure!(name.len() <= 63 || old == Some(name), "design:tooLong · {name}");
        }
    }
    let mut origs = HashSet::new();
    let mut renames = Vec::new();
    for c in &mut w.columns {
        let old = match &c.orig {
            Some(o) => {
                ensure!(origs.insert(o.clone()), "design:changed");
                Some(now.get(o.as_str()).context("design:changed")?)
            }
            None => None,
        };
        c.ty = c.ty.trim().to_owned();
        c.default = normal_default(c.default.as_deref());
        if e != Engine::Sqlite && w.primary.contains(&c.name) {
            c.nullable = false;
        }
        if let Some(old) = old {
            if old.generated.is_some() {
                ensure!(c.ty == old.ty && c.nullable == old.nullable, "design:generated · {}", c.name);
                c.default = old.default.clone();
            }
            ensure!(e == Engine::Mysql || c.auto == old.auto, "design:auto · {}", c.name);
            if c.orig.as_ref() != Some(&c.name) {
                renames.push((c.orig.clone().unwrap_or_default(), c.name.clone()));
            }
        }
        // What was there already is the server's own text.
        if old.is_none_or(|o| o.ty != c.ty) {
            let type_only = clauses(e, &c.ty).iter().all(|c| matches!(c.kind, Kind::Type | Kind::Charset));
            ensure!((!c.ty.is_empty() || e == Engine::Sqlite) && type_only && fragment(e, &c.ty), "design:type · {} {}", c.name, c.ty);
        }
        if let Some(def) = c.default.as_deref().filter(|def| old.is_none_or(|o| o.default.as_deref() != Some(def))) {
            ensure!(default_only(e, def), "design:default · {} {def}", c.name);
        }
    }
    ensure!(w.primary.iter().all(|p| w.columns.iter().any(|c| &c.name == p)), "design:changed");
    let dropped = t.columns.iter().filter(|c| !origs.contains(&c.name)).collect();
    let p = Planner { e, version, t, d, w, now, renames, dropped };
    match e {
        Engine::Mysql => p.mysql(),
        Engine::Sqlite => p.sqlite(),
        Engine::Postgres | Engine::Sqlserver => p.steps(),
        _ => bail!("tools:engine"),
    }
}

impl<'a> Planner<'a> {
    fn renamed(&self, old: &str) -> String {
        self.renames.iter().find(|(o, _)| o == old).map(|(_, n)| n.clone()).unwrap_or_else(|| old.to_owned())
    }

    fn table(&self) -> String {
        qualified(self.e, &self.t.at)
    }

    fn primary(&self) -> Option<&'a Index> {
        self.t.indexes.iter().find(|i| i.primary)
    }

    /// The new key when it changes (empty: only drop the old one).
    fn new_primary(&self) -> Result<Option<&[String]>> {
        let old: Vec<String> = self.primary().map(|i| i.columns.iter().map(|c| self.renamed(c)).collect()).unwrap_or_default();
        if old == self.w.primary {
            return Ok(None);
        }
        ensure!(!self.primary().is_some_and(|i| primary_locked(self.e, i, self.d)), "design:primary");
        Ok(Some(&self.w.primary))
    }

    fn indexes(&self) -> Result<IndexPlan<'a>> {
        let mut out = IndexPlan::default();
        let mut used = HashSet::new();
        for w in &self.w.indexes {
            let old = match &w.orig {
                Some(o) => Some(self.t.indexes.iter().find(|i| !i.primary && &i.name == o).context("design:changed")?),
                None => None,
            };
            let mut same = false;
            if let Some(old) = old {
                ensure!(used.insert(&old.name), "design:changed");
                let parts = editable_parts(self.e, old, self.d);
                same = match &parts {
                    None => true,
                    Some(parts) => {
                        let parts = parts.iter().map(|p| Part { name: self.renamed(&p.name), ..p.clone() });
                        parts.eq(w.parts.iter().cloned())
                    }
                } && old.unique == w.unique;
                ensure!(same || parts.is_some(), "design:index · {}", old.name);
                let loses = |c: &String| self.dropped.iter().any(|d| &d.name == c);
                ensure!(!locked(self.e, old) || !old.columns.iter().any(loses), "design:uniqueColumn · {}", old.columns.join(", "));
                if same && old.name == w.name {
                    out.keep.push(old);
                    continue;
                }
                ensure!(!locked(self.e, old), "design:index · {}", old.name);
                if same {
                    out.rename.push((old, w.name.clone()));
                } else {
                    out.drop.push(old);
                }
            }
            if !same {
                ensure!(!w.parts.is_empty(), "design:indexColumns · {}", w.name);
                let mut seen = HashSet::new();
                for p in &w.parts {
                    ensure!(self.w.columns.iter().any(|c| c.name == p.name) && seen.insert(&p.name), "design:indexColumns · {}", w.name);
                }
                let ix = new_index(self.e, w, old.is_some_and(|o| o.constraint));
                // A constraint has no descending columns: it would silently become an index.
                ensure!(!ix.unique || ix.constraint || !old.is_some_and(|o| o.constraint), "design:constraintOrder · {}", w.name);
                let late = old.and_then(|o| self.d.deferrable.get(&o.name)).copied().unwrap_or_default();
                let late = if ix.constraint { late } else { "" };
                out.create.push((ix, late));
            }
        }
        for old in self.t.indexes.iter().filter(|i| !i.primary && !used.contains(&i.name)) {
            if locked(self.e, old) {
                // A UNIQUE constraint of SQLite goes with its columns, but not with some of them.
                let gone = old.columns.iter().filter(|c| self.dropped.iter().any(|d| &d.name == *c)).count();
                ensure!(gone > 0, "design:index · {}", old.name);
                ensure!(gone == old.columns.len(), "design:uniqueColumn · {}", old.columns.join(", "));
                continue;
            }
            out.drop.push(old);
        }
        Ok(out)
    }

    fn changed(&self, w: &WantedColumn) -> bool {
        let Some(old) = w.orig.as_deref().map(|o| &self.now[o]) else { return true };
        let nullable = if self.e != Engine::Sqlite && self.w.primary.contains(&w.name) { false } else { w.nullable };
        w.ty != old.ty || nullable != old.nullable || (w.default != old.default && !w.auto) || w.auto != old.auto
    }

    fn comment_of(&self, name: &str) -> &str {
        self.t.column(name).map(|c| c.comment.as_str()).unwrap_or_default()
    }

    fn column_renames(&self) -> Result<Vec<(String, String)>> {
        rename_steps(self.e, self.w.columns.iter().filter_map(|c| c.orig.clone()).collect(), self.renames.clone())
    }

    // ---- MySQL ----

    fn mysql(&self) -> Result<Plan> {
        let e = self.e;
        let mut ops: Vec<String> = Vec::new();
        let ix = self.indexes()?;
        let add = |i: &Index| {
            for kind in ["FULLTEXT", "SPATIAL"] {
                if let Some(rest) = i.suffix.strip_prefix(kind) {
                    return format!("ADD {kind} INDEX {}{rest}", ident(e, &i.name));
                }
            }
            format!("ADD {}INDEX {} {}", if i.unique { "UNIQUE " } else { "" }, ident(e, &i.name), i.suffix)
        };
        let native_rename = mysql_renames_indexes(self.version);
        for i in ix.drop.iter().copied().chain(ix.rename.iter().filter(|_| !native_rename).map(|(i, _)| *i)) {
            ops.push(format!("DROP INDEX {}", ident(e, &i.name)));
        }
        let primary = self.new_primary()?;
        if primary.is_some() && self.primary().is_some() {
            ops.push("DROP PRIMARY KEY".into());
        }
        for c in &self.dropped {
            ops.push(format!("DROP COLUMN {}", ident(e, &c.name)));
        }
        let stay = self.unmoved();
        for (i, w) in self.w.columns.iter().enumerate() {
            let place = match i.checked_sub(1).map(|p| &self.w.columns[p].name) {
                Some(prev) => format!(" AFTER {}", ident(e, prev)),
                None => " FIRST".into(),
            };
            let name = ident(e, &w.name);
            let Some(orig) = &w.orig else {
                // At the end of the table no position is needed.
                let last = self.w.columns[i..].iter().all(|c| c.orig.is_none());
                ops.push(format!("ADD COLUMN {name} {}{}", compose(e, &[], w, false, false, &[]), if last { "" } else { &place }));
                continue;
            };
            let moved = !stay.contains(orig);
            if !moved && orig == &w.name && !self.changed(w) && w.comment == self.comment_of(orig) {
                continue;
            }
            let old = &self.now[orig.as_str()];
            let def = compose(e, &old.clauses, w, old.generated.is_some(), false, &self.renames);
            let verb = if orig == &w.name { format!("MODIFY COLUMN {name}") } else { format!("CHANGE COLUMN {} {name}", ident(e, orig)) };
            ops.push(format!("{verb} {def}{}", if moved { &place } else { "" }));
        }
        if let Some(cols) = primary.filter(|c| !c.is_empty()) {
            ops.push(format!("ADD PRIMARY KEY ({})", idents(e, cols)));
        }
        ops.extend(ix.create.iter().map(|(i, _)| add(i)));
        for (i, name) in &ix.rename {
            ops.push(if native_rename {
                format!("RENAME INDEX {} TO {}", ident(e, &i.name), ident(e, name))
            } else {
                add(&Index { name: name.clone(), suffix: rename_in(e, &i.suffix, &self.renames), ..(*i).clone() })
            });
        }
        if self.w.comment != self.t.comment {
            ops.push(format!("COMMENT = {}", string(e, &self.w.comment)));
        }
        if self.w.name != self.t.at.name {
            ops.push(format!("RENAME TO {}", qualified(e, &TableRef { name: self.w.name.clone(), ..self.t.at.clone() })));
        }
        let statements = match ops.len() {
            0 => vec![],
            1 => vec![format!("ALTER TABLE {} {}", self.table(), ops[0])],
            _ => vec![format!("ALTER TABLE {}\n  {}", self.table(), ops.join(",\n  "))],
        };
        Ok(Plan { statements, ..Plan::default() })
    }

    /// The columns that keep their place: the longest run already in the wanted order.
    fn unmoved(&self) -> HashSet<String> {
        let position = |name: &str| self.t.columns.iter().position(|c| c.name == name).unwrap_or(0);
        let order: Vec<(usize, &String)> = self.w.columns.iter().filter_map(|c| c.orig.as_ref()).map(|o| (position(o), o)).collect();
        let mut best: Vec<(usize, Option<usize>)> = Vec::with_capacity(order.len());
        for i in 0..order.len() {
            let prev = (0..i).filter(|j| order[*j].0 < order[i].0).max_by_key(|j| best[*j].0);
            best.push((prev.map(|j| best[j].0).unwrap_or(0) + 1, prev));
        }
        let mut at = (0..order.len()).max_by_key(|i| best[*i].0);
        let mut out = HashSet::new();
        while let Some(i) = at {
            out.insert(order[i].1.clone());
            at = best[i].1;
        }
        out
    }

    // ---- PostgreSQL and SQL Server ----

    fn steps(&self) -> Result<Plan> {
        let e = self.e;
        let ms = e == Engine::Sqlserver;
        let table = self.table();
        let alter = format!("ALTER TABLE {table}");
        let ix = self.indexes()?;
        let primary = self.new_primary()?;
        let mut sql: Vec<String> = ix.drop.iter().filter_map(|i| drop_index(e, &self.t.at, i)).collect();
        if let (Some(_), Some(old)) = (primary, self.primary()) {
            sql.extend(drop_index(e, &self.t.at, old));
        }
        // Before anything is created: a new index may take a name that becomes free here.
        let staying = self.t.indexes.iter().filter(|i| !ix.drop.iter().any(|d| d.name == i.name) && !(i.primary && primary.is_some()));
        let moves = ix.rename.iter().map(|(i, name)| (i.name.clone(), name.clone())).collect();
        for (old, new) in rename_steps(e, staying.map(|i| i.name.clone()).collect(), moves)? {
            sql.push(if ms {
                format!("EXEC sp_rename {}, {}, N'INDEX'", string(e, &format!("{}.{}", self.ms_name(), ident(e, &old))), string(e, &new))
            } else {
                format!("ALTER INDEX {}.{} RENAME TO {}", ident(e, &self.t.at.schema), ident(e, &old), ident(e, &new))
            });
        }
        let drop_default = |name: &str| {
            let constraint = self.d.columns.get(name).map(|c| c.default_name.as_str()).filter(|n| !n.is_empty());
            constraint.map(|n| format!("{alter} DROP CONSTRAINT {}", ident(e, n)))
        };
        for c in &self.dropped {
            if ms {
                sql.extend(drop_default(&c.name));
            }
            sql.push(format!("{alter} DROP COLUMN {}", ident(e, &c.name)));
        }
        for (old, new) in self.column_renames()? {
            sql.push(if ms {
                format!("EXEC sp_rename {}, {}, N'COLUMN'", string(e, &format!("{}.{}", self.ms_name(), ident(e, &old))), string(e, &new))
            } else {
                format!("{alter} RENAME COLUMN {} TO {}", ident(e, &old), ident(e, &new))
            });
        }
        for w in &self.w.columns {
            let Some(orig) = &w.orig else { continue };
            if !self.changed(w) {
                continue;
            }
            let old = &self.now[orig.as_str()];
            let col = ident(e, &w.name);
            let retyped = w.ty != old.ty;
            if ms {
                let info = self.d.columns.get(orig);
                // `DEFAULT NULL` reads as no default, but it is a constraint in the way of a new one.
                let bound = info.is_some_and(|c| !c.default_name.is_empty());
                let redefault = old.default != w.default || (retyped && bound);
                if redefault {
                    sql.extend(drop_default(orig));
                }
                if retyped || w.nullable != old.nullable {
                    // Without COLLATE the column would fall back to the database's collation.
                    let own = clauses(e, &w.ty).iter().any(|c| c.kind == Kind::Charset);
                    let collate = info.map(|c| c.collation.as_str()).filter(|c| !c.is_empty() && !own && is_text(&w.ty));
                    let collate = collate.map(|c| format!(" COLLATE {c}")).unwrap_or_default();
                    sql.push(format!("{alter} ALTER COLUMN {col} {}{collate} {}", w.ty, if w.nullable { "NULL" } else { "NOT NULL" }));
                }
                if let Some(def) = w.default.as_deref().filter(|_| redefault) {
                    let name = info.filter(|c| !c.system_named && !c.default_name.is_empty());
                    let name = name.map(|c| format!("CONSTRAINT {} ", ident(e, &c.default_name))).unwrap_or_default();
                    sql.push(format!("{alter} ADD {name}DEFAULT {def} FOR {col}"));
                }
                continue;
            }
            let base = format!("{alter} ALTER COLUMN {col}");
            let mut redefault = !w.auto && old.default != w.default;
            if retyped {
                let (from, to) = (base_type(&old.ty), base_type(&w.ty));
                let boolean = |t: &str| t == "boolean" || t == "bool";
                // Only conversions PostgreSQL does not do by itself. An explicit cast to
                // varchar(n) would silently cut values, so text types never get one.
                let using = from != to && !is_text(&to) && (is_text(&from) || boolean(&from) || boolean(&to));
                if using && old.default.is_some() {
                    sql.push(format!("{base} DROP DEFAULT"));
                    redefault = w.default.is_some();
                }
                sql.push(format!("{base} TYPE {}{}", w.ty, if using { format!(" USING {col}::{}", w.ty) } else { String::new() }));
            }
            if redefault {
                sql.push(match &w.default {
                    Some(def) => format!("{base} SET DEFAULT {def}"),
                    None => format!("{base} DROP DEFAULT"),
                });
            }
            if w.nullable != old.nullable {
                sql.push(format!("{base} {} NOT NULL", if w.nullable { "DROP" } else { "SET" }));
            }
        }
        for w in self.w.columns.iter().filter(|w| w.orig.is_none()) {
            let mut def = w.ty.clone();
            if w.auto && ms {
                def.push_str(" IDENTITY(1,1)");
            } else if w.auto && version(self.version).0 >= 10 {
                def.push_str(" GENERATED BY DEFAULT AS IDENTITY");
            } else if w.auto {
                def = match base_type(&w.ty).as_str() {
                    "smallint" | "int2" => "smallserial".into(),
                    "bigint" | "int8" => "bigserial".into(),
                    _ => "serial".into(),
                };
            } else if let Some(d) = &w.default {
                def.push_str(&format!(" DEFAULT {d}"));
            }
            if !w.nullable {
                def.push_str(" NOT NULL");
            }
            sql.push(format!("{alter} ADD {} {def}", ident(e, &w.name)));
        }
        if let Some(cols) = primary.filter(|c| !c.is_empty()) {
            let name = self.primary().map(|i| format!("CONSTRAINT {} ", ident(e, &i.name))).unwrap_or_default();
            let late = self.primary().and_then(|i| self.d.deferrable.get(&i.name)).copied().unwrap_or_default();
            sql.push(format!("{alter} ADD {name}PRIMARY KEY ({}){late}", idents(e, cols)));
        }
        sql.extend(ix.create.iter().map(|(i, late)| create_index(e, &self.t.at, i, false) + late));
        for w in &self.w.columns {
            let old = w.orig.as_deref().map(|o| self.comment_of(o)).unwrap_or_default();
            if w.comment != old {
                sql.push(if ms {
                    self.ms_comment(Some(&w.name), w.orig.as_ref().is_some_and(|o| self.d.commented.contains(o)), &w.comment)
                } else {
                    format!("COMMENT ON COLUMN {table}.{} IS {}", ident(e, &w.name), comment_value(e, &w.comment))
                });
            }
        }
        if self.w.comment != self.t.comment {
            sql.push(if ms {
                self.ms_comment(None, self.d.commented.contains(""), &self.w.comment)
            } else {
                format!("COMMENT ON TABLE {table} IS {}", comment_value(e, &self.w.comment))
            });
        }
        if self.w.name != self.t.at.name {
            sql.push(if ms {
                format!("EXEC sp_rename {}, {}", string(e, &self.ms_name()), string(e, &self.w.name))
            } else {
                format!("{alter} RENAME TO {}", ident(e, &self.w.name))
            });
        }
        Ok(Plan { statements: sql, ..Plan::default() })
    }

    fn ms_name(&self) -> String {
        format!("{}.{}", ident(self.e, &self.t.at.schema), ident(self.e, &self.t.at.name))
    }

    fn ms_comment(&self, column: Option<&str>, exists: bool, new: &str) -> String {
        let s = |v: &str| string(self.e, v);
        let what = if new.is_empty() {
            "drop"
        } else if exists {
            "update"
        } else {
            "add"
        };
        let value = if new.is_empty() { String::new() } else { format!(", @value = {}", s(new)) };
        let column = column.map(|c| format!(", @level2type = N'COLUMN', @level2name = {}", s(c))).unwrap_or_default();
        format!(
            "EXEC sys.sp_{what}extendedproperty @name = N'MS_Description'{value}, @level0type = N'SCHEMA', @level0name = {}, \
             @level1type = N'TABLE', @level1name = {}{column}",
            s(&self.t.at.schema),
            s(&self.t.at.name)
        )
    }

    // ---- SQLite ----

    fn sqlite(&self) -> Result<Plan> {
        let e = self.e;
        let table = self.table();
        let mut ix = self.indexes()?;
        let primary = self.new_primary()?;
        // ALTER TABLE ... DROP COLUMN refuses a column any constraint uses.
        let bound = |c: &Column| {
            self.now[c.name.as_str()].clauses.iter().any(|x| matches!(x.kind, Kind::Primary | Kind::Constraint | Kind::Check))
                || self.t.indexes.iter().any(|i| (i.primary || i.constraint) && i.columns.contains(&c.name))
                || self.t.foreign_keys.iter().any(|k| k.uses(&c.name))
        };
        // ... and ADD COLUMN takes only constant defaults, and NOT NULL only with one.
        let addable = |w: &WantedColumn| match &w.default {
            None => w.nullable,
            Some(d) => !d.starts_with('(') && !d.to_ascii_uppercase().starts_with("CURRENT_"),
        };
        let rebuild = primary.is_some()
            || self.dropped.iter().any(|c| bound(c))
            || self.w.columns.iter().any(|w| if w.orig.is_some() { self.changed(w) } else { !addable(w) });
        // A parent's columns have to stay unique for the tables that refer to them.
        let check = rebuild || ix.drop.iter().any(|i| i.unique);
        let mut plan = Plan { check, ..Plan::default() };
        if rebuild {
            plan.before.push("PRAGMA foreign_keys = OFF".into());
            self.rebuild(primary, &mut plan.statements)?;
            // The old table took its indexes along.
            ix.drop.clear();
            for i in &ix.keep {
                if !i.constraint {
                    plan.statements.push(create_index(e, &self.t.at, i, false));
                }
            }
            for (i, name) in ix.rename.drain(..) {
                plan.statements.push(create_index(e, &self.t.at, &Index { name, ..i.clone() }, false));
            }
            plan.statements.extend(self.d.triggers.iter().cloned());
        }
        let sql = &mut plan.statements;
        sql.extend(ix.drop.iter().chain(ix.rename.iter().map(|(i, _)| i)).filter_map(|i| drop_index(e, &self.t.at, i)));
        // An index has no RENAME: it is created again under its new name.
        for (i, name) in ix.rename.drain(..) {
            sql.push(create_index(e, &self.t.at, &Index { name, ..i.clone() }, false));
        }
        if !rebuild {
            sql.extend(self.dropped.iter().map(|c| format!("ALTER TABLE {table} DROP COLUMN {}", ident(e, &c.name))));
        }
        for (old, new) in self.column_renames()? {
            sql.push(format!("ALTER TABLE {table} RENAME COLUMN {} TO {}", ident(e, &old), ident(e, &new)));
        }
        if !rebuild {
            for w in self.w.columns.iter().filter(|w| w.orig.is_none()) {
                sql.push(format!("ALTER TABLE {table} ADD COLUMN {} {}", ident(e, &w.name), compose(e, &[], w, false, false, &[])).trim_end().to_owned());
            }
        }
        sql.extend(ix.create.iter().map(|(i, _)| create_index(e, &self.t.at, i, false)));
        if self.w.name != self.t.at.name {
            sql.push(format!("ALTER TABLE {table} RENAME TO {}", ident(e, &self.w.name)));
        }
        Ok(plan)
    }

    /// Copy the table into one with the new definition and put it in its place. Columns keep
    /// their old names here: renaming them afterwards also updates views, triggers and the
    /// foreign keys of other tables.
    fn rebuild(&self, primary: Option<&[String]>, sql: &mut Vec<String>) -> Result<()> {
        let e = self.e;
        let native = self.t.native.as_deref().context("tools:catalog")?;
        let (_, old, tail) = catalog::parts(e, native)?;
        ensure!(old.len() >= self.t.columns.len(), "tools:catalog");
        let mut entries = Vec::new();
        let mut copied = Vec::new();
        for (c, entry) in self.t.columns.iter().zip(&old) {
            let Some(w) = self.w.columns.iter().find(|w| w.orig.as_ref() == Some(&c.name)) else { continue };
            let now = &self.now[c.name.as_str()];
            if now.generated.is_none() {
                copied.push(c.name.clone());
            }
            if self.changed(w) || (primary.is_some() && clause(&now.clauses, Kind::Primary).is_some()) {
                let def = compose(e, &now.clauses, w, now.generated.is_some(), primary.is_some(), &[]);
                entries.push(format!("{} {def}", ident(e, &c.name)).trim_end().to_owned());
            } else {
                entries.push((*entry).to_owned());
            }
        }
        for w in self.w.columns.iter().filter(|w| w.orig.is_none()) {
            // The new name may still belong to a column that is renamed only afterwards.
            let taken = self.t.columns.iter().any(|c| same_name(e, &c.name, &w.name) && !self.dropped.iter().any(|d| d.name == c.name));
            ensure!(!taken, "design:twoSteps · {}", w.name);
            entries.push(format!("{} {}", ident(e, &w.name), compose(e, &[], w, false, false, &[])).trim_end().to_owned());
        }
        for entry in &old[self.t.columns.len()..] {
            let kind = clauses(e, entry).first().map(|c| c.kind);
            // UNIQUE of dropped columns only (`indexes` refuses the rest).
            let gone = kind == Some(Kind::Constraint)
                && catalog::body(e, entry).is_ok_and(|(_, cols)| cols.iter().all(|x| self.dropped.iter().any(|c| catalog::column_definition(e, x, &c.name).is_some())));
            if !gone && !(kind == Some(Kind::Primary) && primary.is_some()) {
                entries.push((*entry).to_owned());
            }
        }
        if let Some(cols) = primary.filter(|c| !c.is_empty()) {
            let cols: Vec<String> = cols
                .iter()
                .map(|n| self.w.columns.iter().find(|w| &w.name == n).and_then(|w| w.orig.clone()).unwrap_or_else(|| n.clone()))
                .collect();
            entries.push(format!("PRIMARY KEY ({})", idents(e, &cols)));
        }
        let table = self.table();
        let tmp = TableRef { name: format!("__nexterm_new_{}", self.t.at.name), ..self.t.at.clone() };
        let new = qualified(e, &tmp);
        // A `-- comment` at the end of an entry must not swallow the comma after it.
        let last = entries.len() - 1;
        let body: String = entries
            .iter()
            .enumerate()
            .map(|(i, x)| format!("  {x}{}{}", if x.contains("--") { "\n  " } else { "" }, if i < last { ",\n" } else { "\n" }))
            .collect();
        sql.push(format!("CREATE TABLE {new} (\n{body}) {tail}").trim_end().to_owned());
        ensure!(!copied.is_empty(), "design:noColumns");
        let mut cols = idents(e, &copied);
        // The row numbers of a table without its own integer key may be in use somewhere. A key
        // is the row number when it is one INTEGER column, but not as `INTEGER PRIMARY KEY DESC`
        // in the column itself (https://sqlite.org/lang_createtable.html#rowid).
        let descending = |w: &WantedColumn| {
            let inline = w.orig.as_deref().filter(|_| primary.is_none()).and_then(|o| clause(&self.now[o].clauses, Kind::Primary));
            inline.is_some_and(|c| c.to_ascii_uppercase().split_whitespace().any(|x| x == "DESC"))
        };
        let integer_key = self.w.primary.len() == 1
            && self.w.columns.iter().any(|w| w.name == self.w.primary[0] && w.ty.eq_ignore_ascii_case("integer") && !descending(w));
        if !integer_key && !tail.to_ascii_uppercase().contains("WITHOUT ROWID") {
            let taken = |n: &str| self.t.columns.iter().any(|c| same_name(e, &c.name, n)) || self.w.columns.iter().any(|c| same_name(e, &c.name, n));
            if let Some(rowid) = ["rowid", "_rowid_", "oid"].into_iter().find(|n| !taken(n)) {
                cols = format!("{rowid}, {cols}");
            }
        }
        // OR ABORT: a column's own ON CONFLICT IGNORE / REPLACE would drop rows without a word.
        sql.push(format!("INSERT OR ABORT INTO {new} ({cols}) SELECT {cols} FROM {table}"));
        if native.to_ascii_uppercase().contains("AUTOINCREMENT") && primary.is_none() {
            let seq = format!("{}.sqlite_sequence", ident(e, &self.t.at.database));
            sql.push(format!("DELETE FROM {seq} WHERE name = {}", string(e, &tmp.name)));
            sql.push(format!("INSERT INTO {seq} (name, seq) SELECT {}, seq FROM {seq} WHERE name = {}", string(e, &tmp.name), string(e, &self.t.at.name)));
        }
        sql.push(format!("DROP TABLE {table}"));
        // Otherwise the rename checks views that refer to the table missing at this moment.
        sql.push("PRAGMA legacy_alter_table = ON".into());
        sql.push(format!("ALTER TABLE {new} RENAME TO {}", ident(e, &self.t.at.name)));
        sql.push("PRAGMA legacy_alter_table = OFF".into());
        Ok(())
    }
}

fn idents(e: Engine, names: &[String]) -> String {
    names.iter().map(|n| ident(e, n)).collect::<Vec<_>>().join(", ")
}

fn editable_parts(e: Engine, ix: &Index, d: &Details) -> Option<Vec<Part>> {
    if locked(e, ix) || d.special.contains(&ix.name) {
        return None;
    }
    index_parts(e, ix)
}

/// SQLite's UNIQUE constraints exist only in the table's definition.
fn locked(e: Engine, ix: &Index) -> bool {
    e == Engine::Sqlite && ix.constraint
}

fn primary_locked(e: Engine, ix: &Index, d: &Details) -> bool {
    d.special.contains(&ix.name) || !index_parts(e, ix).is_some_and(|p| p.iter().all(|p| p.length.is_none() && !p.desc))
}

// ---- reading and running ----

async fn details(site: &mut Site<'_>, t: &Table) -> Result<Details> {
    let e = site.engine;
    let mut d = Details::default();
    match e {
        Engine::Sqlserver => {
            let obj = string(e, &qualified(e, &t.at));
            let sql = format!(
                "SELECT c.name, c.collation_name, dc.name, dc.is_system_named FROM sys.columns c \
                 LEFT JOIN sys.default_constraints dc ON dc.object_id = c.default_object_id WHERE c.object_id = OBJECT_ID({obj})"
            );
            for r in catalog::query(&mut site.db, &sql).await? {
                let col = MsColumn { collation: text(r.get(1)), default_name: text(r.get(2)), system_named: flag(r.get(3)) };
                d.columns.insert(text(r.first()), col);
            }
            let sql = format!(
                "SELECT i.name FROM sys.indexes i WHERE i.object_id = OBJECT_ID({obj}) AND i.name IS NOT NULL \
                 AND (i.type NOT IN (1, 2) OR i.type = 1 AND i.is_primary_key = 0 OR i.type = 2 AND i.is_primary_key = 1 \
                 OR i.fill_factor NOT IN (0, 100) OR i.is_padded = 1 OR i.ignore_dup_key = 1 OR i.allow_row_locks = 0 OR i.allow_page_locks = 0 \
                 OR EXISTS (SELECT 1 FROM sys.partitions p WHERE p.object_id = i.object_id AND p.index_id = i.index_id AND p.data_compression <> 0) \
                 OR EXISTS (SELECT 1 FROM sys.indexes b WHERE b.object_id = i.object_id AND b.index_id IN (0, 1) AND b.data_space_id <> i.data_space_id) \
                 OR EXISTS (SELECT 1 FROM sys.stats s WHERE s.object_id = i.object_id AND s.stats_id = i.index_id AND s.no_recompute = 1) \
                 OR EXISTS (SELECT 1 FROM sys.extended_properties ep WHERE ep.class = 7 AND ep.major_id = i.object_id AND ep.minor_id = i.index_id) \
                 OR EXISTS (SELECT 1 FROM sys.index_columns ic WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id AND ic.is_included_column = 1))"
            );
            d.special = catalog::query(&mut site.db, &sql).await?.iter().map(|r| text(r.first())).collect();
            // Not every server knows these options, and asking for a missing column fails.
            for (view, option) in [("sys.indexes", "optimize_for_sequential_key"), ("sys.stats", "is_incremental")] {
                let known = format!("SELECT 1 FROM sys.all_columns WHERE object_id = OBJECT_ID(N'{view}') AND name = N'{option}'");
                if catalog::query(&mut site.db, &known).await?.is_empty() {
                    continue;
                }
                let sql = format!(
                    "SELECT i.name FROM sys.indexes i JOIN sys.stats s ON s.object_id = i.object_id AND s.stats_id = i.index_id \
                     WHERE i.object_id = OBJECT_ID({obj}) AND i.name IS NOT NULL AND {option} = 1"
                );
                d.special.extend(catalog::query(&mut site.db, &sql).await?.iter().map(|r| text(r.first())));
            }
            let sql = format!("SELECT i.name FROM sys.indexes i WHERE i.object_id = OBJECT_ID({obj}) AND i.name IS NOT NULL AND i.is_disabled = 1");
            d.disabled = catalog::query(&mut site.db, &sql).await?.iter().map(|r| text(r.first())).collect();
            let sql = format!(
                "SELECT c.name FROM sys.extended_properties ep LEFT JOIN sys.columns c ON c.object_id = ep.major_id AND c.column_id = ep.minor_id \
                 WHERE ep.class = 1 AND ep.major_id = OBJECT_ID({obj}) AND ep.name = N'MS_Description'"
            );
            d.commented = catalog::query(&mut site.db, &sql).await?.iter().map(|r| text(r.first())).collect();
        }
        Engine::Sqlite => {
            let sql = format!(
                "SELECT sql FROM {}.sqlite_master WHERE type = 'trigger' AND lower(tbl_name) = lower({}) AND sql IS NOT NULL ORDER BY rowid",
                ident(e, &t.at.database),
                string(e, &t.at.name)
            );
            d.triggers = catalog::query(&mut site.db, &sql).await?.iter().map(|r| text(r.first())).collect();
            let sql = format!(
                "SELECT DISTINCT m.name FROM {}.sqlite_master m JOIN pragma_foreign_key_list(m.name, {}) f \
                 WHERE m.type = 'table' AND lower(f.\"table\") = lower({}) ORDER BY m.name",
                ident(e, &t.at.database),
                string(e, &t.at.database),
                string(e, &t.at.name)
            );
            d.children = catalog::query(&mut site.db, &sql).await?.iter().map(|r| text(r.first())).collect();
        }
        Engine::Postgres => {
            let sql = format!(
                "SELECT i.relname, COALESCE(k.condeferrable, false), COALESCE(k.condeferred, false), \
                 i.reltablespace <> 0 OR x.indisclustered OR x.indisreplident OR obj_description(i.oid, 'pg_class') IS NOT NULL \
                 OR COALESCE(k.contype = 'x', false) \
                 FROM pg_index x JOIN pg_class c ON c.oid = x.indrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 JOIN pg_class i ON i.oid = x.indexrelid \
                 LEFT JOIN pg_constraint k ON k.conindid = i.oid AND k.conrelid = c.oid AND k.contype IN ('u', 'p', 'x') \
                 WHERE n.nspname = {} AND c.relname = {}",
                string(e, &t.at.schema),
                string(e, &t.at.name)
            );
            for r in catalog::query(&mut site.db, &sql).await? {
                let name = text(r.first());
                if flag(r.get(1)) {
                    d.deferrable.insert(name.clone(), if flag(r.get(2)) { " DEFERRABLE INITIALLY DEFERRED" } else { " DEFERRABLE" });
                }
                if flag(r.get(3)) {
                    d.special.insert(name);
                }
            }
        }
        _ => {}
    }
    Ok(d)
}

/// A CREATE TABLE without MySQL's next AUTO_INCREMENT value, which every insert changes.
fn stable(e: Engine, sql: &str) -> Result<String> {
    if e != Engine::Mysql {
        return Ok(sql.to_owned());
    }
    let (_, entries, options) = catalog::parts(e, sql)?;
    let options: Vec<&str> = options.split(' ').filter(|o| !o.starts_with("AUTO_INCREMENT=")).collect();
    Ok(format!("{}\n{}", entries.join("\n"), options.join(" ")))
}

fn stamp(pane: &PaneDb, t: &Table, d: &Details) -> Result<String> {
    let native = t.native.as_deref().map(|sql| stable(pane.engine(), sql)).transpose()?;
    let all = (pane.generation.to_string(), &t.at, &t.comment, &t.columns, &t.indexes, &t.foreign_keys, &t.checks, native, d);
    Ok(value::hex(digest(&SHA256, &serde_json::to_vec(&all)?).as_ref()))
}

fn design(pane: &PaneDb, t: &Table, d: &Details) -> Result<Design> {
    let e = pane.engine();
    let columns = t
        .columns
        .iter()
        .map(|c| {
            let now = current(e, c)?;
            Ok(DesignColumn {
                name: c.name.clone(),
                ty: now.ty,
                nullable: now.nullable,
                generated: now.generated.is_some(),
                default: now.generated.or(now.default),
                auto: now.auto,
                comment: c.comment.clone(),
            })
        })
        .collect::<Result<_>>()?;
    let primary = t.indexes.iter().find(|i| i.primary);
    Ok(Design {
        stamp: stamp(pane, t, d)?,
        name: t.at.name.clone(),
        comment: t.comment.clone(),
        columns,
        primary: primary.map(|i| i.columns.clone()).unwrap_or_default(),
        primary_locked: primary.is_some_and(|i| primary_locked(e, i, d)),
        indexes: t
            .indexes
            .iter()
            .filter(|i| !i.primary)
            .map(|i| {
                let parts = editable_parts(e, i, d);
                DesignIndex {
                    name: i.name.clone(),
                    unique: i.unique,
                    fixed: parts.is_none(),
                    parts: parts.unwrap_or_default(),
                    locked: locked(e, i),
                    constraint: i.constraint,
                    definition: i.suffix.clone(),
                }
            })
            .collect(),
    })
}

fn endpoint(table: &TableRef) -> Endpoint {
    Endpoint { pane_id: String::new(), database: table.database.clone(), schema: table.schema.clone() }
}

async fn read(site: &mut Site<'_>, name: &str) -> Result<(Table, Details)> {
    let mut t = site.table(name).await?;
    let e = site.engine;
    // `Site` took the comment from the list of tables, before anything was locked.
    let comment = match e {
        Engine::Postgres => format!(
            "SELECT obj_description(c.oid, 'pg_class') FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND c.relname = {}",
            string(e, &t.at.schema),
            string(e, name)
        ),
        Engine::Mysql => format!(
            "SELECT TABLE_COMMENT FROM information_schema.TABLES WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {}",
            string(e, &t.at.database),
            string(e, name)
        ),
        _ => String::new(),
    };
    if !comment.is_empty() {
        t.comment = catalog::query(&mut site.db, &comment).await?.first().map(|r| text(r.first())).context("tools:catalog")?;
    }
    let d = details(site, &t).await?;
    Ok((t, d))
}

async fn load(pane: &PaneDb, table: &TableRef) -> Result<Design> {
    let at = endpoint(table);
    let mut site = Site::open(pane, &at).await?;
    site.writable()?;
    let (t, d) = read(&mut site, &table.name).await?;
    design(pane, &t, &d)
}

/// Read the table, check that it is still the one the user edited, and plan the change.
async fn planned(site: &mut Site<'_>, name: &str, wanted: &Wanted, expected: &str) -> Result<(Details, Plan)> {
    let (t, d) = read(site, name).await.context("design:changed")?;
    ensure!(stamp(site.pane, &t, &d)? == expected, "design:changed");
    let p = plan(site.engine, &site.pane.info.version, &t, &d, wanted)?;
    Ok((d, p))
}

async fn preview(pane: &PaneDb, table: &TableRef, wanted: &Wanted, expected: &str) -> Result<Plan> {
    let at = endpoint(table);
    let mut site = Site::open(pane, &at).await?;
    site.writable()?;
    Ok(planned(&mut site, &table.name, wanted, expected).await?.1)
}

/// Seconds to wait for other users of the table before giving up.
const LOCK_WAIT: u32 = 30;
/// How long a stopped statement or a rollback may take before the connection is dropped.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// MySQL has no transaction that ends with the connection: whether the ALTER was stopped is
/// worth waiting for.
const STOP_WAIT_MYSQL: Duration = Duration::from_secs(30);

/// Reading and preparing can be left at any time.
async fn unless_stopped<T>(token: &CancellationToken, f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::select! {
        biased;
        _ = token.cancelled() => bail!("tools:cancelled"),
        r = f => r,
    }
}

/// Run a statement that locks or changes something. Its execution has no cancel handle at
/// `PaneDb`, so `token` is cancelled the moment the user asks; the server is asked from here, and
/// again until the statement ends, because one request can arrive before the statement does.
async fn run_step(site: &mut Site<'_>, token: &CancellationToken, sql: &str) -> Result<()> {
    ensure!(!token.is_cancelled(), "tools:cancelled");
    let (pane, mysql) = (site.pane, site.engine == Engine::Mysql);
    let handle = site.db.cancel_handle();
    let run = site.db.run(sql, 1);
    tokio::pin!(run);
    tokio::select! {
        biased;
        r = &mut run => return r.map(|_| ()),
        _ = token.cancelled() => {}
    }
    let ask = async {
        loop {
            let _ = tokio::time::timeout(STOP_WAIT, pane.interrupt(&handle)).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    };
    tokio::select! {
        biased;
        r = &mut run => match r {
            // Too late to stop it. A transaction is still undone: `apply` looks at the token again.
            Ok(_) => Ok(()),
            Err(_) => bail!("tools:cancelled"),
        },
        () = ask => unreachable!(),
        _ = tokio::time::sleep(if mysql { STOP_WAIT_MYSQL } else { STOP_WAIT }) => bail!(if mysql { "design:uncertain" } else { "tools:cancelled" }),
    }
}

/// What foreign_key_check says of each table: (row, parent, the key's columns) of every row
/// without its parent, or None when a key cannot be checked at all (its parent has no such
/// unique columns). Rows of a WITHOUT ROWID table have no number: those are only counted.
type Orphans = Vec<Option<Vec<(String, String, String)>>>;

async fn orphans(site: &mut Site<'_>, tables: &[String]) -> Result<Orphans> {
    let e = site.engine;
    let mut out = Vec::new();
    for t in tables {
        let pragma = |name: &str| format!("PRAGMA {}.{name}({})", ident(e, &site.at.database), ident(e, t));
        let (check, list) = (pragma("foreign_key_check"), pragma("foreign_key_list"));
        let mut keys: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for r in catalog::query(&mut site.db, &list).await? {
            keys.entry(text(r.first())).or_default().push(text(r.get(3)).to_lowercase());
        }
        out.push(match site.db.query(&check).await {
            Ok(set) => {
                ensure!(!set.truncated, "tools:catalog");
                let key = |r: &[serde_json::Value]| keys.get(&text(r.get(3))).map(|k| k.join(",")).unwrap_or_default();
                Some(set.rows.iter().map(|r| (text(r.get(1)), text(r.get(2)).to_lowercase(), key(r))).collect())
            }
            Err(error) if error.to_string().contains("foreign key mismatch") => None,
            Err(error) => return Err(error),
        });
    }
    Ok(out)
}

/// Every row without its parent was one before: the same rows by the same key, not only as many.
fn no_new_orphans(before: &Orphans, after: &Orphans) -> bool {
    before.iter().zip(after).all(|(before, after)| {
        let Some(before) = before else { return true };
        let Some(after) = after else { return false };
        let mut left: HashMap<_, usize> = HashMap::new();
        for row in before {
            *left.entry(row).or_default() += 1;
        }
        after.iter().all(|row| match left.get_mut(row) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        })
    })
}

/// SQLite checks every view and trigger when it drops a column, but not when a table is
/// rebuilt. Dropping a column of a scratch table asks for that check.
async fn schema_error(site: &mut Site<'_>) -> Result<Option<String>> {
    let probe = qualified(site.engine, &TableRef { name: "__nexterm_probe".into(), ..site.at.table("") });
    site.db.run("SAVEPOINT nexterm_probe", 0).await?;
    let mut error = None;
    for sql in [format!("CREATE TABLE {probe} (a, b)"), format!("ALTER TABLE {probe} DROP COLUMN b")] {
        if let Err(e) = site.db.run(&sql, 0).await {
            error = Some(format!("{e:#}"));
            break;
        }
    }
    site.db.run("ROLLBACK TO nexterm_probe", 0).await?;
    site.db.run("RELEASE nexterm_probe", 0).await?;
    Ok(error)
}

/// The views that can be read.
async fn working_views(site: &mut Site<'_>) -> Result<BTreeSet<String>> {
    let e = site.engine;
    let list = format!("SELECT name FROM {}.sqlite_master WHERE type = 'view'", ident(e, &site.at.database));
    let mut out = BTreeSet::new();
    for r in catalog::query(&mut site.db, &list).await? {
        let name = text(r.first());
        if site.db.run(&format!("SELECT * FROM {} LIMIT 0", qualified(e, &site.at.table(&name))), 1).await.is_ok() {
            out.insert(name);
        }
    }
    Ok(out)
}

/// Keep others from changing the table between reading it and the last statement.
/// MySQL has no lock that its ALTER would run under without more privileges; there the single
/// statement names only what the user changed, and nothing is copied from what was read.
async fn lock_table(site: &mut Site<'_>, table: &TableRef, token: &CancellationToken) -> Result<()> {
    let e = site.engine;
    let sql = match e {
        Engine::Postgres => {
            let kind = format!(
                "SELECT c.relkind FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND c.relname = {}",
                string(e, &table.schema),
                string(e, &table.name)
            );
            let kind = unless_stopped(token, site.db.query(&kind)).await?.texts(0).pop().unwrap_or_default();
            // LOCK TABLE takes no foreign tables.
            if !matches!(kind.as_str(), "r" | "p") {
                return Ok(());
            }
            format!("LOCK TABLE {} IN ACCESS EXCLUSIVE MODE", qualified(e, table))
        }
        Engine::Sqlserver => format!("SELECT TOP 1 1 FROM {} WITH (TABLOCKX, HOLDLOCK)", qualified(e, table)),
        // BEGIN IMMEDIATE already is the only writer.
        _ => return Ok(()),
    };
    run_step(site, token, &sql).await
}

/// Everything between opening the connection and the commit.
async fn change(site: &mut Site<'_>, table: &TableRef, wanted: &Wanted, expected: &str, token: &CancellationToken) -> Result<()> {
    lock_table(site, table, token).await?;
    let (d, plan) = unless_stopped(token, planned(site, &table.name, wanted, expected)).await?;
    // Whose foreign keys can break: the table's own and those that refer to it.
    let mut related = d.children;
    if !related.iter().any(|c| same_name(site.engine, c, &table.name)) {
        related.push(table.name.clone());
    }
    let before = if plan.check { Some(unless_stopped(token, orphans(site, &related)).await?) } else { None };
    // Only a schema that was in order can be checked as a whole; otherwise view by view.
    let rebuild = !plan.before.is_empty();
    let sound = rebuild && unless_stopped(token, schema_error(site)).await?.is_none();
    let views = if rebuild && !sound { unless_stopped(token, working_views(site)).await? } else { BTreeSet::new() };
    for sql in &plan.statements {
        run_step(site, token, sql).await.map_err(|error| match site.engine {
            Engine::Mysql => error,
            _ if token.is_cancelled() => error,
            _ => error.context(format!("design:rolledBack · {sql}")),
        })?;
    }
    if sound {
        if let Some(error) = unless_stopped(token, schema_error(site)).await? {
            bail!("design:brokenObject · {error}");
        }
    }
    let working = if views.is_empty() { BTreeSet::new() } else { unless_stopped(token, working_views(site)).await? };
    if let Some(broken) = views.difference(&working).next() {
        bail!("design:brokenObject · {broken}");
    }
    if let Some(mut before) = before {
        // As the table and its columns are called now.
        let renamed: HashMap<String, String> =
            wanted.columns.iter().filter_map(|c| Some((c.orig.as_ref()?.to_lowercase(), c.name.to_lowercase()))).collect();
        for (name, rows) in related.iter_mut().zip(&mut before) {
            let own = same_name(Engine::Sqlite, name, &table.name);
            for (_, parent, key) in rows.iter_mut().flatten() {
                if same_name(Engine::Sqlite, parent, &table.name) {
                    *parent = wanted.name.to_lowercase();
                }
                if own {
                    *key = key.split(',').map(|c| renamed.get(c).map_or(c, String::as_str)).collect::<Vec<_>>().join(",");
                }
            }
            if own {
                name.clone_from(&wanted.name);
            }
        }
        let after = unless_stopped(token, orphans(site, &related)).await?;
        ensure!(no_new_orphans(&before, &after), "design:foreignKeys");
    }
    Ok(())
}

async fn apply(pane: &PaneDb, table: &TableRef, wanted: &Wanted, expected: &str, exec_id: &str, token: &CancellationToken) -> Result<()> {
    let at = endpoint(table);
    let mut site = unless_stopped(token, Site::open(pane, &at)).await?;
    site.writable()?;
    let e = site.engine;
    // The user can stop a long ALTER; the editor's own timeout is not meant for one.
    let settings: Vec<String> = match e {
        Engine::Mysql => vec![format!("SET SESSION lock_wait_timeout = {LOCK_WAIT}")],
        Engine::Postgres => vec![format!("SET lock_timeout = '{LOCK_WAIT}s'"), "SET statement_timeout = 0".into()],
        Engine::Sqlserver => vec![format!("SET LOCK_TIMEOUT {}", LOCK_WAIT * 1000)],
        // Dropping the old table must not cascade into the tables that refer to it.
        _ => vec!["PRAGMA foreign_keys = OFF".into()],
    };
    for sql in &settings {
        unless_stopped(token, site.db.run(sql, 0)).await?;
    }
    if e == Engine::Mysql {
        return change(&mut site, table, wanted, expected, token).await;
    }
    unless_stopped(token, site.begin()).await?;
    if e == Engine::Postgres {
        // A server may default to one snapshot for the whole transaction, taken before the lock.
        unless_stopped(token, site.db.run("SET TRANSACTION ISOLATION LEVEL READ COMMITTED", 0)).await?;
    }
    let mut result = change(&mut site, table, wanted, expected, token).await;
    // From here on it can no longer be stopped.
    pane.unregister(exec_id);
    if result.is_ok() && token.is_cancelled() {
        result = Err(anyhow::anyhow!("tools:cancelled"));
    }
    if result.is_err() {
        // SQL Server may have ended the transaction itself, and a connection that does not
        // answer is dropped, which undoes the transaction as well.
        let _ = tokio::time::timeout(STOP_WAIT, site.db.run(dialect::rollback(e), 0)).await;
        return result;
    }
    site.db.run(dialect::commit(e), 0).await.context("tools:commit")?;
    Ok(())
}

/// Work that changes nothing: it ends when the user or the pane does.
async fn reading<T>(pane: &Arc<PaneDb>, exec_id: &str, work: impl std::future::Future<Output = Result<T>>) -> Result<T, String> {
    let token = pane.register(exec_id);
    let result = unless_stopped(&token, unless_stopped(&pane.disconnected, work)).await;
    pane.unregister(exec_id);
    result.map_err(err)
}

/// `exec_id`: for `db_cancel`, here and in the commands below.
#[tauri::command]
pub async fn db_design_load(ctx: State<'_, AppContext>, instance_id: String, table: TableRef, exec_id: String) -> Result<Design, String> {
    let pane = ctx.databases.get(&instance_id)?;
    reading(&pane, &exec_id, load(&pane, &table)).await
}

/// The statements `db_design_apply` would run.
#[tauri::command]
pub async fn db_design_preview(ctx: State<'_, AppContext>, instance_id: String, table: TableRef, wanted: Wanted, stamp: String, exec_id: String) -> Result<Vec<String>, String> {
    let pane = ctx.databases.get(&instance_id)?;
    let plan = reading(&pane, &exec_id, preview(&pane, &table, &wanted, &stamp)).await?;
    Ok(plan.script())
}

#[tauri::command]
pub async fn db_design_apply(ctx: State<'_, AppContext>, instance_id: String, table: TableRef, wanted: Wanted, stamp: String, exec_id: String) -> Result<(), String> {
    let pane = ctx.databases.get(&instance_id)?;
    let token = pane.register(&exec_id);
    let work = apply(&pane, &table, &wanted, &stamp, &exec_id, &token);
    tokio::pin!(work);
    let result = tokio::select! {
        r = &mut work => r,
        // The pane was closed or connects again: the same as stopping it.
        _ = pane.disconnected.cancelled() => {
            pane.cancel(&exec_id);
            work.await
        }
    };
    pane.unregister(&exec_id);
    result.map_err(err)
}

#[cfg(test)]
#[path = "design_tests.rs"]
mod tests;
