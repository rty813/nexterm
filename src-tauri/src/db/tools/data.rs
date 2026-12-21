//! A comparison is stateless. Apply accepts row numbers and a fingerprint,
//! never SQL, values, or a client assertion that a key is unique. It repeats
//! the comparison with the target locked, then writes the selected rows in
//! the very same transaction.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use super::{
    fingerprint, ident, qualified,
    rows::{self, Filter, Row},
    Engine, Job, Output, Pair, Site, Table,
};
use crate::db::value::Param;

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Options {
    #[serde(default)]
    pub key: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub filters: Vec<Filter>,
}

pub(super) struct Apply {
    pub stamp: String,
    pub selected: Vec<usize>,
    pub allow_delete: bool,
}

pub(super) enum Mode {
    Summary,
    Preview,
    Apply(Apply),
}

#[derive(Default, Serialize)]
pub struct Summary {
    key: Vec<String>,
    skipped: Vec<String>,
    equal: usize,
    insert: usize,
    update: usize,
    delete: usize,
    error: Option<String>,
}

/// Compare one pair at a time, retaining only counts. A table with no key
/// or too many rows is reported separately, never counted as equal. Opening
/// a table for review always produces a fresh, independent preview.
pub(super) async fn overview(job: &Job, src: &mut Site<'_>, dst: &mut Site<'_>, pairs: Vec<Pair>) -> Result<Output> {
    ensure!(!pairs.is_empty(), "tools:table");
    let mut out = Vec::with_capacity(pairs.len());
    for (i, pair) in pairs.into_iter().enumerate() {
        job.report(&pair.name, i, "schema")?;
        match compare(job, src, dst, pair, Options::default(), Mode::Summary).await {
            Ok(Output::Overview(rows)) => out.extend(rows),
            Ok(_) => unreachable!(),
            Err(e) => {
                job.check()?;
                out.push(Summary { error: Some(format!("{e:#}")), ..Default::default() });
            }
        }
    }
    Ok(Output::Overview(out))
}

#[derive(Serialize)]
pub struct Columns {
    keys: Vec<Vec<String>>,
    columns: Vec<String>,
    skipped: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    stamp: String,
    columns: Vec<String>,
    skipped: Vec<String>,
    key: Vec<String>,
    equal: usize,
    rows: Vec<Diff>,
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Op {
    Insert,
    Update,
    Delete,
}

#[derive(Serialize)]
struct Diff {
    op: Op,
    source: Option<Vec<String>>,
    target: Option<Vec<String>>,
    changed: Vec<usize>,
    sql: String,
    abbreviated: bool,
}

fn common(a: &Table, b: &Table) -> Columns {
    let mut columns = vec![];
    let mut skipped = vec![];
    for c in &a.columns {
        if c.generated.is_empty() && b.column(&c.name).is_some_and(|d| d.generated.is_empty() && c.ty.eq_ignore_ascii_case(&d.ty)) {
            columns.push(c.name.clone());
        } else {
            skipped.push(c.name.clone());
        }
    }
    skipped.extend(b.columns.iter().filter(|c| a.column(&c.name).is_none()).map(|c| c.name.clone()));
    let target_keys = b.keys();
    let keys = a
        .keys()
        .into_iter()
        .filter(|k| {
            k.iter().all(|name| columns.contains(name))
                && target_keys.iter().any(|tk| tk.len() == k.len() && k.iter().all(|name| tk.contains(name)))
        })
        .collect();
    Columns { keys, columns, skipped }
}

pub(super) async fn columns(src: &mut Site<'_>, dst: &mut Site<'_>, pair: &Pair) -> Result<Output> {
    let a = src.table(&pair.name).await?;
    let b = dst.table(&pair.target).await?;
    Ok(Output::Columns(common(&a, &b)))
}

type ByKey = BTreeMap<Vec<u8>, Row>;

fn match_rows(rows: Vec<Row>, key: &[usize]) -> Result<ByKey> {
    let mut indexed = ByKey::new();
    for row in rows {
        let mut parts = Vec::with_capacity(key.len());
        for i in key {
            let value = row.get(*i).context("tools:column")?;
            ensure!(*value != Param::Null, "tools:nullKey");
            parts.push(value);
        }
        let id = serde_json::to_vec(&parts)?;
        ensure!(id.len() <= 16384, "tools:largeKey");
        ensure!(indexed.insert(id, row).is_none(), "tools:duplicateKey");
    }
    Ok(indexed)
}

struct Change<'a> {
    op: Op,
    source: Option<&'a Row>,
    target: Option<&'a Row>,
    changed: Vec<usize>,
}

fn differences<'a>(a: &'a ByKey, b: &'a ByKey) -> (usize, Vec<Change<'a>>) {
    let mut changes = Vec::new();
    let mut equal = 0;
    for key in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
        let source = a.get(key);
        let target = b.get(key);
        let (op, changed) = match (source, target) {
            (Some(x), Some(y)) if x == y => {
                equal += 1;
                continue;
            }
            (Some(x), Some(y)) => (Op::Update, x.iter().zip(y).enumerate().filter_map(|(i, (v, w))| (v != w).then_some(i)).collect()),
            (Some(_), None) => (Op::Insert, vec![]),
            (None, Some(_)) => (Op::Delete, vec![]),
            _ => unreachable!(),
        };
        changes.push(Change { op, source, target, changed });
    }
    (equal, changes)
}

fn display(e: Engine, cell: &Param, abbreviated: &mut bool) -> String {
    match cell {
        Param::Text(s) if s.chars().nth(256).is_some() => {
            *abbreviated = true;
            let head = s.chars().take(256).collect::<String>();
            format!("{}… ({} B)", rows::literal(e, &Param::Text(head)), s.len())
        }
        Param::Bytes(b) if b.len() > 64 => {
            *abbreviated = true;
            format!("{}… ({} B)", rows::literal(e, &Param::Bytes(b[..64].to_vec())), b.len())
        }
        _ => rows::literal(e, cell),
    }
}

struct Layout<'a> {
    engine: Engine,
    dst: &'a Table,
    columns: &'a [String],
    keys: &'a [usize],
}

impl Layout<'_> {
    /// Both the display text and the bound command use the same columns and predicates.
    fn plan(&self, change: &Change<'_>, preview: bool) -> Result<(String, Row, bool)> {
        let e = self.engine;
        let mut params = Row::new();
        let mut abbreviated = false;
        let mut bind = |i: usize, v: &Param| -> Result<String> {
            if preview {
                return Ok(display(e, v, &mut abbreviated));
            }
            params.push(v.clone());
            rows::bind(e, self.dst, &self.columns[i], params.len())
        };
        let table = qualified(e, &self.dst.at);
        let mut sql = match change.op {
            Op::Insert => {
                let mut sql = rows::insert_prefix(e, self.dst, self.columns);
                let values =
                    change.source.context("tools:selection")?.iter().enumerate().map(|(i, v)| bind(i, v)).collect::<Result<Vec<_>>>()?;
                sql.push_str(&format!("({})", values.join(", ")));
                sql
            }
            Op::Update => {
                let values = change.source.context("tools:selection")?;
                let mut sets = vec![];
                for &i in &change.changed {
                    ensure!(!self.keys.contains(&i), "tools:key");
                    let s = bind(i, &values[i])?;
                    sets.push(format!("{} = {s}", ident(e, &self.columns[i])));
                }
                format!("UPDATE {table} SET {}", sets.join(", "))
            }
            Op::Delete => format!("DELETE FROM {table}"),
        };
        if change.op != Op::Insert {
            let before = change.target.context("tools:selection")?;
            ensure!(!self.keys.is_empty(), "tools:noKey");
            let mut predicates = vec![];
            for &i in self.keys {
                let s = bind(i, &before[i])?;
                predicates.push(format!("{} = {s}", ident(e, &self.columns[i])));
            }
            sql.push_str(" WHERE ");
            sql.push_str(&predicates.join(" AND "));
        }
        Ok((sql, params, abbreviated))
    }
}

/// A target-only row may still exist outside the source filter. Also ask
/// the server to resolve its key using its own collation, since bytewise
/// comparison can classify case variants as two different records.
async fn verify_deletes(
    job: &Job,
    src: &mut Site<'_>,
    table: &Table,
    layout: &Layout<'_>,
    changes: &[Change<'_>],
    selected: &BTreeSet<usize>,
) -> Result<()> {
    let e = src.engine;
    let name = qualified(e, &table.at);
    let mut predicates = vec![];
    for i in selected {
        let change = &changes[*i];
        if change.op != Op::Delete {
            continue;
        }
        let row = change.target.context("tools:selection")?;
        let terms =
            layout.keys.iter().map(|&k| format!("{} = {}", ident(e, &layout.columns[k]), rows::literal(e, &row[k]))).collect::<Vec<_>>();
        predicates.push(format!("({})", terms.join(" AND ")));
    }
    for group in predicates.chunks(100) {
        let sql = format!("SELECT 1 FROM {name} WHERE {}", group.join(" OR "));
        let result = job.read(src.db.query_limited(&sql, 1)).await?;
        ensure!(result.rows.is_empty(), "tools:sourceKeyExists");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn compute(
    job: &Job,
    src: &mut Site<'_>,
    dst: &mut Site<'_>,
    a: &Table,
    b: &Table,
    options: &Options,
    left: ByKey,
    cols: Columns,
    key: Vec<String>,
    positions: &[usize],
    mode: Mode,
) -> Result<Output> {
    let e = src.engine;
    // Include target-only and excluded fields in the concurrency check for
    // deletion. A change to an ignored field must not make an update dirty,
    // but deleting the record would discard that field as well.
    let mut projection = cols.columns.clone();
    projection.extend(b.columns.iter().filter(|c| c.generated.is_empty() && !cols.columns.contains(&c.name)).map(|c| c.name.clone()));
    let write = matches!(mode, Mode::Apply(_));
    let sql = rows::select(e, b, &projection, &options.filters, write, Some(rows::MAX_COMPARE + 1))?;
    let mut right = match_rows(rows::collect(job, &mut dst.db, &sql, &b.at.name, "target").await?, positions)?;
    if write {
        // The SELECT above holds the target table and row locks. Recheck
        // metadata under those locks before trusting the preliminary keys.
        let current = job.read(dst.table(&b.at.name)).await?;
        ensure!(fingerprint(src, dst, b)? == fingerprint(src, dst, current)?, "tools:stale");
    }
    let mut deleted_extras = vec![];
    if projection.len() > cols.columns.len() {
        for (id, row) in &mut right {
            if left.contains_key(id) {
                row.truncate(cols.columns.len());
            } else {
                deleted_extras.push(row.split_off(cols.columns.len()));
            }
        }
    }
    let (equal, changes) = differences(&left, &right);
    if matches!(mode, Mode::Summary) {
        let mut summary = Summary { equal, key, skipped: cols.skipped, ..Default::default() };
        for c in changes {
            match c.op {
                Op::Insert => summary.insert += 1,
                Op::Update => summary.update += 1,
                Op::Delete => summary.delete += 1,
            }
        }
        return Ok(Output::Overview(vec![summary]));
    }
    let layout = Layout { engine: e, dst: b, columns: &cols.columns, keys: positions };
    let stamp = fingerprint(
        src,
        dst,
        (a, b, options, &key, &cols.columns, left.values().collect::<Vec<_>>(), right.values().collect::<Vec<_>>(), deleted_extras),
    )?;
    job.check()?;
    if let Mode::Apply(Apply { stamp: expected, selected, allow_delete }) = mode {
        ensure!(stamp == expected, "tools:stale");
        let count = selected.len();
        let indices: BTreeSet<usize> = selected.into_iter().collect();
        ensure!(count > 0 && indices.len() == count && indices.last().is_some_and(|i| *i < changes.len()), "tools:selection");
        ensure!(allow_delete || indices.iter().all(|i| changes[*i].op != Op::Delete), "tools:delete");
        verify_deletes(job, src, a, &layout, &changes, &indices).await?;
        let insert = indices.iter().any(|i| changes[*i].op == Op::Insert);
        let identity =
            insert && e == Engine::Sqlserver && b.columns.iter().any(|c| !c.identity.is_empty() && cols.columns.contains(&c.name));
        if identity {
            dst.db.run(&format!("SET IDENTITY_INSERT {} ON", qualified(e, &b.at)), 0).await?;
        }
        for (n, i) in indices.into_iter().enumerate() {
            if n % 100 == 0 {
                job.report(&b.at.name, n, "apply")?;
            }
            job.check()?;
            let change = &changes[i];
            if change.op == Op::Update {
                ensure!(
                    change.changed.iter().all(|i| b.column(&cols.columns[*i]).is_some_and(|c| c.identity.is_empty())),
                    "tools:identity"
                );
            }
            let (sql, params, _) = layout.plan(change, false)?;
            let affected = tokio::select! {
                _ = job.token.cancelled() => bail!("tools:cancelled"),
                result = dst.db.exec(&sql,params) => result.with_context(|| format!("#{}",i+1))?,
            };
            ensure!(affected == 1, "tools:affected · #{} ({affected})", i + 1);
        }
        if identity {
            dst.db.run(&format!("SET IDENTITY_INSERT {} OFF", qualified(e, &b.at)), 0).await?;
        }
        Ok(Output::Done { rows: count })
    } else {
        let mut rows = Vec::new();
        let mut bytes = 0;
        for change in changes {
            let (sql, _, mut abbreviated) = layout.plan(&change, true)?;
            bytes += sql.len();
            let mut show = |r: &Row| {
                r.iter()
                    .map(|v| {
                        let s = display(e, v, &mut abbreviated);
                        bytes += s.len() + 8;
                        s
                    })
                    .collect()
            };
            let source = change.source.map(&mut show);
            let target = change.target.map(&mut show);
            ensure!(bytes <= 16 * 1024 * 1024, "tools:limit");
            rows.push(Diff { op: change.op, source, target, changed: change.changed, sql, abbreviated });
        }
        Ok(Output::Data(Comparison { stamp, columns: cols.columns, skipped: cols.skipped, key, equal, rows }))
    }
}

pub(super) async fn compare(job: &Job, src: &mut Site<'_>, dst: &mut Site<'_>, pair: Pair, options: Options, mode: Mode) -> Result<Output> {
    let a = job.read(src.table(&pair.name)).await?;
    let b = job.read(dst.table(&pair.target)).await?;
    let e = src.engine;
    let write = matches!(mode, Mode::Apply(_));
    if write {
        dst.writable()?;
        b.transactional(e)?;
    }
    let mut cols = common(&a, &b);
    let key = if options.key.is_empty() { cols.keys.first().context("tools:noKey")?.clone() } else { options.key.clone() };
    ensure!(cols.keys.contains(&key), "tools:key");
    ensure!(options.exclude.iter().all(|c| cols.columns.contains(c) && !key.contains(c)), "tools:key");
    ensure!(options.filters.iter().all(|f| cols.columns.contains(&f.column)), "tools:filter");
    cols.columns.retain(|c| !options.exclude.contains(c));
    cols.skipped.extend(options.exclude.clone());
    let positions = key.iter().map(|c| cols.columns.iter().position(|n| n == c).context("tools:key")).collect::<Result<Vec<_>>>()?;
    let sql = rows::select(e, &a, &cols.columns, &options.filters, false, Some(rows::MAX_COMPARE + 1))?;
    let left = match_rows(rows::collect(job, &mut src.db, &sql, &a.at.name, "source").await?, &positions)?;
    if write {
        job.check()?;
        dst.begin().await?;
    }
    let result = compute(job, src, dst, &a, &b, &options, left, cols, key, &positions, mode).await;
    if write {
        let result = result.and_then(|o| match o {
            Output::Done { rows } => Ok(rows),
            _ => bail!("tools:selection"),
        });
        dst.finish(job, result).await
    } else {
        result
    }
}
