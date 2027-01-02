//! Table copies and SQL/document exports. Each copy is independently
//! confirmed. INSERT never replaces a row; one conflict rolls back the
//! table. File output is staged beside its destination and published last.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufWriter, Write};
use std::path::Path;

use super::{
    dictionary, distinct, fingerprint, ident, qualified,
    rows::{self, Filter, Row},
    schema, Engine, Job, Output, Pair, Site, Table,
};
use crate::db::{dialect, sql::SqlConn, sqltext};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopyOptions {
    pub create: bool,
    pub data: bool,
    /// With `create`: an existing target is dropped first (`replace.rs`).
    #[serde(default)]
    pub replace: bool,
    #[serde(default)]
    pub filters: Vec<Filter>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    Sql,
    Markdown,
    Html,
    Xlsx,
}

#[derive(Debug, Deserialize)]
pub struct ExportOptions {
    pub format: Format,
    #[serde(default)]
    pub structure: bool,
    #[serde(default)]
    pub data: bool,
    #[serde(default)]
    pub english: bool,
    #[serde(default)]
    pub filters: Vec<Filter>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub(super) stamp: String,
    /// The target's own name (MySQL fills a replacement under a temporary one).
    #[serde(skip)]
    name: String,
    /// Replacing an existing target: the statement that drops it, and the rows it holds.
    pub(super) drop: Option<String>,
    discarded: usize,
    pub(super) ddl: Vec<String>,
    query: String,
    columns: Vec<String>,
    rows: usize,
    identity: bool,
    pub(super) parents: Vec<String>,
}

fn writable_columns(t: &Table) -> Vec<String> {
    t.columns.iter().filter(|c| c.generated.is_empty()).map(|c| c.name.clone()).collect()
}

fn compatible(src: &Table, dst: &Table, columns: &[String]) -> Result<()> {
    for n in columns {
        let a = src.column(n).context("tools:column")?;
        let b = dst.column(n).with_context(|| format!("tools:incompatible · {n}"))?;
        ensure!(a.ty.eq_ignore_ascii_case(&b.ty) && b.generated.is_empty(), "tools:incompatible · {n}");
    }
    for c in &dst.columns {
        ensure!(
            columns.contains(&c.name) || c.nullable || c.default.is_some() || !c.identity.is_empty() || !c.generated.is_empty(),
            "tools:required · {}",
            c.name
        );
    }
    Ok(())
}

async fn insert(db: &mut SqlConn, e: Engine, t: &Table, columns: &[String], batch: &mut Vec<Row>) -> Result<()> {
    let mut sql = rows::insert_prefix(e, t, columns);
    let mut params = Row::new();
    let count = batch.len();
    for (r, row) in batch.drain(..).enumerate() {
        ensure!(row.len() == columns.len(), "tools:column");
        if r > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        for (i, (v, name)) in row.into_iter().zip(columns).enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            params.push(v);
            sql.push_str(&rows::bind(e, t, name, params.len())?);
        }
        sql.push(')');
    }
    let n = db.exec(&sql, params).await?;
    ensure!(n == count as u64, "tools:affected · {n}/{count}");
    Ok(())
}

fn has_identity(t: &Table) -> bool {
    t.columns.iter().any(|c| !c.identity.is_empty())
}

/// Only new owned sequences are adjusted. Never rewind or change an
/// existing sequence owned by another writer on an append.
fn reset_new_sequences(t: &Table) -> Vec<String> {
    let e = Engine::Postgres;
    let table = qualified(e, &t.at);
    t.columns
        .iter()
        .filter(|c| !c.identity.is_empty())
        .map(|c| {
            let n = ident(e, &c.name);
            format!(
                "SELECT pg_catalog.setval(pg_catalog.pg_get_serial_sequence({}, {}), MAX({n}), true) FROM {table} HAVING MAX({n}) >= 1",
                dialect::string(e, &table),
                dialect::string(e, &c.name)
            )
        })
        .collect()
}

pub(super) async fn pipe(
    job: &Job,
    src: &mut Site<'_>,
    dst: &mut Site<'_>,
    table: &Table,
    plan: &Plan,
    options: &CopyOptions,
) -> Result<usize> {
    let e = dst.engine;
    let columns = &plan.columns;
    ensure!(!columns.is_empty(), "tools:column");
    let name = qualified(e, &table.at);
    if e == Engine::Sqlserver && plan.identity {
        dst.db.run(&format!("SET IDENTITY_INSERT {name} ON"), 0).await?;
    }
    let max_params = match e {
        Engine::Sqlserver => 2000,
        Engine::Sqlite => 30000,
        _ => 60000,
    };
    let batch_size = (max_params / columns.len()).clamp(1, 250);
    let to = &mut dst.db;
    let rows = rows::scan(&mut src.db, &plan.query, &job.token, |mut rx| async move {
        let mut count = 0;
        let mut batch = Vec::new();
        let mut bytes = 0;
        while let Some(row) = rx.recv().await {
            bytes += rows::size(&row);
            batch.push(row);
            if batch.len() >= batch_size || bytes >= 2 * 1024 * 1024 {
                job.check()?;
                count += batch.len();
                insert(to, e, table, columns, &mut batch).await.with_context(|| format!("{} · #{count}", plan.name))?;
                job.report(&plan.name, count, "copy")?;
                bytes = 0;
            }
        }
        if !batch.is_empty() {
            count += batch.len();
            insert(to, e, table, columns, &mut batch).await?;
        }
        Ok(count)
    })
    .await?;
    // A replaced table is whatever the source held when it was read, even if rows arrived since.
    ensure!(options.replace || rows == plan.rows, "tools:stale");
    if e == Engine::Sqlserver && plan.identity {
        dst.db.run(&format!("SET IDENTITY_INSERT {name} OFF"), 0).await?;
    }
    if e == Engine::Postgres && options.create && rows > 0 {
        for sql in reset_new_sequences(table) {
            dst.db.run(&sql, 0).await?;
        }
    }
    job.report(&plan.name, rows, "copy")?;
    Ok(rows)
}

/// Definitions are obtained from the catalog, never from the client.
/// Refuse multiple statements even for an untrusted source server.
pub(super) fn single_ddl(e: Engine, sql: &str) -> Result<()> {
    ensure!(sqltext::split(sql, e).len() == 1 && sqltext::classify(sql, e).kind == sqltext::Kind::Ddl, "tools:catalog");
    Ok(())
}

pub(super) async fn run_ddl(job: &Job, dst: &mut Site<'_>, statements: &[String]) -> Result<()> {
    for sql in statements {
        job.check()?;
        single_ddl(dst.engine, sql)?;
        dst.db.run(sql, 0).await?;
    }
    Ok(())
}

/// Open the table in the write transaction before relying on its engine
/// or columns. Keep a metadata lock until commit (SQLite uses IMMEDIATE).
pub(super) async fn verify_target(job: &Job, dst: &mut Site<'_>, expected: &Table, created: bool) -> Result<()> {
    let e = dst.engine;
    let name = qualified(e, &expected.at);
    let hint = if e == Engine::Sqlserver { " WITH (UPDLOCK, HOLDLOCK)" } else { "" };
    let sql = format!("SELECT 1 FROM {name}{hint} WHERE 1=0");
    job.read(dst.db.query(&sql)).await?;
    let actual = job.read(super::catalog::read(&mut dst.db, e, expected.at.clone(), expected.comment.clone())).await?;
    actual.transactional(e)?;
    if !created {
        ensure!(
            actual.columns == expected.columns
                && actual.indexes == expected.indexes
                && actual.foreign_keys == expected.foreign_keys
                && actual.checks == expected.checks,
            "tools:copyTargetChanged"
        );
    } else {
        ensure!(writable_columns(&actual) == writable_columns(expected), "tools:copyTargetChanged");
    }
    Ok(())
}

pub(super) struct Prepared {
    pub plan: Plan,
    pub target: Table,
    /// Replacing: the selected tables whose foreign keys reference the old target.
    pub children: Vec<String>,
}

async fn count(job: &Job, db: &mut SqlConn, sql: &str) -> Result<usize> {
    let set = job.read(db.query(sql)).await?;
    Ok(set.texts(0).first().context("tools:catalog")?.parse()?)
}

pub(super) async fn prepare(job: &Job, src: &mut Site<'_>, dst: &mut Site<'_>, pair: &Pair, options: &CopyOptions) -> Result<Prepared> {
    distinct(src, dst, pair)?;
    dst.writable()?;
    let e = src.engine;
    ensure!(options.create || options.data, "tools:content");
    let a = job.read(src.table(&pair.name)).await?;
    let b = job.read(dst.maybe_table(&pair.target)).await?;
    if options.create {
        ensure!(b.is_none() || options.replace, "tools:exists · {}", pair.target);
    } else {
        ensure!(b.is_some(), "tools:missing · {}", pair.target);
    }
    let at = dst.at.table(&pair.target);
    let mut new_table = a.clone();
    new_table.at = at.clone();
    let target = b.as_ref().filter(|_| !options.create).unwrap_or(&new_table);
    let columns = writable_columns(&a);
    if options.data {
        compatible(&a, target, &columns)?;
        target.transactional(e)?;
    }
    let ddl = if options.create { schema::create(e, &a, &at)? } else { vec![] };
    let mut query = String::new();
    let mut rows = 0usize;
    if options.data {
        query = rows::select(e, &a, &columns, &options.filters, false, None)?;
        rows = count(job, &mut src.db, &format!("SELECT COUNT(*) FROM ({query}) AS nexterm_rows")).await?;
    }
    let mut drop = None;
    let mut discarded = 0;
    if b.is_some() && options.replace {
        let name = qualified(e, &at);
        discarded = count(job, &mut dst.db, &format!("SELECT COUNT(*) FROM {name}")).await?;
        drop = Some(format!("DROP TABLE {name}"));
    }
    // A busy source keeps growing. That only matters when the result is added to other rows.
    let proof = fingerprint(src, dst, (&a, &b, &pair, &options, &ddl, (!options.replace).then_some(rows)))?;
    let parents = target.parents().map(str::to_owned).collect();
    let target = target.clone();
    let plan = Plan { stamp: proof, name: pair.target.clone(), drop, discarded, ddl, query, columns, rows, identity: has_identity(&target), parents };
    Ok(Prepared { plan, target, children: vec![] })
}

pub(super) async fn copy(
    job: &Job,
    src: &mut Site<'_>,
    dst: &mut Site<'_>,
    pair: Pair,
    options: CopyOptions,
    stamp: String,
) -> Result<Output> {
    // Dropping goes through `replace::run`, which checks the whole selection first.
    ensure!(!options.replace, "tools:content");
    let Prepared { plan, target, .. } = prepare(job, src, dst, &pair, &options).await?;
    let e = dst.engine;
    ensure!(stamp == plan.stamp, "tools:stale");
    job.check()?;
    // MySQL CREATE TABLE commits independently. Never pretend a rollback
    // undoes it or drop a newly visible object on behalf of a user.
    let mysql_create = e == Engine::Mysql && options.create;
    if mysql_create {
        run_ddl(job, dst, &plan.ddl).await?;
    }
    let result = async {
        dst.begin().await?;
        let work = async {
            if options.create && !mysql_create {
                run_ddl(job, dst, &plan.ddl).await?;
            }
            if !options.data {
                return Ok(0);
            }
            verify_target(job, dst, &target, options.create).await?;
            pipe(job, src, dst, &target, &plan, &options).await
        }
        .await;
        dst.finish(job, work).await
    }
    .await;
    if mysql_create {
        result.context("tools:created")
    } else {
        result
    }
}

fn sql_line(writer: &mut impl Write, e: Engine, sql: &str) -> Result<()> {
    writeln!(writer, "{};", sql.trim_end_matches(';'))?;
    if e == Engine::Sqlserver {
        writeln!(writer, "GO")?;
    }
    Ok(())
}

async fn sql_export(job: &Job, src: &mut Site<'_>, tables: &[Table], options: &ExportOptions, file: &mut std::fs::File) -> Result<usize> {
    ensure!(options.data || options.structure, "tools:content");
    let e = src.engine;
    let mut writer = BufWriter::new(file);
    writeln!(writer, "-- Nexterm · {} · UTF-8", e.name())?;
    if e == Engine::Mysql {
        sql_line(&mut writer, e, "SET @nexterm_old_tz = @@session.time_zone")?;
        sql_line(&mut writer, e, "SET @nexterm_old_mode = @@session.sql_mode")?;
        sql_line(&mut writer, e, super::MYSQL_MODE)?;
        sql_line(&mut writer, e, "SET SESSION time_zone = '+00:00'")?;
    }
    if e == Engine::Postgres {
        sql_line(&mut writer, e, "SET standard_conforming_strings = on")?;
    }
    if options.structure {
        for src_table in tables {
            job.check()?;
            let mut t = src_table.at.clone();
            // Restoring into a different database must not target the source.
            t.database.clear();
            for sql in schema::create(e, src_table, &t)? {
                sql_line(&mut writer, e, &sql)?;
            }
            writeln!(writer)?;
        }
    }
    let mut total = 0;
    if options.data {
        for source in tables {
            let columns = writable_columns(source);
            let sql = rows::select(e, source, &columns, &options.filters, false, None)?;
            let mut t = source.clone();
            t.at.database.clear();
            let name = qualified(e, &t.at);
            let prefix = rows::insert_prefix(e, &t, &columns);
            let identity = e == Engine::Sqlserver && has_identity(&t);
            if identity {
                sql_line(&mut writer, e, &format!("SET IDENTITY_INSERT {name} ON"))?;
            }
            let out = &mut writer;
            let n = rows::scan(&mut src.db, &sql, &job.token, |mut rx| async move {
                let mut count = 0;
                while let Some(row) = rx.recv().await {
                    ensure!(row.len() == columns.len(), "tools:column");
                    let values = row.iter().map(|v| rows::literal(e, v)).collect::<Vec<_>>().join(", ");
                    sql_line(out, e, &format!("{prefix}({values})"))?;
                    count += 1;
                    if count % 500 == 0 {
                        job.report(&source.at.name, count, "export")?;
                    }
                }
                Ok(count)
            })
            .await?;
            if identity {
                sql_line(&mut writer, e, &format!("SET IDENTITY_INSERT {name} OFF"))?;
            }
            if e == Engine::Postgres && options.structure && n > 0 {
                for sql in reset_new_sequences(&t) {
                    sql_line(&mut writer, e, &sql)?;
                }
            }
            total += n;
            job.report(&source.at.name, n, "export")?;
        }
    }
    if e == Engine::Mysql {
        sql_line(&mut writer, e, "SET SESSION time_zone = @nexterm_old_tz")?;
        sql_line(&mut writer, e, "SET SESSION sql_mode = @nexterm_old_mode")?;
    }
    writer.flush()?;
    Ok(total)
}

pub(super) async fn export(job: &Job, src: &mut Site<'_>, names: Vec<String>, path: &str, options: ExportOptions) -> Result<Output> {
    let path = Path::new(path);
    ensure!(!path.is_dir(), "tools:path");
    if src.engine == Engine::Sqlite && path.exists() {
        ensure!(std::fs::canonicalize(path)? != std::fs::canonicalize(&src.pane.ctx.opts.file)?, "tools:path");
    }
    let mut tables = vec![];
    for (i, name) in names.iter().enumerate() {
        job.report(name, i, "schema")?;
        tables.push(job.read(src.table(name)).await?);
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    let rows = match options.format {
        Format::Sql => {
            let ordered = super::relations::ordered(tables)?;
            sql_export(job, src, &ordered, &options, tmp.as_file_mut()).await?
        }
        format => {
            let f = tmp.reopen()?;
            let token = job.token.clone();
            tokio::task::spawn_blocking(move || dictionary::write(f, format, options.english, &tables, &token)).await??;
            0
        }
    };
    job.check()?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(Output::Done { rows })
}
