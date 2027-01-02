//! "Drop the targets first": recreate the selected tables from the source, so nothing of the
//! old targets is left. SQLite, PostgreSQL and SQL Server drop, create and fill every table in
//! one transaction. MySQL commits each DDL statement, so the new tables are filled under
//! temporary names and all swapped in by a single RENAME once their data is complete.
use std::collections::{HashMap, HashSet};

use anyhow::{bail, ensure, Context, Result};

use super::transfer::{self, CopyOptions, Prepared};
use super::{catalog, ident, qualified, relations, text, Engine, Job, Output, Pair, Site, Table, TableRef};

/// Plan every table together: what may be dropped, and whether the new foreign keys have a
/// parent, depends on the whole selection.
pub(super) async fn plan(
    job: &Job,
    src: &mut Site<'_>,
    dst: &mut Site<'_>,
    pairs: &[Pair],
    options: &CopyOptions,
) -> Result<Vec<Prepared>> {
    let e = dst.engine;
    ensure!(!pairs.is_empty() && options.create, "tools:content");
    let targets = pairs.iter().map(|p| p.target.as_str()).collect::<HashSet<_>>();
    ensure!(targets.len() == pairs.len(), "tools:table");
    // One server under two names (localhost and its address, a tunnel) would lose the source.
    let fold = |s: &str| if e == Engine::Postgres { s.to_owned() } else { s.to_lowercase() };
    let sources = pairs.iter().map(|p| fold(&p.name)).collect::<HashSet<_>>();
    if src.at.database == dst.at.database
        && src.at.schema == dst.at.schema
        && targets.iter().any(|t| sources.contains(&fold(t)))
        && job.read(same_server(src, dst)).await?
    {
        bail!("tools:same");
    }
    let mut list: Vec<Prepared> = Vec::with_capacity(pairs.len());
    for (i, pair) in pairs.iter().enumerate() {
        job.report(&pair.name, i, "schema")?;
        let mut item = transfer::prepare(job, src, dst, pair, options).await?;
        if item.plan.drop.is_some() {
            for (namespace, child) in job.read(relations::inbound(&mut dst.db, e, &item.target.at)).await? {
                let local = namespace.is_empty() || namespace == if e == Engine::Mysql { &*dst.at.database } else { &*dst.at.schema };
                ensure!(local && targets.contains(child.as_str()), "tools:referenced · {} ← {child}", pair.target);
                if child != pair.target {
                    item.children.push(child);
                }
            }
        }
        for parent in &item.plan.parents {
            ensure!(
                targets.contains(parent.as_str()) || dst.objects.contains_key(parent),
                "tools:parentMissing · {} → {parent}",
                pair.target
            );
        }
        list.push(item);
    }
    drop_order(&list)?;
    Ok(list)
}

/// Referencing tables before the tables they reference, by the old targets' foreign keys.
fn drop_order(list: &[Prepared]) -> Result<Vec<usize>> {
    let index = list.iter().enumerate().map(|(i, p)| (p.target.at.name.as_str(), i)).collect::<HashMap<_, _>>();
    let mut left =
        list.iter().map(|p| p.children.iter().filter_map(|c| index.get(c.as_str()).copied()).collect::<HashSet<_>>()).collect::<Vec<_>>();
    let mut waiting = (0..list.len()).collect::<Vec<_>>();
    let mut order = Vec::with_capacity(list.len());
    while !waiting.is_empty() {
        let (ready, rest): (Vec<_>, Vec<_>) = waiting.iter().partition(|i| left[**i].is_empty());
        ensure!(!ready.is_empty(), "tools:cycle");
        for set in &mut left {
            set.retain(|c| !ready.contains(c));
        }
        order.extend(ready);
        waiting = rest;
    }
    Ok(order)
}

async fn same_server(src: &mut Site<'_>, dst: &mut Site<'_>) -> Result<bool> {
    if dst.engine == Engine::Sqlite {
        return Ok(std::fs::canonicalize(&src.pane.ctx.opts.file)? == std::fs::canonicalize(&dst.pane.ctx.opts.file)?);
    }
    Ok(identity(src).await? == identity(dst).await?)
}

/// What tells one running server from another, whatever address it was reached at.
async fn identity(site: &mut Site<'_>) -> Result<String> {
    let set = match site.engine {
        Engine::Postgres => site.db.query("SELECT pg_postmaster_start_time()::text").await?,
        Engine::Sqlserver => {
            site.db
                .query(
                    "SELECT CONCAT(CONVERT(nvarchar(256),SERVERPROPERTY('ServerName')),'|', \
                     (SELECT CONVERT(varchar(40),create_date,126) FROM sys.databases WHERE name='tempdb'),'|', \
                     (SELECT CONVERT(varchar(40),create_date,126) FROM sys.databases WHERE database_id=DB_ID()))",
                )
                .await?
        }
        // MariaDB has no server_uuid.
        _ => match site.db.query("SELECT CONCAT_WS('|',@@server_uuid,@@hostname,@@port)").await {
            Ok(set) => set,
            Err(_) => site.db.query("SELECT CONCAT_WS('|',@@hostname,@@port,@@datadir,@@version)").await?,
        },
    };
    Ok(text(set.rows.first().context("tools:catalog")?.first()))
}

pub(super) async fn run(
    job: &Job,
    src: &mut Site<'_>,
    dst: &mut Site<'_>,
    pairs: Vec<Pair>,
    options: CopyOptions,
    stamps: Vec<String>,
) -> Result<Output> {
    ensure!(options.replace, "tools:content");
    let list = plan(job, src, dst, &pairs, &options).await?;
    ensure!(list.iter().map(|p| &p.plan.stamp).eq(stamps.iter()), "tools:stale");
    // Parents first: a table created before the one it references would fail halfway.
    for (i, item) in list.iter().enumerate() {
        let later = list[i + 1..].iter().any(|p| item.plan.parents.contains(&p.target.at.name));
        ensure!(!later, "tools:cycle");
    }
    let order = drop_order(&list)?;
    job.check()?;
    // Another session's open transaction on a target must not block the drop indefinitely.
    let patience = match dst.engine {
        Engine::Postgres => "SET lock_timeout = '30s'",
        Engine::Mysql => "SET SESSION lock_wait_timeout = 30",
        Engine::Sqlserver => "SET LOCK_TIMEOUT 30000",
        _ => "PRAGMA busy_timeout = 30000",
    };
    dst.db.run(patience, 0).await?;
    if dst.engine == Engine::Mysql {
        return swap(job, src, dst, &list, &options, &order).await;
    }
    dst.begin().await?;
    let work = async {
        for i in order {
            transfer::run_ddl(job, dst, list[i].plan.drop.as_slice()).await?;
        }
        let mut rows = 0;
        for item in &list {
            transfer::run_ddl(job, dst, &item.plan.ddl).await?;
            if options.data {
                transfer::verify_target(job, dst, &item.target, true).await?;
                rows += transfer::pipe(job, src, dst, &item.target, &item.plan, &options).await?;
            }
        }
        Ok(rows)
    }
    .await;
    dst.finish(job, work).await
}

/// One selected table while it is filled under a temporary name. Foreign keys and checks get
/// temporary names too: MySQL wants them unique in the database, and the old table has them.
struct Stage {
    table: Table,
    /// Statements that give the constraints their own names once the old table is gone.
    rename: Vec<String>,
}

fn stage(target: &Table, name: &str, mariadb: bool) -> Result<(Stage, String)> {
    let e = Engine::Mysql;
    let (_, entries, tail) = catalog::parts(e, target.native.as_deref().context("tools:catalog")?)?;
    let t = qualified(e, &target.at);
    let mut rename = vec![];
    let mut body = vec![];
    for entry in entries {
        let Some((constraint, def)) = named_constraint(entry) else {
            body.push(entry.to_owned());
            continue;
        };
        if def.starts_with("FOREIGN KEY") {
            let i = target.foreign_keys.iter().position(|k| constraint == ident(e, &k.name)).context("tools:catalog")?;
            rename.push(format!("ALTER TABLE {t} DROP FOREIGN KEY {}, ADD {entry}", ident(e, &format!("{name}_f{i}"))));
        } else if mariadb {
            // Check names belong to their table there.
            body.push(entry.to_owned());
        } else {
            let temporary = ident(e, &format!("{name}_c{}", rename.len()));
            body.push(format!("CONSTRAINT {temporary} {def}"));
            rename.push(format!("ALTER TABLE {t} DROP CHECK {temporary}, ADD {entry}"));
        }
    }
    let mut table = target.clone();
    table.at.name = name.to_owned();
    let sql = format!("CREATE TABLE {} (\n  {}\n) {tail}", qualified(e, &table.at), body.join(",\n  "));
    Ok((Stage { table, rename }, sql))
}

/// "CONSTRAINT `name` definition" as SHOW CREATE TABLE writes it: the quoted name and the rest.
fn named_constraint(entry: &str) -> Option<(&str, &str)> {
    let rest = entry.strip_prefix("CONSTRAINT `")?;
    let mut i = 0;
    loop {
        i += rest[i..].find('`')? + 1;
        if !rest[i..].starts_with('`') {
            break;
        }
        i += 1;
    }
    Some((&entry["CONSTRAINT ".len()..entry.len() - rest.len() + i], rest[i..].trim_start()))
}

async fn swap(
    job: &Job,
    src: &mut Site<'_>,
    dst: &mut Site<'_>,
    list: &[Prepared],
    options: &CopyOptions,
    order: &[usize],
) -> Result<Output> {
    let e = Engine::Mysql;
    let tag = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
    let named = |kind: &str, i: usize| format!("_nexterm_{kind}_{tag}_{i}");
    let at = |t: &TableRef, name: String| qualified(e, &TableRef { name, ..t.clone() });
    let version = dst.db.query("SELECT VERSION()").await?;
    let mariadb = text(version.rows.first().and_then(|r| r.first())).to_lowercase().contains("mariadb");
    let mut stages: Vec<Stage> = vec![];
    let work = async {
        let mut rows = 0;
        for (i, item) in list.iter().enumerate() {
            let (stage, sql) = stage(&item.target, &named("new", i), mariadb)?;
            stages.push(stage);
            let table = &stages[i].table;
            transfer::run_ddl(job, dst, &[sql]).await?;
            if options.data {
                dst.begin().await?;
                let filled = async {
                    transfer::verify_target(job, dst, table, true).await?;
                    transfer::pipe(job, src, dst, table, &item.plan, options).await
                }
                .await;
                if let Output::Done { rows: n } = dst.finish(job, filled).await? {
                    rows += n;
                }
            }
        }
        // Rows that do not fit a parent, above all one that is not replaced, must be found
        // while the old tables are still there.
        for stage in &stages {
            let at = &stage.table.at;
            for (n, k) in stage.table.foreign_keys.iter().enumerate() {
                let staged = list.iter().position(|p| k.local() && p.target.at.name == k.parent).map(|i| named("new", i));
                let def = k.definition_to(e, at, staged.as_deref().unwrap_or(&k.parent));
                let sql = format!("ALTER TABLE {} ADD CONSTRAINT {} {def}", qualified(e, at), ident(e, &format!("{}_f{n}", at.name)));
                transfer::run_ddl(job, dst, &[sql]).await.with_context(|| format!("tools:foreignRows · {}", k.name))?;
            }
        }
        let mut renames = vec![];
        for (i, item) in list.iter().enumerate() {
            let t = &item.target.at;
            if item.plan.drop.is_some() {
                renames.push(format!("{} TO {}", qualified(e, t), at(t, named("old", i))));
            }
            renames.push(format!("{} TO {}", qualified(e, &stages[i].table.at), qualified(e, t)));
        }
        transfer::run_ddl(job, dst, &[format!("RENAME TABLE {}", renames.join(", "))]).await?;
        Ok(rows)
    }
    .await;
    let rows = match work {
        Ok(rows) => rows,
        Err(err) => {
            // The targets are untouched. Only the tables created above are removed.
            for s in stages.iter().rev() {
                let name = &s.table.at.name;
                let sql = format!("DROP TABLE IF EXISTS {}", qualified(e, &s.table.at));
                dst.db.run(&sql, 0).await.with_context(|| format!("tools:stageLeft · {name} · {err:#}"))?;
            }
            return Err(err);
        }
    };
    // The new tables are in place: finish even when cancelled now.
    let tidy = async {
        for i in order {
            if list[*i].plan.drop.is_some() {
                dst.db.run(&format!("DROP TABLE {}", at(&list[*i].target.at, named("old", *i))), 0).await?;
            }
        }
        // The same keys were just checked under their temporary names: no second scan.
        dst.db.run("SET SESSION foreign_key_checks = 0", 0).await?;
        for (item, s) in list.iter().zip(&stages) {
            for sql in &s.rename {
                transfer::single_ddl(e, sql)?;
                dst.db.run(sql, 0).await.with_context(|| item.target.at.name.clone())?;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tidy.await.context("tools:swapped")?;
    Ok(Output::Done { rows })
}

#[cfg(test)]
pub(super) fn stage_sql(target: &Table, name: &str, mariadb: bool) -> (String, Vec<String>) {
    let (s, sql) = stage(target, name, mariadb).unwrap();
    (sql, s.rename)
}
