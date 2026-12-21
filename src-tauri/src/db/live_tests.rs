//! Tests against real servers, ignored by default. Each runs when its variable is set:
//!
//! ```text
//! NEXTERM_TEST_PG=postgres://postgres:pw@127.0.0.1:5432/postgres
//! NEXTERM_TEST_MYSQL=mysql://user:pw@127.0.0.1:3306/
//! NEXTERM_TEST_REDIS=redis://127.0.0.1:6379/15
//! NEXTERM_TEST_MONGO=mongodb://127.0.0.1:27017/
//! NEXTERM_TEST_MSSQL=sqlserver://sa:pw@127.0.0.1:1433/
//! NEXTERM_TEST_CLICKHOUSE=clickhouse://default:@127.0.0.1:8123/
//! # optional: run every test through an SSH jump host (key login)
//! NEXTERM_TEST_JUMP=user@127.0.0.1:2222   NEXTERM_TEST_JUMP_KEY=C:\path\to\key
//! ```
//!
//! `cargo test --lib db::live_tests -- --ignored --nocapture --test-threads=1`

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{json, Value};

use super::config::Engine;
use super::model::{BrowseRequest, RowEdit, TableRef};
use super::{dialect, edit, sql, DbManager};
use crate::manager::TerminalSink;
use crate::models::{AuthType, DbConfig, JumpHostConfig, ProtocolType, SessionConfig};

struct NullSink;
impl TerminalSink for NullSink {
    fn emit_output(&self, _: &str, _: &[u8]) {}
    fn emit_state(&self, id: &str, status: &str, message: Option<String>) {
        eprintln!("[{id}] {status} {}", message.unwrap_or_default());
    }
}

/// A session from a connection URL (the same parsing rules as the frontend's `dbSession.ts`).
pub(super) fn session_from(url: &str) -> SessionConfig {
    let (scheme, rest) = url.split_once("://").expect("url");
    let engine = match scheme {
        "postgres" => "postgres",
        "mysql" => "mysql",
        "redis" => "redis",
        "mongodb" => "mongodb",
        "sqlserver" => "sqlserver",
        "clickhouse" => "clickhouse",
        other => panic!("scheme {other}"),
    };
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (auth, hostpath) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (hostport, path) = hostpath.split_once('/').unwrap_or((hostpath, ""));
    let (host, port) = hostport.rsplit_once(':').map(|(h, p)| (h, p.parse().unwrap())).unwrap_or((hostport, 0));
    let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
    let mut db = DbConfig { engine: engine.into(), database: path.into(), ..Default::default() };
    if engine == "redis" {
        db.database = String::new();
        db.options = Some(json!({ "db": path.parse::<u64>().unwrap_or(15) }));
    }
    // `?replicaSet=rs0` (MongoDB): discover the members instead of a direct connection.
    if let Some(rs) = query.split('&').find_map(|kv| kv.strip_prefix("replicaSet=")) {
        db.options = Some(json!({ "replicaSet": rs, "directConnection": false }));
    }
    let mut s = SessionConfig {
        id: "live".into(),
        label: "live".into(),
        protocol: ProtocolType::Database,
        host: host.into(),
        port,
        username: user.into(),
        password: Some(pass.into()),
        keep_alive_secs: 30,
        db: Some(db),
        ..Default::default()
    };
    if let Ok(jump) = std::env::var("NEXTERM_TEST_JUMP") {
        let (juser, jhost) = jump.split_once('@').expect("user@host:port");
        let (jh, jp) = jhost.rsplit_once(':').expect("host:port");
        s.jump_host = Some(JumpHostConfig {
            enabled: true,
            host: jh.into(),
            port: jp.parse().unwrap(),
            username: juser.into(),
            auth_type: AuthType::PrivateKey,
            password: None,
            private_key_path: std::env::var("NEXTERM_TEST_JUMP_KEY").ok(),
            passphrase: None,
            credential_id: None,
        });
        s.skip_host_key_check = true;
    }
    s
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

async fn connect(url: &str) -> (Arc<DbManager>, Arc<super::PaneDb>) {
    let m = Arc::new(DbManager::default());
    let info = m.connect("live", session_from(url), Arc::new(NullSink)).await.expect("connect");
    eprintln!("connected: {info:?}");
    let p = m.get("live").unwrap();
    (m, p)
}

/// Create a table, browse it, edit it in a transaction, export it, drop it.
async fn sql_round_trip(url: &str, create: &str, schema: &str) {
    let (_m, p) = connect(url).await;
    let engine = p.engine();
    let database = p.info.database.clone();
    let name = "nexterm_live_t";
    let table = TableRef { database: database.clone(), schema: schema.into(), name: name.into(), kind: "table".into() };
    let qualified = dialect::qualified(engine, &table);
    let mut g = p.conn("meta", if engine == Engine::Postgres { &database } else { "" }).await.unwrap();
    let _ = g.conn().run(&format!("DROP TABLE IF EXISTS {qualified}"), 0).await;
    g.conn().run(&create.replace("{t}", &qualified), 0).await.expect("create");
    g.conn()
        .run(&format!("INSERT INTO {qualified} (id, name, big, data) VALUES (1, 'a', 9007199254740993, NULL), (2, 'b', 2, NULL), (3, 'c''d', 3, NULL)"), 0)
        .await
        .expect("insert");

    // Tree and structure.
    let dbs = sql::tree(g.conn(), engine, &[]).await.unwrap();
    assert!(dbs.iter().any(|d| d.name == database), "{dbs:?}");
    let path: Vec<String> = if p.info.schemas { vec![database.clone(), schema.into()] } else { vec![database.clone()] };
    let tables = sql::tree(g.conn(), engine, &path).await.unwrap();
    assert!(tables.iter().any(|t| t.name == name), "{tables:?}");
    let info = sql::table_info(g.conn(), engine, "", &table).await.unwrap();
    assert_eq!(info.row_key, vec!["id"], "{info:?}");
    assert!(info.columns.iter().any(|c| c.name == "big" && c.db_type.to_ascii_lowercase().contains("big")), "{:?}", info.columns);

    // A page, filtered and sorted; the big integer keeps every digit.
    let req = BrowseRequest { table: table.clone(), filter: "id >= 1".into(), order: vec![("id".into(), false)], offset: 0, limit: 2, rowid: false };
    let page = g.conn().query_limited(&dialect::browse(engine, &req, &info.row_key), 2).await.unwrap();
    assert_eq!(page.rows.len(), 2);
    let big = page.columns.iter().position(|c| c.name == "big").unwrap();
    assert_eq!(page.rows[0][big], json!("9007199254740993"));
    let req2 = BrowseRequest { offset: 2, ..req.clone() };
    let page2 = g.conn().query_limited(&dialect::browse(engine, &req2, &info.row_key), 2).await.unwrap();
    assert_eq!(page2.rows.len(), 1);
    let n = g.conn().query(&dialect::count(engine, &table, "")).await.unwrap();
    assert_eq!(super::model::text(n.rows[0].first()), "3");

    // Edits: one transaction; a failing one rolls everything back.
    let types: HashMap<String, String> = info.columns.iter().map(|c| (c.name.clone(), c.db_type.clone())).collect();
    let types = if engine == Engine::Postgres { types } else { HashMap::new() };
    let obj = |v: Value| v.as_object().unwrap().clone();
    let ok = edit::plan(engine, &table, &types, &[
        RowEdit::Update { key: obj(json!({"id": 1})), set: obj(json!({"name": "x", "data": {"$bin": "00ff", "len": 2}})) },
        RowEdit::Insert { values: obj(json!({"id": 4, "name": "new", "big": "9223372036854775806"})) },
        RowEdit::Delete { key: obj(json!({"id": 2})) },
        // Same value again: MySQL reports matched rows (CLIENT_FOUND_ROWS), so this counts.
        RowEdit::Update { key: obj(json!({"id": 3})), set: obj(json!({"name": "c'd"})) },
    ])
    .unwrap();
    let changed = edit::apply(g.conn(), engine, &ok).await.expect("apply");
    assert_eq!(changed, 4);
    let bad = edit::plan(engine, &table, &types, &[
        RowEdit::Update { key: obj(json!({"id": 3})), set: obj(json!({"name": "should roll back"})) },
        RowEdit::Delete { key: obj(json!({"id": 999})) },
    ])
    .unwrap();
    assert!(edit::apply(g.conn(), engine, &bad).await.is_err());
    let rows = g.conn().query(&format!("SELECT id, name, big FROM {qualified} ORDER BY id")).await.unwrap();
    let names: Vec<String> = rows.texts(1);
    assert_eq!(names, vec!["x", "c'd", "new"], "{rows:?}");
    assert_eq!(rows.rows[2][2], json!("9223372036854775806"));
    let bin = g.conn().query(&format!("SELECT data FROM {qualified} WHERE id = 1")).await.unwrap();
    assert_eq!(bin.rows[0][0]["$bin"], json!("00ff"), "{bin:?}");

    // Several statements, an error, and the editor's per-tab connection.
    drop(g);
    let token = p.register("e1");
    let mut tab = p.conn("tab:1", &database).await.unwrap();
    let sets = p.run_on(&mut tab, "e1", &token, "SELECT 1 AS one", 10).await.unwrap();
    assert_eq!(sets[0].rows[0][0], json!(1));
    assert!(p.run_on(&mut tab, "e1", &token, "SELECT * FROM no_such_table_xyz", 10).await.is_err());
    p.unregister("e1");

    // Cancel a long statement.
    let sleep = match engine {
        Engine::Postgres => "SELECT pg_sleep(30)",
        Engine::Mysql => "SELECT SLEEP(30)",
        Engine::Sqlserver => "WAITFOR DELAY '00:00:30'",
        _ => "",
    };
    if !sleep.is_empty() {
        let token = p.register("e2");
        let pc = Arc::clone(&p);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            pc.cancel("e2");
        });
        let t = std::time::Instant::now();
        let r = p.run_on(&mut tab, "e2", &token, sleep, 10).await;
        let mysql_sleep_returns = engine == Engine::Mysql && r.is_ok();
        assert!(r.is_err() || mysql_sleep_returns, "{r:?}");
        assert!(t.elapsed().as_secs() < 10, "cancel took {:?}", t.elapsed());
        // The connection still works (or reconnects).
        let token = p.register("e3");
        drop(tab);
        let mut tab = p.conn("tab:1", &database).await.unwrap();
        assert!(p.run_on(&mut tab, "e3", &token, "SELECT 2", 10).await.is_ok());
        p.unregister("e3");
    }

    // Export the table through the paging path.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.csv");
    let mut exp = super::transfer::Exporter::new(
        &path,
        serde_json::from_value(json!({"format": "csv", "bom": false, "header": true})).unwrap(),
        engine,
    )
    .unwrap();
    let mut g = p.conn("meta", if engine == Engine::Postgres { &database } else { "" }).await.unwrap();
    let all = g.conn().query(&dialect::browse(engine, &BrowseRequest { limit: 100, ..req }, &info.row_key)).await.unwrap();
    exp.columns(&all.columns).unwrap();
    for r in &all.rows {
        exp.row(&all.columns, r).unwrap();
    }
    assert_eq!(exp.finish().unwrap(), 3);
    let csv = std::fs::read_to_string(&path).unwrap();
    assert!(csv.contains("c'd") && csv.contains("0x00ff"), "{csv}");

    g.conn().run(&format!("DROP TABLE {qualified}"), 0).await.unwrap();
}

#[tokio::test]
#[ignore]
async fn postgres() {
    let Some(url) = env("NEXTERM_TEST_PG") else { return };
    sql_round_trip(&url, "CREATE TABLE {t} (id integer PRIMARY KEY, name text NOT NULL, big bigint, data bytea)", "public").await;
}

#[tokio::test]
#[ignore]
async fn mysql() {
    let Some(url) = env("NEXTERM_TEST_MYSQL") else { return };
    let (_m, p) = connect(&url).await;
    // A database to work in.
    let mut g = p.conn("meta", "").await.unwrap();
    g.conn().run("CREATE DATABASE IF NOT EXISTS nexterm_live", 0).await.unwrap();
    drop(g);
    drop(p);
    let url = format!("{}nexterm_live", url.trim_end_matches('/').to_string() + "/");
    sql_round_trip(&url, "CREATE TABLE {t} (id int PRIMARY KEY, name varchar(50) NOT NULL, big bigint, data varbinary(16))", "").await;
}

#[tokio::test]
#[ignore]
async fn mssql() {
    let Some(url) = env("NEXTERM_TEST_MSSQL") else { return };
    sql_round_trip(&url, "CREATE TABLE {t} (id int PRIMARY KEY, name nvarchar(50) NOT NULL, big bigint, data varbinary(16))", "dbo").await;
}

#[tokio::test]
#[ignore]
async fn redis() {
    let Some(url) = env("NEXTERM_TEST_REDIS") else { return };
    let (_m, p) = connect(&url).await;
    let mut g = p.redis.lock().await;
    let c = g.as_mut().unwrap();
    let dbs = c.databases().await.unwrap();
    assert!(dbs.len() >= 16);
    use super::redis::WriteOp;
    let db = 15;
    c.command(db, &[b"FLUSHDB".to_vec()], false, std::time::Duration::from_secs(5)).await.unwrap();
    c.write(db, WriteOp::Set { key: json!("app:user:1"), value: json!("{\"n\":1}"), ttl: Some(100) }).await.unwrap();
    c.write(db, WriteOp::Hset { key: json!("app:h"), field: json!("f"), value: json!("v") }).await.unwrap();
    c.write(db, WriteOp::Rpush { key: json!("app:l"), value: json!("x") }).await.unwrap();
    c.write(db, WriteOp::Zadd { key: json!("app:z"), member: json!("m"), score: 2.5 }).await.unwrap();
    c.write(db, WriteOp::Xadd { key: json!("app:s"), fields: vec![(json!("k"), json!("v"))] }).await.unwrap();
    c.write(db, WriteOp::Set { key: json!({"$bin": "ff00", "len": 2}), value: json!({"$bin": "ff01", "len": 2}), ttl: None }).await.unwrap();
    let page = c.scan(db, "0", "*", "", 1000).await.unwrap();
    let v = serde_json::to_value(&page).unwrap();
    assert_eq!(v["keys"].as_array().unwrap().len(), 6, "{v}");
    let s = serde_json::to_value(c.key(db, &json!("app:user:1")).await.unwrap()).unwrap();
    assert_eq!((s["type"].as_str(), s["value"].as_str()), (Some("string"), Some("{\"n\":1}")));
    assert!(s["ttl"].as_i64().unwrap() > 90_000);
    let z = serde_json::to_value(c.key(db, &json!("app:z")).await.unwrap()).unwrap();
    assert_eq!(z["value"], json!([["m", 2.5]]));
    let st = serde_json::to_value(c.key(db, &json!("app:s")).await.unwrap()).unwrap();
    assert_eq!(st["value"][0][1], json!({"k": "v"}));
    let b = serde_json::to_value(c.key(db, &json!({"$bin": "ff00"})).await.unwrap()).unwrap();
    assert_eq!(b["value"]["$bin"], json!("ff01"));
    c.write(db, WriteOp::Rename { key: json!("app:h"), to: json!("app:h2") }).await.unwrap();
    assert!(c.write(db, WriteOp::Rename { key: json!("app:l"), to: json!("app:h2") }).await.is_err());
    assert!(c.command(db, &[b"SET".to_vec(), b"k".to_vec(), b"v".to_vec()], true, std::time::Duration::from_secs(5)).await.is_err());
    assert!(c.command(db, &[b"SUBSCRIBE".to_vec(), b"x".to_vec()], false, std::time::Duration::from_secs(5)).await.is_err());
    let r = c.command(db, &super::resp::split_args("HGETALL app:h2").unwrap(), true, std::time::Duration::from_secs(5)).await.unwrap();
    assert_eq!(r, json!(["f", "v"]));
    c.command(db, &[b"FLUSHDB".to_vec()], false, std::time::Duration::from_secs(5)).await.unwrap();
}

#[tokio::test]
#[ignore]
async fn mongodb() {
    let Some(url) = env("NEXTERM_TEST_MONGO") else { return };
    use super::mongo;
    // A fresh `mongod --replSet rs0` needs initiating once (over a direct connection).
    if let Some(init) = env("NEXTERM_TEST_MONGO_INIT") {
        let (_m, p) = connect(&init).await;
        let client = p.mongo.as_ref().unwrap();
        let r = mongo::command(client, "admin", r#"{"replSetInitiate": {"_id": "rs0", "members": [{"_id": 0, "host": "127.0.0.1:27017"}]}}"#, false).await;
        eprintln!("replSetInitiate: {r:?}");
        for _ in 0..50 {
            let hello = mongo::command(client, "admin", r#"{"hello": 1}"#, true).await.unwrap();
            if serde_json::Value::from(hello)["isWritablePrimary"] == json!(true) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    let (_m, p) = connect(&url).await;
    let client = p.mongo.as_ref().unwrap();
    let dbs = mongo::databases(client).await.unwrap();
    assert!(dbs.iter().any(|d| d.name == "admin"), "{dbs:?}");
    let coll = "nexterm_live";
    let _ = mongo::write(client, "nexterm_live", coll, mongo::WriteOp::DropCollection).await;
    let id = mongo::write(client, "nexterm_live", coll, mongo::WriteOp::Insert { doc: json!({"n": {"$numberLong": "9007199254740993"}, "s": "a"}) }).await.unwrap();
    let found = mongo::find(client, &mongo::FindRequest { database: "nexterm_live".into(), collection: coll.into(), limit: 10, ..Default::default() }).await.unwrap();
    assert_eq!(serde_json::Value::from(found.docs[0].clone())["n"], json!({"$numberLong": "9007199254740993"}));
    mongo::write(client, "nexterm_live", coll, mongo::WriteOp::Replace { id: id.clone(), doc: json!({"s": "b"}) }).await.unwrap();
    mongo::write(client, "nexterm_live", coll, mongo::WriteOp::Set { id: id.clone(), field: "sub.at".into(), value: r#"{"$date": "2026-11-28T00:00:00Z"}"#.into() }).await.unwrap();
    let set = mongo::find(client, &mongo::FindRequest { database: "nexterm_live".into(), collection: coll.into(), limit: 10, ..Default::default() }).await.unwrap();
    assert_eq!(serde_json::Value::from(set.docs[0].clone())["sub"]["at"], json!({"$date": "2026-11-28T00:00:00Z"}));
    assert!(mongo::write(client, "nexterm_live", coll, mongo::WriteOp::Set { id: id.clone(), field: "_id".into(), value: "1".into() }).await.is_err());
    let agg = mongo::aggregate(client, "nexterm_live", coll, r#"[{"$match": {"s": "b"}}]"#, 10, false).await.unwrap();
    assert_eq!(agg.docs.len(), 1);
    assert!(mongo::aggregate(client, "nexterm_live", coll, r#"[{"$out": "x"}]"#, 10, true).await.is_err());
    mongo::write(client, "nexterm_live", coll, mongo::WriteOp::Delete { id }).await.unwrap();
    mongo::write(client, "nexterm_live", coll, mongo::WriteOp::DropCollection).await.unwrap();
}

#[tokio::test]
#[ignore]
async fn clickhouse() {
    let Some(url) = env("NEXTERM_TEST_CLICKHOUSE") else { return };
    let (_m, p) = connect(&url).await;
    let mut g = p.conn("meta", "").await.unwrap();
    let r = g.conn().query("SELECT toUInt64(18446744073709551615) AS u, 'x' AS s, [1, 2] AS a").await.unwrap();
    assert_eq!(r.rows[0][0], json!("18446744073709551615"));
    assert_eq!(r.rows[0][2], json!("[1,2]"));
    assert!(sql::tree(g.conn(), Engine::Clickhouse, &[]).await.unwrap().iter().any(|d| d.name == "system"));
    g.conn().run("DROP TABLE IF EXISTS default.nexterm_live", 0).await.unwrap();
    g.conn().run("CREATE TABLE default.nexterm_live (id UInt32, name String) ENGINE = MergeTree ORDER BY id", 0).await.unwrap();
    g.conn().run("INSERT INTO default.nexterm_live VALUES (1, 'a'), (2, 'b')", 0).await.unwrap();
    let t = TableRef { database: "default".into(), schema: String::new(), name: "nexterm_live".into(), kind: "table".into() };
    let info = sql::table_info(g.conn(), Engine::Clickhouse, "", &t).await.unwrap();
    assert_eq!(info.read_only_reason.as_deref(), Some("engine"));
    assert_eq!(info.columns.len(), 2);
    let req = BrowseRequest { table: t.clone(), filter: "id > 1".into(), order: vec![("id".into(), true)], offset: 0, limit: 10, rowid: false };
    let page = g.conn().query(&dialect::browse(Engine::Clickhouse, &req, &[])).await.unwrap();
    assert_eq!(page.rows, vec![vec![json!(2), json!("b")]]);
    let tables = sql::tree(g.conn(), Engine::Clickhouse, &["default".to_string()]).await.unwrap();
    assert!(tables.iter().any(|x| x.name == "nexterm_live"));
    g.conn().run("DROP TABLE default.nexterm_live", 0).await.unwrap();
    drop(g);

    // Cancel: KILL QUERY by query_id.
    let token = p.register("c1");
    let mut tab = p.conn("tab:1", "").await.unwrap();
    let pc = Arc::clone(&p);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        pc.cancel("c1");
    });
    let started = std::time::Instant::now();
    let r = p.run_on(&mut tab, "c1", &token, "SELECT count() FROM numbers(100000000000)", 10).await;
    assert!(r.is_err(), "{r:?}");
    assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
}
