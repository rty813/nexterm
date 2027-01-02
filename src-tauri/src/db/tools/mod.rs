//! Compare, copy and document tables in connected SQL panes. A job owns its
//! connections: it never borrows an editor transaction, changes its database,
//! or passes credentials or executable statements back from the webview.

mod catalog;
mod data;
pub mod design;
mod dictionary;
mod relations;
mod replace;
mod rows;
mod schema;
mod transfer;

#[cfg(test)]
mod tests;

use std::collections::HashSet;

use anyhow::{ensure, Context, Result};
use ring::digest::{Context as Digest, SHA256};
use serde::{Deserialize, Serialize};
use tauri::{ipc::Channel, State};
use tokio_util::sync::CancellationToken;

use super::config::Engine;
use super::dialect::{self, ident, qualified};
use super::model::{text, TableRef};
use super::sql::SqlConn;
use super::{commands::err, value, PaneDb};
use crate::AppContext;
use catalog::Table;

// mysql_async reads the server's text protocol. Keep quoting consistent
// with dialect::string and preserve explicit zero-valued auto-increment IDs. With ANSI_QUOTES
// (also part of ANSI) SHOW CREATE TABLE quotes names in a way the catalog does not read.
const MYSQL_MODE: &str = "SET SESSION sql_mode = CONCAT_WS(',', NULLIF(TRIM(BOTH ',' FROM REPLACE(REPLACE(REPLACE(CONCAT(',',@@session.sql_mode,','),',NO_BACKSLASH_ESCAPES,',','),',ANSI_QUOTES,',','),',ANSI,',',')), ''), 'STRICT_ALL_TABLES','NO_AUTO_VALUE_ON_ZERO')";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pane_id: String,
    database: String,
    #[serde(default)]
    schema: String,
}

impl Endpoint {
    fn table(&self, name: &str) -> TableRef {
        TableRef { database: self.database.clone(), schema: self.schema.clone(), name: name.to_owned(), kind: "table".into() }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Pair {
    name: String,
    target: String,
    /// Explicit source -> old target column names. Never infer renames.
    #[serde(default)]
    renames: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Action {
    Schema { pairs: Vec<Pair> },
    Columns { pair: Pair },
    Overview { pairs: Vec<Pair> },
    Compare { pair: Pair, options: data::Options },
    Apply { pair: Pair, options: data::Options, stamp: String, selected: Vec<usize>, allow_delete: bool },
    CopyPlan { pairs: Vec<Pair>, options: transfer::CopyOptions },
    Copy { pair: Pair, options: transfer::CopyOptions, stamp: String },
    /// Every table of a plan made with `options.replace`, in one go.
    Replace { pairs: Vec<Pair>, options: transfer::CopyOptions, stamps: Vec<String> },
    Export { names: Vec<String>, path: String, options: transfer::ExportOptions },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    source: Endpoint,
    target: Option<Endpoint>,
    #[serde(flatten)]
    action: Action,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum Output {
    Schema(Vec<schema::Comparison>),
    Columns(data::Columns),
    Overview(Vec<data::Summary>),
    Data(data::Comparison),
    Plans(Vec<transfer::Plan>),
    Done { rows: usize },
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    table: String,
    rows: usize,
    side: &'static str,
}

struct Job {
    token: CancellationToken,
    channel: Option<Channel<Progress>>,
}

impl Job {
    /// Read operations use throwaway connections and can be interrupted at
    /// any time. Never interrupt a commit or report a rollback after commit.
    async fn read<T>(&self, f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            _ = self.token.cancelled() => anyhow::bail!("tools:cancelled"),
            result = f => result,
        }
    }

    fn check(&self) -> Result<()> {
        ensure!(!self.token.is_cancelled(), "tools:cancelled");
        Ok(())
    }

    fn report(&self, name: &str, rows: usize, side: &'static str) -> Result<()> {
        self.check()?;
        if let Some(ch) = &self.channel {
            let _ = ch.send(Progress { table: name.to_string(), rows, side });
        }
        Ok(())
    }
}

/// The list includes views to prevent treating a name occupied by a view
/// as a missing table. Both list and detail failures propagate.
struct Site<'a> {
    pane: &'a PaneDb,
    at: &'a Endpoint,
    engine: Engine,
    db: SqlConn,
    objects: std::collections::BTreeMap<String, (String, String)>,
}

impl<'a> Site<'a> {
    async fn open(pane: &'a PaneDb, at: &'a Endpoint) -> Result<Self> {
        let engine = pane.engine();
        ensure!(matches!(engine, Engine::Mysql | Engine::Postgres | Engine::Sqlite | Engine::Sqlserver), "tools:engine");
        ensure!(!at.database.is_empty() && !at.database.contains('\0'), "tools:scope");
        ensure!(pane.info.schemas == !at.schema.is_empty() && !at.schema.contains('\0'), "tools:scope");
        ensure!(engine != Engine::Sqlite || at.database == "main", "tools:scope");
        let mut db = SqlConn::open(&pane.ctx, &at.database).await?;
        match engine {
            Engine::Sqlite => {
                db.run("PRAGMA foreign_keys = ON", 0).await?;
            }
            Engine::Mysql => {
                // A dedicated connection, with consistent quoting and strict writes.
                db.run(MYSQL_MODE, 0).await?;
                db.run("SET SESSION time_zone = '+00:00'", 0).await?;
                db.run("SET SESSION sql_quote_show_create = 1", 0).await?;
            }
            Engine::Postgres => {
                db.run("SET standard_conforming_strings = on", 0).await?;
                db.run("SET TIME ZONE 'UTC'", 0).await?;
                db.run("SET DateStyle = 'ISO, YMD'", 0).await?;
                db.run("SET IntervalStyle = 'postgres'", 0).await?;
                db.run("SET extra_float_digits = 3", 0).await?;
                db.run("SET bytea_output = 'hex'", 0).await?;
            }
            _ => {}
        }
        if let Some(timeout) = pane.ctx.opts.query_timeout() {
            let ms = timeout.as_millis().min(i32::MAX as u128);
            let sql = match engine {
                Engine::Postgres => format!("SET statement_timeout = {ms}"),
                Engine::Mysql => format!("SET SESSION innodb_lock_wait_timeout = {}", timeout.as_secs().min(1073741824)),
                Engine::Sqlserver => format!("SET LOCK_TIMEOUT {ms}"),
                Engine::Sqlite => format!("PRAGMA busy_timeout = {ms}"),
                _ => unreachable!(),
            };
            db.run(&sql, 0).await?;
        }
        let set = db.query(&dialect::list_tables(engine, &at.database, &at.schema)).await?;
        ensure!(!set.truncated, "tools:catalog");
        let mut objects = std::collections::BTreeMap::new();
        for row in set.rows {
            catalog::complete(&row)?;
            objects.insert(text(row.first()), (text(row.get(1)), text(row.get(2))));
        }
        Ok(Self { pane, at, engine, db, objects })
    }

    fn writable(&self) -> Result<()> {
        ensure!(self.pane.info.editable && !self.pane.ctx.opts.read_only, "tools:readOnly");
        Ok(())
    }

    async fn table(&mut self, name: &str) -> Result<Table> {
        let (kind, comment) = self.objects.get(name).with_context(|| format!("tools:missing · {name}"))?;
        ensure!(kind == "table", "tools:view · {name}");
        catalog::read(&mut self.db, self.engine, self.at.table(name), comment.clone()).await.with_context(|| name.to_owned())
    }

    async fn maybe_table(&mut self, name: &str) -> Result<Option<Table>> {
        if self.objects.contains_key(name) {
            Ok(Some(self.table(name).await?))
        } else {
            Ok(None)
        }
    }

    async fn begin(&mut self) -> Result<()> {
        self.writable()?;
        let sql = if self.engine == Engine::Sqlite { "BEGIN IMMEDIATE" } else { dialect::begin(self.engine) };
        self.db.run(sql, 0).await?;
        Ok(())
    }

    async fn finish(&mut self, job: &Job, result: Result<usize>) -> Result<Output> {
        match result.and_then(|n| job.check().map(|_| n)) {
            Ok(rows) => {
                // Cancellation cannot turn a successful commit into a reported rollback.
                self.db.run(dialect::commit(self.engine), 0).await.context("tools:commit")?;
                Ok(Output::Done { rows })
            }
            Err(e) => {
                self.db.run(dialect::rollback(self.engine), 0).await.with_context(|| format!("tools:rollback · {e:#}"))?;
                Err(e)
            }
        }
    }
}

fn fingerprint(source: &Site<'_>, target: &Site<'_>, details: impl Serialize) -> Result<String> {
    // Stream the serialization into the digest. A binary column can expand
    // considerably in JSON and must not duplicate the whole comparison.
    struct Writer(Digest);
    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = std::io::BufWriter::new(Writer(Digest::new(&SHA256)));
    serde_json::to_writer(
        &mut writer,
        &(source.pane.generation.to_string(), source.at, target.pane.generation.to_string(), target.at, details),
    )?;
    let hash = writer.into_inner().map_err(|e| e.into_error())?.0.finish();
    Ok(value::hex(hash.as_ref()))
}

fn distinct(source: &Site<'_>, target: &Site<'_>, pair: &Pair) -> Result<()> {
    ensure!(!pair.name.is_empty() && !pair.target.trim().is_empty() && !pair.target.contains('\0'), "tools:table");
    let same_name = match target.engine {
        Engine::Postgres => pair.name == pair.target,
        _ => pair.name.eq_ignore_ascii_case(&pair.target),
    };
    if same_name && source.at.database == target.at.database && source.at.schema == target.at.schema {
        let a = &source.pane.ctx.opts;
        let b = &target.pane.ctx.opts;
        let same = if source.engine == Engine::Sqlite {
            std::fs::canonicalize(&a.file)? == std::fs::canonicalize(&b.file)?
        } else {
            source.at.pane_id == target.at.pane_id
                || (a.host.eq_ignore_ascii_case(&b.host) && a.port == b.port && source.pane.ctx.dialer.same_route(&target.pane.ctx.dialer))
        };
        ensure!(!same, "tools:same");
    }
    Ok(())
}

async fn run(job: &Job, from: &PaneDb, to: Option<&PaneDb>, request: Request) -> Result<Output> {
    job.check()?;
    let mut src = job.read(Site::open(from, &request.source)).await?;
    if let Action::Export { names, path, options } = request.action {
        ensure!(!names.is_empty() && names.iter().collect::<HashSet<_>>().len() == names.len(), "tools:table");
        return transfer::export(job, &mut src, names, &path, options).await;
    }
    let to = to.context("tools:target")?;
    ensure!(from.engine() == to.engine(), "tools:engine");
    let mut dst = job.read(Site::open(to, request.target.as_ref().context("tools:target")?)).await?;
    job.check()?;
    match request.action {
        Action::Schema { pairs } => job.read(schema::compare(job, &mut src, &mut dst, pairs)).await,
        Action::Columns { pair } => job.read(data::columns(&mut src, &mut dst, &pair)).await,
        Action::Overview { pairs } => job.read(data::overview(job, &mut src, &mut dst, pairs)).await,
        Action::Compare { pair, options } => data::compare(job, &mut src, &mut dst, pair, options, data::Mode::Preview).await,
        Action::Apply { pair, options, stamp, selected, allow_delete } => {
            distinct(&src, &dst, &pair)?;
            let apply = data::Apply { stamp, selected, allow_delete };
            data::compare(job, &mut src, &mut dst, pair, options, data::Mode::Apply(apply)).await
        }
        Action::CopyPlan { pairs, options } if options.replace => {
            let list = replace::plan(job, &mut src, &mut dst, &pairs, &options).await?;
            Ok(Output::Plans(list.into_iter().map(|p| p.plan).collect()))
        }
        Action::CopyPlan { pairs, options } => {
            let mut plans = Vec::with_capacity(pairs.len());
            let mut names = HashSet::new();
            ensure!(!pairs.is_empty(), "tools:table");
            for (i, pair) in pairs.into_iter().enumerate() {
                ensure!(names.insert(pair.target.clone()), "tools:table");
                job.report(&pair.name, i, "schema")?;
                let preview = transfer::prepare(job, &mut src, &mut dst, &pair, &options).await?;
                plans.push(preview.plan);
            }
            Ok(Output::Plans(plans))
        }
        Action::Copy { pair, options, stamp } => transfer::copy(job, &mut src, &mut dst, pair, options, stamp).await,
        Action::Replace { pairs, options, stamps } => replace::run(job, &mut src, &mut dst, pairs, options, stamps).await,
        Action::Export { .. } => unreachable!(),
    }
}

#[tauri::command]
pub async fn db_tools(ctx: State<'_, AppContext>, request: Request, exec_id: String, channel: Channel<Progress>) -> Result<Output, String> {
    if let Action::Export { path, .. } = &request.action {
        if let Ok(file) = std::fs::canonicalize(path) {
            for (_, pane) in ctx.databases.statuses() {
                if pane.engine == "sqlite" && std::fs::canonicalize(pane.target).is_ok_and(|p| p == file) {
                    return Err("tools:fileConflict".into());
                }
            }
        }
    }
    let src = ctx.databases.get(&request.source.pane_id)?;
    let dst = request.target.as_ref().map(|at| ctx.databases.get(&at.pane_id)).transpose()?;
    let job = Job { token: src.register(&exec_id), channel: Some(channel) };
    let operation = run(&job, &src, dst.as_deref(), request);
    tokio::pin!(operation);
    let target_lifetime = dst.as_ref().unwrap_or(&src).disconnected.clone();
    let result = tokio::select! {
        biased;
        _ = src.disconnected.cancelled() => { job.token.cancel(); operation.await }
        _ = target_lifetime.cancelled() => { job.token.cancel(); operation.await }
        result = &mut operation => result,
    };
    src.unregister(&exec_id);
    result.map_err(err)
}
