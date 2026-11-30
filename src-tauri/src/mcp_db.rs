//! MCP tools for database panes: browse the object tree, describe a table, run queries.
//!
//! The agent must hold the pane (request_control), like every other pane tool. Its queries
//! run on a connection of their own ("mcp" slot), so a transaction it opens stays open across
//! calls and never mixes with the user's editor tabs. Read-only sessions refuse writes as they
//! do in the editor; dangerous statements (DROP, TRUNCATE, UPDATE / DELETE without WHERE,
//! dropDatabase, FLUSHALL …) need `allow_risky`. Taking the pane back stops a running query.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use crate::db::commands::{err, mongo_client, redis_conn, table_info_of, tree_of};
use crate::db::config::Engine;
use crate::db::model::{ResultSet, TableInfo, TableRef};
use crate::db::{mongo, sqltext, PaneDb};
use crate::term_capture::clip;

pub const TOOL_NAMES: &[&str] = &["db_list_objects", "db_describe", "db_query"];

/// The agent's own connection of the pane.
const SLOT: &str = "mcp";
const ROWS_DEFAULT: u64 = 100;
const ROWS_MAX: u64 = 1000;
/// Characters of one cell in a result table.
const CELL_MAX: usize = 300;
/// Text returned to the model: head + tail characters.
const OUT_HEAD: usize = 8_000;
const OUT_TAIL: usize = 22_000;

const MONGO_RISKY: &[&str] = &["drop", "dropDatabase", "dropIndexes", "dropUser", "dropAllUsersFromDatabase", "dropRole", "renameCollection", "shutdown"];
const REDIS_RISKY: &[&str] = &["FLUSHALL", "FLUSHDB", "SHUTDOWN", "DEBUG", "SWAPDB", "MIGRATE"];

pub fn tool_defs(pane: &Value) -> Vec<Value> {
    let database = json!({ "type": "string", "description": "数据库名（Redis 为 db 编号），默认是会话当前的数据库" });
    vec![
        json!({
            "name": "db_list_objects",
            "description": "列出数据库窗格中的对象（对应左侧对象树）。path 为空时列出所有数据库（Redis 列出各 db 及键数）；[库] 列出表和视图，PostgreSQL / SQL Server 先列出模式，再用 [库, 模式] 列表；MongoDB 的 [库] 列出集合。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pane": pane,
                    "path": { "type": "array", "items": { "type": "string" }, "description": "对象树中的路径，例如 [] 、[\"shop\"]、[\"shop\", \"public\"]" }
                },
                "required": ["pane"]
            },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "db_describe",
            "description": "查看表或视图的结构：列（类型、可空、默认值、主键、自增、注释）、索引和建表语句。MongoDB 集合返回索引和一条示例文档。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pane": pane,
                    "table": { "type": "string", "description": "表 / 视图 / 集合名" },
                    "database": database,
                    "schema": { "type": "string", "description": "PostgreSQL / SQL Server 的模式，默认 public / dbo" }
                },
                "required": ["pane", "table"]
            },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "db_query",
            "description": "在数据库窗格中执行查询或修改，返回结果表格或影响行数。query 的写法按引擎：\
SQL 数据库写 SQL，可以多条（; 分隔），依次执行，出错即停；\
MongoDB 写一个 runCommand 文档（Extended JSON），例如 {\"find\": \"users\", \"filter\": {\"age\": {\"$gt\": 30}}, \"limit\": 20}、{\"aggregate\": \"orders\", \"pipeline\": [...], \"cursor\": {}}、{\"insert\": \"users\", \"documents\": [...]}；\
Redis 写一行命令，例如 HGETALL user:1。\
你有自己的连接，BEGIN … COMMIT 的事务跨调用保持。只读会话拒绝写操作。\
DROP、TRUNCATE、不带 WHERE 的 UPDATE / DELETE、dropDatabase、FLUSHALL 等危险操作需要 allow_risky: true，只能在用户明确要求时使用。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pane": pane,
                    "query": { "type": "string" },
                    "database": database,
                    "max_rows": { "type": "integer", "minimum": 1, "maximum": ROWS_MAX, "description": "每个结果最多返回的行数，默认 100（SQL）" },
                    "allow_risky": { "type": "boolean", "description": "允许危险操作，默认 false" }
                },
                "required": ["pane", "query"]
            },
            "annotations": { "destructiveHint": true }
        }),
    ]
}

/// What the pane banner shows while a tool runs.
pub fn activity(name: &str, args: &Value) -> String {
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("").trim();
    match name {
        "db_describe" => format!("查看 {}", s("table")),
        "db_query" => {
            let q = s("query").split_whitespace().collect::<Vec<_>>().join(" ");
            let mut short: String = q.chars().take(80).collect();
            if q.chars().count() > 80 {
                short.push('…');
            }
            short
        }
        _ => "浏览对象".into(),
    }
}

pub fn call(app: &AppHandle, name: &str, pane: &str, args: &Value) -> Result<String, String> {
    let ctx = app.try_state::<crate::AppContext>().ok_or("Nexterm 尚未初始化")?;
    let p = ctx.databases.get(pane).map_err(|_| match ctx.databases.status(pane) {
        Some(s) if s.status == "error" => format!("数据库连接失败：{}", s.error.unwrap_or_default()),
        _ => "数据库还没有连接上，稍后用 list_panes 查看 status。".into(),
    })?;
    let database = args.get("database").map(|v| match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    });
    let database = database.unwrap_or_default();
    let mut changed = false;
    let changed_ref = &mut changed;
    let result = tauri::async_runtime::block_on(async move {
        match name {
            "db_list_objects" => {
                let path: Vec<String> = args
                    .get("path")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                list_objects(&p, &path).await
            }
            "db_describe" => {
                let table = args.get("table").and_then(Value::as_str).unwrap_or("").trim();
                if table.is_empty() {
                    return Err("缺少参数 table".into());
                }
                let schema = args.get("schema").and_then(Value::as_str).unwrap_or("").trim();
                describe(&p, &database, schema, table).await
            }
            "db_query" => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim();
                if query.is_empty() {
                    return Err("query 为空".into());
                }
                let risky = args.get("allow_risky").and_then(Value::as_bool).unwrap_or(false);
                let max_rows = args.get("max_rows").and_then(Value::as_u64).unwrap_or(ROWS_DEFAULT).clamp(1, ROWS_MAX) as usize;
                let out = match p.engine() {
                    Engine::Mongodb => mongo_query(&p, pane, query, &database, risky, changed_ref).await,
                    Engine::Redis => redis_query(&p, pane, query, &database, risky).await,
                    _ => sql_query(&p, pane, query, &database, max_rows, risky, changed_ref).await,
                };
                out.map(|t| clip(&t, OUT_HEAD, OUT_TAIL)).map_err(|t| clip(&t, OUT_HEAD, OUT_TAIL))
            }
            _ => Err(format!("未知工具: {name}")),
        }
    });
    // The pane's object tree reloads (a table the agent created shows up).
    if changed {
        let _ = app.emit("db-schema-changed", json!({ "instanceId": pane }));
    }
    result
}

/// Resolves when the agent may no longer use the pane (the user paused or took it back).
async fn stopped(pane: &str) -> String {
    loop {
        if let Some(e) = crate::mcp::control_error(pane) {
            return e;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn header(p: &PaneDb) -> String {
    let i = &p.info;
    let mut h = format!("[{}", i.engine);
    if !i.variant.is_empty() {
        h.push_str(&format!(" / {}", i.variant));
    }
    if !i.version.is_empty() {
        h.push_str(&format!(" {}", i.version));
    }
    if !i.database.is_empty() {
        h.push_str(&format!("，当前数据库 {}", i.database));
    }
    if i.read_only {
        h.push_str("，只读会话");
    }
    h.push(']');
    h
}

async fn list_objects(p: &PaneDb, path: &[String]) -> Result<String, String> {
    let nodes = tree_of(p, path).await?;
    let mut out = header(p);
    out.push('\n');
    if nodes.is_empty() {
        out.push_str(if path.is_empty() { "没有对象。" } else { "这个路径下没有对象（或路径不对：表、集合没有下级，用 db_describe 查看结构）。" });
        return Ok(out);
    }
    for n in &nodes {
        out.push_str(&format!("- {} [{}]", n.name, n.kind));
        if let Some(d) = n.detail.as_deref().filter(|d| !d.is_empty()) {
            out.push_str(&format!("  {d}"));
        }
        out.push('\n');
    }
    if let Some(n) = nodes.iter().find(|n| !n.leaf) {
        let mut next: Vec<String> = path.to_vec();
        next.push(n.name.clone());
        out.push_str(&format!("（列出下一级：path = {}）", serde_json::to_string(&next).unwrap_or_default()));
    }
    Ok(out)
}

async fn describe(p: &PaneDb, database: &str, schema: &str, table: &str) -> Result<String, String> {
    let engine = p.engine();
    if engine == Engine::Redis {
        return Err("Redis 没有表结构；用 db_query 执行 TYPE / SCAN / HGETALL 等命令查看键。".into());
    }
    let database = if database.is_empty() { p.info.database.clone() } else { database.to_string() };
    let schema = match (schema, engine) {
        ("", Engine::Postgres) => "public".to_string(),
        ("", Engine::Sqlserver) => "dbo".to_string(),
        (s, _) => s.to_string(),
    };
    if database.is_empty() && engine != Engine::Sqlite {
        return Err("请用 database 指定数据库（用 db_list_objects 查看）".into());
    }
    let t = TableRef { database: if engine == Engine::Sqlite && database.is_empty() { "main".into() } else { database.clone() }, schema, name: table.to_string(), kind: String::new() };
    let info = table_info_of(p, &t).await?;
    let mut out = format_table_info(&t, &info);
    if engine == Engine::Mongodb {
        let cmd = json!({ "find": table, "limit": 1 }).to_string();
        if let Ok(r) = mongo::command(mongo_client(p)?, &t.database, &cmd, true).await {
            match first_doc_text(&r) {
                Some(text) => out.push_str(&format!("\n示例文档：\n```json\n{}\n```\n", clip(&text, 3000, 1000))),
                None => out.push_str("\n集合是空的。\n"),
            }
        }
    }
    Ok(out)
}

/// The first document of a `find` reply, keys in stored order.
fn first_doc_text(r: &mongo::Ordered) -> Option<String> {
    let get = |o: &mongo::Ordered, k: &str| match o {
        mongo::Ordered::Object(fields) => fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()),
        _ => None,
    };
    let batch = get(&get(r, "cursor")?, "firstBatch")?;
    match batch {
        mongo::Ordered::Array(docs) => docs.first().and_then(|d| serde_json::to_string_pretty(d).ok()),
        _ => None,
    }
}

fn format_table_info(t: &TableRef, info: &TableInfo) -> String {
    let name = [t.database.as_str(), t.schema.as_str(), t.name.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(".");
    let mut out = format!("{name}（{}）\n", if info.kind.is_empty() { "table" } else { info.kind.as_str() });
    if !info.columns.is_empty() {
        out.push_str("\n| 列 | 类型 | 可空 | 默认值 | 主键 | 自增 | 注释 |\n|---|---|---|---|---|---|---|\n");
        for c in &info.columns {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} |\n",
                cell_text(&c.name),
                cell_text(&c.db_type),
                if c.nullable { "是" } else { "否" },
                cell_text(c.default.as_deref().unwrap_or("")),
                if c.key { "是" } else { "" },
                if c.auto { "是" } else { "" },
                cell_text(c.comment.as_deref().unwrap_or("")),
            ));
        }
    }
    if !info.indexes.is_empty() {
        out.push_str("\n索引：\n");
        for i in &info.indexes {
            let tag = if i.primary { "主键" } else if i.unique { "唯一" } else { "普通" };
            out.push_str(&format!("- {} [{tag}] ({})\n", i.name, i.columns.join(", ")));
        }
    }
    if let Some(ddl) = info.ddl.as_deref().filter(|d| !d.trim().is_empty()) {
        out.push_str(&format!("\n建表语句：\n```sql\n{}\n```\n", ddl.trim()));
    }
    if let Some(r) = &info.read_only_reason {
        out.push_str(&format!("\n（不能在表格里修改：{r}）\n"));
    }
    out
}

fn cell_text(s: &str) -> String {
    let s = s.replace("\r\n", "\\n").replace(['\r', '\n'], "\\n").replace('|', "\\|");
    if s.chars().count() > CELL_MAX {
        let mut t: String = s.chars().take(CELL_MAX).collect();
        t.push('…');
        t
    } else {
        s
    }
}

fn cell(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::String(s) => cell_text(s),
        other => cell_text(&other.to_string()),
    }
}

/// A result as a Markdown table (or the affected row count).
pub fn format_set(set: &ResultSet, max_rows: usize) -> String {
    if set.columns.is_empty() {
        return match set.affected {
            Some(n) => format!("影响 {n} 行"),
            None => "执行成功".into(),
        };
    }
    let mut out = String::new();
    out.push_str(&format!("| {} |\n", set.columns.iter().map(|c| cell_text(&c.name)).collect::<Vec<_>>().join(" | ")));
    out.push_str(&format!("|{}\n", "---|".repeat(set.columns.len())));
    for row in &set.rows {
        out.push_str(&format!("| {} |\n", row.iter().map(cell).collect::<Vec<_>>().join(" | ")));
    }
    if set.truncated {
        out.push_str(&format!("（只返回了前 {} 行，还有更多；需要更多用 max_rows 或在 SQL 里用 LIMIT / 聚合）", set.rows.len().min(max_rows)));
    } else {
        out.push_str(&format!("（{} 行）", set.rows.len()));
    }
    out
}

fn one_line(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > n {
        format!("{}…", flat.chars().take(n).collect::<String>())
    } else {
        flat
    }
}

async fn sql_query(p: &Arc<PaneDb>, pane: &str, query: &str, database: &str, max_rows: usize, risky: bool, changed: &mut bool) -> Result<String, String> {
    let engine = p.engine();
    let stmts = sqltext::split(query, engine);
    if stmts.is_empty() {
        return Err("没有可执行的语句".into());
    }
    // Checked before anything runs.
    for s in &stmts {
        let text = s.text(query);
        let info = sqltext::classify(text, engine);
        if p.ctx.opts.read_only && !sqltext::allowed_read_only(&info) {
            return Err(format!("只读会话不能执行修改数据或结构的语句，没有执行任何语句：{}", one_line(text, 120)));
        }
        if let (Some(risk), false) = (info.risk, risky) {
            let what = match risk {
                "drop" => "DROP",
                "truncate" => "TRUNCATE",
                _ => "不带 WHERE 的 UPDATE / DELETE（会修改整张表）",
            };
            return Err(format!(
                "{what} 是危险操作，没有执行任何语句：{}\n只有用户明确要求时才能传 allow_risky: true 执行。",
                one_line(text, 120)
            ));
        }
    }
    let exec_id = format!("mcp:{}", uuid::Uuid::new_v4());
    let token = p.register(&exec_id);
    let mut out = header(p);
    out.push('\n');
    let mut failed = false;
    let result: Result<(), String> = async {
        let mut g = p.conn(SLOT, database).await.map_err(err)?;
        let many = stmts.len() > 1;
        for (i, s) in stmts.iter().enumerate() {
            let text = s.text(query);
            let t = Instant::now();
            let mut stop_reason = None;
            let r = {
                let run = p.run_on(&mut g, &exec_id, &token, text, max_rows);
                tokio::pin!(run);
                tokio::select! {
                    r = &mut run => r,
                    e = stopped(pane) => {
                        stop_reason = Some(e);
                        p.cancel(&exec_id);
                        run.await
                    }
                }
            };
            let ms = t.elapsed().as_millis();
            let kind = sqltext::classify(text, engine).kind;
            if matches!(kind, sqltext::Kind::Ddl | sqltext::Kind::Write | sqltext::Kind::Other) && r.is_ok() {
                *changed = true;
            }
            if many {
                out.push_str(&format!("\n[{}] {}（{ms} ms）\n", i + 1, one_line(text, 100)));
            } else {
                out.push_str(&format!("（{ms} ms）\n"));
            }
            match r {
                Ok(sets) => {
                    // A row count only means something for statements that change rows (SQLite
                    // reports the previous statement's after CREATE INDEX).
                    let counts = matches!(kind, sqltext::Kind::Write | sqltext::Kind::Other);
                    let sets: Vec<&ResultSet> = sets.iter().filter(|s| !s.columns.is_empty() || (counts && s.affected.is_some())).collect();
                    if sets.is_empty() {
                        out.push_str("执行成功\n");
                    }
                    for set in sets {
                        out.push_str(&format_set(set, max_rows));
                        out.push('\n');
                    }
                }
                Err(e) => {
                    failed = true;
                    out.push_str(&format!("出错：{}\n", err(e)));
                    if let Some(reason) = stop_reason {
                        out.push_str(&format!("{reason}\n"));
                    }
                    if i + 1 < stmts.len() {
                        out.push_str(&format!("后面的 {} 条语句没有执行。\n", stmts.len() - i - 1));
                    }
                    break;
                }
            }
            if !g.is_open() {
                out.push_str("连接已重置（之前未提交的事务已回滚）。\n");
                break;
            }
        }
        Ok(())
    }
    .await;
    p.unregister(&exec_id);
    result?;
    if failed {
        Err(out)
    } else {
        Ok(out)
    }
}

fn empty_doc(b: Option<&bson::Bson>) -> bool {
    matches!(b, Some(bson::Bson::Document(d)) if d.is_empty())
}

/// A runCommand document that would drop data or change every document.
fn mongo_risk(cmd: &bson::Document) -> Option<String> {
    let name = cmd.keys().next()?.as_str();
    if MONGO_RISKY.contains(&name) {
        return Some(name.to_string());
    }
    let list = match name {
        "delete" => "deletes",
        "update" => "updates",
        _ => return None,
    };
    let all = cmd.get_array(list).ok()?.iter().any(|s| s.as_document().is_some_and(|d| empty_doc(d.get("q"))));
    all.then(|| format!("{name}（条件为空 {{}}，会作用于所有文档）"))
}

/// runCommand names that only read.
const MONGO_READS: &[&str] = &[
    "find", "aggregate", "count", "distinct", "listCollections", "listDatabases", "listIndexes", "dbStats", "collStats", "serverStatus",
    "buildInfo", "ping", "hello", "isMaster", "ismaster", "explain", "connectionStatus", "hostInfo", "getLog", "currentOp",
    "replSetGetStatus", "getCmdLineOpts", "usersInfo", "rolesInfo", "dataSize", "validate", "getMore", "killCursors",
];

async fn mongo_query(p: &PaneDb, pane: &str, query: &str, database: &str, risky: bool, changed: &mut bool) -> Result<String, String> {
    let client = mongo_client(p)?;
    let db = if database.is_empty() { p.info.database.clone() } else { database.to_string() };
    if db.is_empty() {
        return Err("请用 database 指定数据库（用 db_list_objects 查看；管理命令用 admin）".into());
    }
    let cmd = mongo::parse_doc(query).map_err(|e| format!("{}\nquery 需要是一个 runCommand 文档，例如 {{\"find\": \"users\", \"filter\": {{}}, \"limit\": 20}}", err(e)))?;
    if let (Some(what), false) = (mongo_risk(&cmd), risky) {
        return Err(format!("{what} 是危险操作，没有执行。只有用户明确要求时才能传 allow_risky: true 执行。"));
    }
    let t = Instant::now();
    let r = tokio::select! {
        r = mongo::command(client, &db, query, p.ctx.opts.read_only) => r.map_err(err),
        e = stopped(pane) => Err(format!("已停止：{e}")),
    };
    let r = r?;
    let name = cmd.keys().next().map(String::as_str).unwrap_or("");
    let pipeline_writes = cmd.get_array("pipeline").is_ok_and(|s| s.iter().any(|s| s.as_document().is_some_and(|d| d.contains_key("$out") || d.contains_key("$merge"))));
    *changed = !MONGO_READS.contains(&name) || pipeline_writes;
    let mut out = format!("{}\n（{} ms）\n", header(p), t.elapsed().as_millis());
    if let Ok(v) = serde_json::to_value(&r) {
        if let Some(batch) = v.pointer("/cursor/firstBatch").and_then(Value::as_array) {
            let more = v.pointer("/cursor/id").is_some_and(|id| id != &json!(0) && id.as_str() != Some("0"));
            out.push_str(&format!(
                "返回 {} 个文档{}\n",
                batch.len(),
                if more { "，游标还有更多（调大 limit / batchSize，或加筛选条件）" } else { "" }
            ));
        }
    }
    out.push_str(&serde_json::to_string_pretty(&r).unwrap_or_default());
    Ok(out)
}

async fn redis_query(p: &PaneDb, pane: &str, query: &str, database: &str, risky: bool) -> Result<String, String> {
    let args = crate::db::resp::split_args(query)?;
    let name = args.first().map(|a| String::from_utf8_lossy(a).to_ascii_uppercase()).unwrap_or_default();
    if REDIS_RISKY.contains(&name.as_str()) && !risky {
        return Err(format!("{name} 是危险操作，没有执行。只有用户明确要求时才能传 allow_risky: true 执行。"));
    }
    let db: i64 = if database.is_empty() { p.info.database.parse().unwrap_or(0) } else { database.parse().map_err(|_| "Redis 的 database 是 db 编号（0、1 …）".to_string())? };
    let timeout = p.ctx.opts.query_timeout().unwrap_or(Duration::from_secs(30));
    let t = Instant::now();
    let mut g = redis_conn(p).await?;
    let r = tokio::select! {
        r = g.as_mut().unwrap().command(db, &args, p.ctx.opts.read_only, timeout) => r,
        e = stopped(pane) => {
            // The reply may still come: the connection is in an unknown state.
            *g = None;
            return Err(format!("已停止：{e}"));
        }
    };
    if let Err(e) = &r {
        let text = format!("{e:#}");
        if text.contains("超时") || text.contains("连接") {
            *g = None;
        }
    }
    let v = r.map_err(err)?;
    Ok(format!("[redis db{db}]（{} ms）\n{}", t.elapsed().as_millis(), serde_json::to_string_pretty(&v).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::model::{ColKind, Column};

    #[test]
    fn results_read_as_markdown() {
        let set = ResultSet {
            columns: vec![
                Column { name: "id".into(), db_type: "int".into(), kind: ColKind::Number },
                Column { name: "note".into(), db_type: "text".into(), kind: ColKind::Text },
            ],
            rows: vec![vec![json!(1), json!("a|b\nc")], vec![json!(2), Value::Null]],
            affected: None,
            truncated: true,
        };
        let t = format_set(&set, 2);
        assert!(t.starts_with("| id | note |\n|---|---|\n| 1 | a\\|b\\nc |\n| 2 | NULL |\n"));
        assert!(t.contains("只返回了前 2 行"));
        assert_eq!(format_set(&ResultSet { affected: Some(3), ..Default::default() }, 10), "影响 3 行");
        assert_eq!(format_set(&ResultSet::default(), 10), "执行成功");
    }

    #[test]
    fn risky_mongo_commands() {
        let d = |s: &str| mongo::parse_doc(s).unwrap();
        assert!(mongo_risk(&d(r#"{"dropDatabase": 1}"#)).is_some());
        assert!(mongo_risk(&d(r#"{"delete": "u", "deletes": [{"q": {}, "limit": 0}]}"#)).is_some());
        assert!(mongo_risk(&d(r#"{"delete": "u", "deletes": [{"q": {"a": 1}, "limit": 0}]}"#)).is_none());
        assert!(mongo_risk(&d(r#"{"find": "u", "filter": {}}"#)).is_none());
    }

    #[test]
    fn activity_is_short() {
        let a = activity("db_query", &json!({ "query": format!("select\n  {}", "x, ".repeat(50)) }));
        assert!(a.starts_with("select x, x,"));
        assert!(a.chars().count() <= 81);
    }
}
