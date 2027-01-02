//! End-to-end tests through the same request parser and drivers as db_tools.
use super::*;
use crate::db::DbManager;
use crate::manager::TerminalSink;
use crate::models::{DbConfig, ProtocolType, SessionConfig};
use serde_json::{json, Value};
use std::sync::Arc;

struct Sink;
impl TerminalSink for Sink {
    fn emit_output(&self, _: &str, _: &[u8]) {}
    fn emit_state(&self, _: &str, _: &str, _: Option<String>) {}
}

async fn connect(session: SessionConfig) -> Arc<PaneDb> {
    let m = DbManager::default();
    m.connect("fixture", session, Arc::new(Sink)).await.unwrap();
    m.get("fixture").unwrap()
}

async fn sqlite(dir: &std::path::Path, name: &str, read_only: bool) -> Arc<PaneDb> {
    connect(SessionConfig {
        protocol: ProtocolType::Database,
        db: Some(DbConfig {
            engine: "sqlite".into(),
            file: dir.join(name).display().to_string(),
            read_only,
            options: Some(json!({"create":!read_only})),
            ..Default::default()
        }),
        ..Default::default()
    })
    .await
}

fn job() -> Job {
    Job { token: CancellationToken::new(), channel: None }
}

#[tokio::test]
async fn node_relative_addresses_are_not_direct_connections() {
    async fn dialer(node: Option<&str>) -> Arc<crate::db::transport::Dialer> {
        let session = SessionConfig {
            protocol: ProtocolType::Database,
            node: node.map(str::to_owned),
            host: "127.0.0.1".into(),
            ..Default::default()
        };
        crate::db::transport::Dialer::new("test", &session, Arc::new(Sink), std::time::Duration::from_secs(5)).await.unwrap()
    }
    let direct = dialer(None).await;
    let a = dialer(Some("1000000001")).await;
    let b = dialer(Some("1000000002")).await;
    assert!(direct.is_direct());
    assert!(!a.is_direct() && !b.is_direct());
    assert!(!a.same_route(&direct) && !a.same_route(&b));
    let same = dialer(Some("1000000001")).await;
    assert!(a.same_route(&same));
}

async fn sql(p: &PaneDb, sql: &str) -> Vec<Vec<Value>> {
    p.conn("fixture", "").await.unwrap().conn().query(sql).await.unwrap_or_else(|e| panic!("{sql}: {e:#}")).rows
}

fn at(p: &PaneDb, id: &str) -> Value {
    json!({"paneId":id,"database":if p.engine()==Engine::Sqlite {"main"} else {&p.info.database},
        "schema":if p.engine()==Engine::Postgres {"public"} else {""}})
}

async fn execute(a: &PaneDb, b: &PaneDb, mut request: Value) -> Result<Value> {
    request["source"] = at(a, "a");
    request["target"] = at(b, "b");
    let output = run(&job(), a, Some(b), serde_json::from_value(request)?).await?;
    Ok(serde_json::to_value(output)?)
}

async fn copy(a: &PaneDb, b: &PaneDb, name: &str, target: &str, options: Value) -> Result<Value> {
    let pair = json!({"name":name,"target":target});
    let result = execute(a, b, json!({"action":"copyPlan","pairs":[pair],"options":options})).await?;
    let req = json!({"action":"copy","pair":pair,"options":options,"stamp":result[0]["stamp"]});
    execute(a, b, req).await
}

fn compare(name: &str, target: &str) -> Value {
    json!({"action":"compare","pair":{"name":name,"target":target},"options":{}})
}

fn apply(mut req: Value, result: &Value, selection: Value, deletes: bool) -> Value {
    req["action"] = json!("apply");
    req["stamp"] = result["stamp"].clone();
    req["selected"] = selection;
    req["allowDelete"] = json!(deletes);
    req
}

#[tokio::test]
async fn sqlite_schema_and_exact_copy() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    sql(&a,r#"CREATE TABLE "a(b)" (id INTEGER PRIMARY KEY, payload BLOB, s TEXT DEFAULT '', tail TEXT GENERATED ALWAYS AS (substr(s,1,2)) STORED)"#).await;
    sql(&a, r#"CREATE UNIQUE INDEX "ix(q)" ON "a(b)" (substr(s,1,3) DESC) WHERE s IS NOT NULL"#).await;
    sql(&a, r#"INSERT INTO "a(b)"(id,payload,s) VALUES(9223372036854775807,zeroblob(1048600),'a'||char(0)||printf('%.*c',1200000,'x'))"#)
        .await;
    let name = "a(b)";
    let target = "t\"新";
    let req = json!({"action":"schema","pairs":[{"name":name,"target":target}]});
    let result = execute(&a, &b, req.clone()).await.unwrap();
    let create = &result[0]["changes"][0];
    assert_eq!(create["kind"], "table");
    assert_eq!(create["sql"].as_array().unwrap().len(), 2);
    assert_eq!(copy(&a, &b, name, target, json!({"create":true,"data":true})).await.unwrap()["rows"], 1);
    let rows = sql(&b, r#"SELECT id, typeof(id), length(payload),length(CAST(s AS BLOB)),substr(s,-1),hex(tail) FROM "t""新""#).await;
    assert_eq!(rows[0], vec![json!(i64::MAX.to_string()), json!("integer"), json!(1048600), json!(1200002), json!("a"), json!("61")]);
    assert!(copy(&a, &b, name, target, json!({"create":true,"data":true})).await.is_err());
    let data = execute(&a, &b, compare(name, target)).await.unwrap();
    assert_eq!(data["equal"], 1);
    assert_eq!(data["rows"], json!([]));
    assert_eq!(data["key"], json!(["id"]));
    assert_eq!(data["skipped"], json!(["tail"]));
    assert!(copy(&a, &a, name, name, json!({"create":false,"data":true})).await.unwrap_err().to_string().contains("same"));
}

#[tokio::test]
async fn sqlite_rename_and_index_ddl_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    sql(&a, "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT DEFAULT '', phone TEXT)").await;
    sql(&a, "CREATE INDEX ix ON people(name DESC)").await;
    sql(&b, "CREATE TABLE people (id INTEGER PRIMARY KEY, old TEXT DEFAULT '')").await;
    sql(&b, "CREATE TABLE extra (id int)").await;
    let req = json!({"action":"schema","pairs":[{"name":"people","target":"people","renames":[["name","old"]]},{"name":"extra","target":"extra"}]});
    let result = execute(&a, &b, req).await.unwrap();
    assert_eq!(result[1]["changes"][0]["risk"], true);
    assert_eq!(result[0]["changes"][0]["kind"], "rename");
    for c in result[0]["changes"].as_array().unwrap() {
        for stmt in c["sql"].as_array().unwrap() {
            sql(&b, stmt.as_str().unwrap()).await;
        }
    }
    let req = json!({"action":"schema","pairs":[{"name":"people","target":"people"}]});
    let remaining = execute(&a, &b, req.clone()).await.unwrap();
    for c in remaining[0]["changes"].as_array().unwrap() {
        for stmt in c["sql"].as_array().unwrap() {
            sql(&b, stmt.as_str().unwrap()).await;
        }
    }
    let after = execute(&a, &b, req).await.unwrap();
    assert_eq!(after[0]["changes"], json!([]));
}

#[tokio::test]
async fn sqlite_selective_apply_and_concurrency() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE settings (a TEXT NOT NULL, b INTEGER NOT NULL, val TEXT, local TEXT DEFAULT 'local',PRIMARY KEY(b,a))").await;
    }
    sql(&a, "INSERT INTO settings VALUES ('n',1,NULL,'x'),('n',2,'','x'),('n',3,'new','x'),('n',6,'filtered','x')").await;
    sql(&b, "INSERT INTO settings VALUES ('n',1,NULL,'y'),('n',2,NULL,'y'),('n',4,'remove','y')").await;
    let mut req = compare("settings", "settings");
    req["options"] = json!({"exclude":["local"],"filters":[{"column":"b","op":"<","value":"6"}]});
    let result = execute(&a, &b, req.clone()).await.unwrap();
    assert_eq!(result["key"], json!(["b", "a"]));
    assert_eq!(result["equal"], 1);
    assert_eq!(result["rows"][0]["op"], "update");
    assert_eq!(result["rows"][0]["changed"], json!([2]));
    assert_eq!(result["rows"][1]["op"], "insert");
    assert_eq!(result["rows"][2]["op"], "delete");
    let all = apply(req.clone(), &result, json!([0, 1, 2]), false);
    assert!(execute(&a, &b, all).await.unwrap_err().to_string().contains("delete"));
    let chosen = apply(req.clone(), &result, json!([0, 1]), false);
    sql(&b, "UPDATE settings SET val='another writer' WHERE b=2").await;
    assert!(execute(&a, &b, chosen.clone()).await.unwrap_err().to_string().contains("stale"));
    assert_eq!(sql(&b, "SELECT val FROM settings WHERE b=2").await[0][0], "another writer");
    sql(&b, "UPDATE settings SET val=NULL WHERE b=2").await;
    assert_eq!(execute(&a, &b, chosen.clone()).await.unwrap()["rows"], 2);
    assert!(execute(&a, &b, chosen).await.is_err());
    assert_eq!(
        sql(&b, "SELECT val,local FROM settings ORDER BY b").await,
        vec![
            vec![json!(null), json!("y")],
            vec![json!(""), json!("y")],
            vec![json!("new"), json!("local")],
            vec![json!("remove"), json!("y")]
        ]
    );
    let more = execute(&a, &b, req.clone()).await.unwrap();
    sql(&b, "UPDATE settings SET local='external change' WHERE b=4").await;
    assert!(execute(&a, &b, apply(req.clone(), &more, json!([0]), true)).await.unwrap_err().to_string().contains("stale"));
    let more = execute(&a, &b, req.clone()).await.unwrap();
    assert_eq!(execute(&a, &b, apply(req.clone(), &more, json!([0]), true)).await.unwrap()["rows"], 1);
    assert_eq!(execute(&a, &b, req).await.unwrap()["equal"], 3);
}

#[tokio::test]
async fn sqlite_read_only_no_key_partial_key_and_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE nope (id INTEGER NOT NULL,name TEXT UNIQUE)").await;
        sql(p, "CREATE UNIQUE INDEX some ON nope(id) WHERE id>0").await;
        sql(p, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT UNIQUE)").await;
    }
    assert!(execute(&a, &b, compare("nope", "nope")).await.unwrap_err().to_string().contains("noKey"));
    let mut bad = compare("t", "t");
    bad["options"]["key"] = json!(["name"]);
    assert!(execute(&a, &b, bad).await.unwrap_err().to_string().contains("key"));
    sql(&a, "INSERT INTO t VALUES (1,'new'),(2,'taken')").await;
    sql(&b, "INSERT INTO t VALUES (1,'before'),(3,'taken')").await;
    let data = execute(&a, &b, compare("t", "t")).await.unwrap();
    let write = apply(compare("t", "t"), &data, json!([0, 1]), false);
    assert!(execute(&a, &b, write.clone()).await.is_err());
    assert_eq!(sql(&b, "SELECT name FROM t WHERE id=1").await[0][0], "before");
    let ro = sqlite(dir.path(), "b.db", true).await;
    assert!(execute(&a, &ro, write).await.unwrap_err().to_string().contains("readOnly"));
    assert!(copy(&a, &ro, "t", "new", json!({"create":true,"data":true})).await.is_err());
    let mut read = compare("t", "t");
    read["options"]["filters"] = json!([{"column":"name","op":"=","value":"foo' OR 1=1 --"}]);
    assert_eq!(execute(&a, &ro, read).await.unwrap()["rows"], json!([]));
}

#[tokio::test]
async fn sqlite_filtered_export_and_documents() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    sql(&a, "CREATE TABLE t (id INT PRIMARY KEY, s TEXT, payload BLOB)").await;
    sql(&a, "CREATE TABLE \"a|<b>\" (c TEXT)").await;
    sql(&a, "INSERT INTO t VALUES (1,'it''s',x'00ff'),(2,'skip',NULL)").await;
    let path = dir.path().join("filtered.sql");
    let mut req = json!({"action":"export","names":["t"],"path":path,
        "options":{"format":"sql","structure":true,"data":true,"filters":[{"column":"id","op":"=","value":"1"}]}});
    assert_eq!(execute(&a, &b, req.clone()).await.unwrap()["rows"], 1);
    let dump = std::fs::read_to_string(&path).unwrap();
    for stmt in crate::db::sqltext::split(&dump, Engine::Sqlite) {
        sql(&b, stmt.text(&dump)).await;
    }
    assert_eq!(sql(&b, "SELECT id,s,hex(payload) FROM t").await, vec![vec![json!(1), json!("it's"), json!("00FF")]]);
    req["names"] = json!(["t", "a|<b>"]);
    assert!(execute(&a, &b, req.clone()).await.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), dump);
    for f in ["html", "markdown", "xlsx"] {
        let file = dir.path().join(format!("doc.{f}"));
        req["path"] = json!(file);
        req["options"] = json!({"format":f});
        execute(&a, &b, req.clone()).await.unwrap();
        let raw = std::fs::read(file).unwrap();
        if f == "xlsx" {
            assert!(raw.starts_with(b"PK"));
        } else {
            let report = String::from_utf8(raw).unwrap();
            assert!(report.contains("&lt;b&gt;"));
            assert!(!report.contains("it's"));
        }
    }
}

#[tokio::test]
async fn sqlite_rollback_and_cancelled_export() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;
    }
    sql(&a, "WITH RECURSIVE seq(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM seq WHERE x<501) INSERT INTO t SELECT x FROM seq").await;
    sql(&b, "INSERT INTO t VALUES(500)").await;
    assert!(copy(&a, &b, "t", "t", json!({"data":true,"create":false})).await.is_err());
    assert_eq!(sql(&b, "SELECT id FROM t").await, vec![vec![json!(500)]]);
    let opts = json!({"data":true,"create":false,"filters":[{"column":"id","op":"<","value":"500"}]});
    assert_eq!(copy(&a, &b, "t", "t", opts).await.unwrap()["rows"], 499);
    let file = dir.path().join("out.sql");
    let action = json!({"action":"export","source":at(&a,"a"),"names":["t"],"path":file,"options":{"format":"sql","data":true}});
    let j = job();
    j.token.cancel();
    assert!(run(&j, &a, None, serde_json::from_value(action).unwrap()).await.is_err());
    assert!(!file.exists());
}

#[tokio::test]
async fn sqlite_multiple_previews_are_bound_to_their_destinations() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    sql(&a, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;
    sql(&a, "INSERT INTO t VALUES (11)").await;
    let p1 = json!({"name":"t","target":"t1"});
    let p2 = json!({"name":"t","target":"t2"});
    let options = json!({"create":true,"data":true});
    let plan = execute(&a, &b, json!({"action":"copyPlan","pairs":[p1,p2],"options":options})).await.unwrap();
    assert_ne!(plan[0]["stamp"], plan[1]["stamp"]);
    let wrong = json!({"action":"copy","pair":p2,"options":options,"stamp":plan[0]["stamp"]});
    assert!(execute(&a, &b, wrong).await.unwrap_err().to_string().contains("stale"));
    let action = json!({"action":"copy","pair":p2,"options":options,"stamp":plan[1]["stamp"]});
    sql(&a, "INSERT INTO t VALUES (13)").await;
    assert!(execute(&a, &b, action).await.unwrap_err().to_string().contains("stale"));
    assert_eq!(sql(&b, "SELECT count(*) FROM sqlite_master WHERE type='table'").await[0][0], 0);
}

#[tokio::test]
async fn sqlite_reconnect_and_invalid_selection() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE t (n TEXT NOT NULL UNIQUE, value TEXT, secret TEXT)").await;
    }
    sql(&a, "INSERT INTO t VALUES ('x','before','source')").await;
    sql(&b, "INSERT INTO t VALUES ('x','after','target')").await;
    let mut req = compare("t", "t");
    req["options"]["exclude"] = json!(["secret"]);
    let delta = execute(&a, &b, req.clone()).await.unwrap();
    let again = sqlite(dir.path(), "b.db", false).await;
    assert_eq!(delta["key"], json!(["n"]));
    for invalid in [json!([]), json!([0, 0]), json!([1])] {
        assert!(execute(&a, &b, apply(req.clone(), &delta, invalid, false)).await.unwrap_err().to_string().contains("selection"));
    }
    let write = apply(req.clone(), &delta, json!([0]), false);
    assert!(execute(&a, &again, write.clone()).await.unwrap_err().to_string().contains("stale"));
    sql(&a, "UPDATE t SET value='later'").await;
    assert!(execute(&a, &b, write).await.unwrap_err().to_string().contains("stale"));
    assert_eq!(sql(&b, "SELECT value FROM t").await[0][0], "after");
    let delta = execute(&a, &b, req.clone()).await.unwrap();
    sql(&b, "UPDATE t SET secret='do not touch'").await;
    execute(&a, &b, apply(req, &delta, json!([0]), false)).await.unwrap();
    assert_eq!(sql(&b, "SELECT value,secret FROM t").await[0], vec![json!("later"), json!("do not touch")]);
}

#[tokio::test]
async fn sqlite_limit_is_not_a_partial_result() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;
    }
    sql(&a, "WITH RECURSIVE c(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM c WHERE x<50001) INSERT INTO t SELECT x FROM c").await;
    assert!(execute(&a, &b, compare("t", "t")).await.unwrap_err().to_string().contains("limit"));
    let mut req = compare("t", "t");
    req["options"]["filters"] = json!([{"column":"id","op":">","value":"49998"}]);
    let reduced = execute(&a, &b, req).await.unwrap();
    assert_eq!(reduced["rows"].as_array().unwrap().len(), 3);
    assert_eq!(sql(&b, "SELECT count(*) FROM t").await[0][0], 0);
}

#[tokio::test]
async fn sqlite_overview_keeps_errors_separate() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)").await;
        sql(p, "CREATE TABLE no_key (name TEXT)").await;
    }
    sql(&a, "INSERT INTO t VALUES (1,'changed'),(2,'same'),(3,'new')").await;
    sql(&b, "INSERT INTO t VALUES (1,'old'),(2,'same'),(4,'extra')").await;
    let out = execute(
        &a,
        &b,
        json!({"action":"overview","pairs":[
            {"name":"no_key","target":"no_key"},{"name":"t","target":"gone"},{"name":"t","target":"t"}
        ]}),
    )
    .await
    .unwrap();
    assert!(out[0]["error"].as_str().unwrap().contains("noKey"));
    assert!(out[1]["error"].as_str().unwrap().contains("missing"));
    assert_eq!(out[2], json!({"equal":1,"insert":1,"update":1,"delete":1,"error":null,"key":["id"],"skipped":[]}));
}

#[tokio::test]
async fn sqlite_never_delete_an_out_of_scope_source_key() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE t (id TEXT NOT NULL COLLATE NOCASE PRIMARY KEY, flag INTEGER)").await;
    }
    sql(&a, "INSERT INTO t VALUES ('a',0),('b',1)").await;
    sql(&b, "INSERT INTO t VALUES ('A',1),('B',1)").await;
    let mut req = compare("t", "t");
    req["options"]["filters"] = json!([{"column":"flag","op":"=","value":"1"}]);
    let delta = execute(&a, &b, req.clone()).await.unwrap();
    let rows = delta["rows"].as_array().unwrap();
    let deletes = rows.iter().enumerate().filter(|(_, row)| row["op"] == "delete").map(|(i, _)| i).collect::<Vec<_>>();
    assert_eq!(deletes.len(), 2);
    for i in deletes {
        let run = apply(req.clone(), &delta, json!([i]), true);
        assert!(execute(&a, &b, run).await.unwrap_err().to_string().contains("sourceKeyExists"));
    }
    assert_eq!(sql(&b, "SELECT COUNT(*) FROM t").await[0][0], 2);
}

#[tokio::test]
async fn sqlite_same_file_renamed_copy_and_multiple_tables() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    sql(&a, "CREATE TABLE t (id INTEGER PRIMARY KEY, s TEXT)").await;
    sql(&a, "CREATE UNIQUE INDEX on_s ON t(s)").await;
    sql(&a, "INSERT INTO t VALUES(1,'x'),(2,'y')").await;
    assert_eq!(copy(&a, &a, "t", "backup", json!({"create":true,"data":true})).await.unwrap()["rows"], 2);
    assert_eq!(execute(&a, &a, compare("t", "backup")).await.unwrap()["equal"], 2);
    let file = dir.path().join("two.sql");
    execute(&a, &a, json!({"action":"export","names":["t","backup"],"path":file,"options":{"format":"sql","structure":true,"data":true}}))
        .await
        .unwrap();
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM t JOIN backup USING(id)", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
}

/// Each test uses a fresh pair of randomly named tables in the supplied
/// scratch database. No existing table is dropped or truncated.
async fn round_trip(var: &str) {
    let Ok(url) = std::env::var(var) else { return };
    let a = connect(crate::db::live_tests::session_from(&url)).await;
    let b = connect(crate::db::live_tests::session_from(&url)).await;
    let pg = a.engine() == Engine::Postgres;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let s = format!("nt_src_{}", &tag[..12]);
    let t = format!("nt_dst_{}", &tag[..12]);
    let create = if pg {
        format!("CREATE TABLE {s} (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, code varchar(40) UNIQUE NOT NULL, price DECIMAL(20,5), payload BYTEA, note TEXT DEFAULT '', doubled NUMERIC GENERATED ALWAYS AS (price*2) STORED)")
    } else {
        format!("CREATE TABLE {s} (id BIGINT PRIMARY KEY AUTO_INCREMENT, code varchar(40) UNIQUE NOT NULL, price DECIMAL(20,5), payload LONGBLOB, note TEXT, doubled decimal(22,5) AS (price*2) STORED, KEY ix_price (price DESC)) ENGINE=InnoDB COMMENT='Hello, (世界)'")
    };
    sql(&a, &create).await;
    if pg {
        sql(&a, &format!("COMMENT ON COLUMN {s}.code IS 'price''s label'")).await;
        sql(&a, &format!("CREATE INDEX i_{} ON {s}(price DESC) WHERE price IS NOT NULL", &tag[..12])).await;
    }
    let binary = if pg { "decode('00ff','hex')" } else { "X'00ff'" };
    sql(&a,&format!("INSERT INTO {s}(code,price,payload,note) VALUES ('你好',1234567890123.12345,{binary},'it''s'),('beta',NULL,NULL,NULL),('X',-1.23456,NULL,'')")).await;
    let opts = json!({"create":true,"data":true});
    assert_eq!(copy(&a, &b, &s, &t, opts).await.unwrap()["rows"], 3);
    let req = compare(&s, &t);
    assert_eq!(execute(&a, &b, req.clone()).await.unwrap()["equal"], 3);
    sql(&b, &format!("UPDATE {t} SET note='local' WHERE id=1")).await;
    sql(&b, &format!("DELETE FROM {t} WHERE id=2")).await;
    sql(&b, &format!("INSERT INTO {t}(code) VALUES('extra')")).await;
    let delta = execute(&a, &b, req.clone()).await.unwrap();
    assert_eq!(delta["rows"].as_array().unwrap().len(), 3, "{delta}");
    assert_eq!(execute(&a, &b, apply(req.clone(), &delta, json!([0, 1, 2]), true)).await.unwrap()["rows"], 3);
    assert_eq!(execute(&a, &b, req.clone()).await.unwrap()["equal"], 3);
    sql(&a, &format!("ALTER TABLE {s} ADD COLUMN extra_col INTEGER DEFAULT 0")).await;
    let diff = execute(&a, &b, json!({"action":"schema","pairs":[{"name":s,"target":t}]})).await.unwrap();
    let add = diff[0]["changes"].as_array().unwrap().iter().find(|c| c["name"] == "extra_col").unwrap();
    sql(&b, add["sql"][0].as_str().unwrap()).await;
    assert_eq!(execute(&a, &b, req).await.unwrap()["equal"], 3);
    sql(&b, &format!("DROP TABLE {t}")).await;
    sql(&a, &format!("DROP TABLE {s}")).await;
}

#[tokio::test]
#[ignore = "requires NEXTERM_TEST_PG"]
async fn postgres_tools() {
    round_trip("NEXTERM_TEST_PG").await;
}

#[tokio::test]
#[ignore = "requires NEXTERM_TEST_MYSQL"]
async fn mysql_tools() {
    round_trip("NEXTERM_TEST_MYSQL").await;
}

#[tokio::test]
async fn sqlite_foreign_keys_and_restore_order() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    sql(&a, "CREATE TABLE parent (a INTEGER,b INTEGER,PRIMARY KEY(b,a))").await;
    sql(&a, "CREATE TABLE child (id INTEGER PRIMARY KEY,x INTEGER,y INTEGER, FOREIGN KEY (x,y) REFERENCES parent(b,a) ON DELETE CASCADE)")
        .await;
    sql(&a, "INSERT INTO parent VALUES (1,2)").await;
    sql(&a, "INSERT INTO child VALUES (3,2,1)").await;
    sql(&b, "CREATE TABLE child (id INTEGER PRIMARY KEY,x INTEGER,y INTEGER)").await;
    let diff = execute(&a, &b, json!({"action":"schema","pairs":[{"name":"child","target":"child"}]})).await.unwrap();
    assert_eq!(diff[0]["parents"], json!(["parent"]));
    let fk = &diff[0]["changes"][0];
    assert_eq!(fk["kind"], "foreign");
    assert_eq!(fk["sql"], json!([]));
    assert!(fk["source"].as_str().unwrap().contains("ON DELETE CASCADE"));
    let file = dir.path().join("tables.sql");
    execute(
        &a,
        &b,
        json!({"action":"export","names":["child","parent"],"path":file,"options":{"format":"sql","structure":true,"data":true}}),
    )
    .await
    .unwrap();
    let restored = rusqlite::Connection::open_in_memory().unwrap();
    restored.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    restored.execute_batch(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(restored.query_row("SELECT count(*) FROM child", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    sql(&a, "CREATE TABLE mutual_1 (id INTEGER PRIMARY KEY,other INTEGER REFERENCES mutual_2(id))").await;
    sql(&a, "CREATE TABLE mutual_2 (id INTEGER PRIMARY KEY,other INTEGER REFERENCES mutual_1(id))").await;
    let error = execute(&a,&b,json!({"action":"export","names":["mutual_1","mutual_2"],"path":dir.path().join("cycle.sql"),"options":{"format":"sql","structure":true}})).await.unwrap_err();
    assert!(error.to_string().contains("cycle"));
}

async fn cross_database(var: &str) {
    let (Ok(source), Ok(target)) = (std::env::var(var), std::env::var(format!("{var}_COPY"))) else { return };
    let a = connect(crate::db::live_tests::session_from(&source)).await;
    let b = connect(crate::db::live_tests::session_from(&target)).await;
    let pg = a.engine() == Engine::Postgres;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let parent = format!("nt_parent_{}", &tag[..12]);
    let child = format!("nt_child_{}", &tag[..12]);
    let serial = if pg { "BIGSERIAL" } else { "BIGINT AUTO_INCREMENT" };
    let blob = if pg { "BYTEA" } else { "LONGBLOB" };
    let large = if pg { "decode(repeat('fa',1048590),'hex')" } else { "UNHEX(REPEAT('fa',1048590))" };
    sql(&a, &format!("CREATE TABLE {parent} (id {serial} PRIMARY KEY, name VARCHAR(128) NOT NULL, tag INTEGER CHECK(tag>0))")).await;
    sql(&a, &format!("CREATE TABLE {child} (id INT PRIMARY KEY, parent_id BIGINT, payload {blob})")).await;
    sql(
        &a,
        &format!("ALTER TABLE {child} ADD CONSTRAINT fk_{} FOREIGN KEY (parent_id) REFERENCES {parent}(id) ON DELETE CASCADE", &tag[..12]),
    )
    .await;
    sql(&a, &format!("INSERT INTO {parent}(name,tag) VALUES('test'' 测试',1)")).await;
    sql(&a, &format!("INSERT INTO {child} VALUES(1,1,{large})")).await;
    for name in [&parent, &child] {
        let res = copy(&a, &b, name, name, json!({"create":true,"data":true})).await.unwrap();
        assert_eq!(res["rows"], 1);
        let diff = execute(&a, &b, json!({"action":"schema","pairs":[{"name":name,"target":name}]})).await.unwrap();
        assert_eq!(diff[0]["changes"], json!([]), "{diff}");
    }
    assert_eq!(sql(&b, &format!("SELECT octet_length(payload) FROM {child}")).await[0][0], 1048590);
    let diff = execute(&a, &b, compare(&child, &child)).await.unwrap();
    assert_eq!(diff["equal"], 1);
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("restore.sql");
    execute(&a, &b, json!({"action":"export","names":[child,parent],"path":file,"options":{"format":"sql","structure":true,"data":true}}))
        .await
        .unwrap();
    let dump = std::fs::read_to_string(file).unwrap();
    assert!(!dump.contains(&format!("`{}`.", a.info.database)));
    for t in [&child, &parent] {
        sql(&b, &format!("DROP TABLE {t}")).await;
    }
    for stmt in crate::db::sqltext::split(&dump, b.engine()) {
        let s = stmt.text(&dump);
        let mut g = b.conn("fixture", "").await.unwrap();
        g.conn().run(s, 0).await.unwrap_or_else(|e| panic!("{}: {e:#}", s.chars().take(140).collect::<String>()));
    }
    assert_eq!(execute(&a, &b, compare(&child, &child)).await.unwrap()["equal"], 1);
    sql(&b, &format!("INSERT INTO {parent}(name,tag) VALUES('next',2)")).await;
    assert_eq!(sql(&b, &format!("SELECT MAX(id) FROM {parent}")).await[0][0], 2);
    sql(&b, &format!("DELETE FROM {parent} WHERE id=1")).await;
    assert_eq!(sql(&b, &format!("SELECT COUNT(*) FROM {child}")).await[0][0], 0);
    for t in [&child, &parent] {
        sql(&a, &format!("DROP TABLE {t}")).await;
        sql(&b, &format!("DROP TABLE {t}")).await;
    }
}

#[tokio::test]
#[ignore = "requires NEXTERM_TEST_PG and NEXTERM_TEST_PG_COPY"]
async fn postgres_cross_database() {
    cross_database("NEXTERM_TEST_PG").await;
}

#[tokio::test]
#[ignore = "requires NEXTERM_TEST_MYSQL and NEXTERM_TEST_MYSQL_COPY"]
async fn mysql_cross_database() {
    cross_database("NEXTERM_TEST_MYSQL").await;
}

#[test]
fn sqlserver_keeps_identity_filters_and_quoting() {
    use catalog::{Column, Index};
    let e = Engine::Sqlserver;
    let table = Table {
        at: TableRef { database: "warehouse".into(), schema: "dbo".into(), name: "t]x".into(), kind: "table".into() },
        columns: vec![
            Column {
                name: "id".into(),
                ty: "bigint".into(),
                identity: "IDENTITY(100,2)".into(),
                nullable: false,
                comment: String::new(),
                default: None,
                generated: String::new(),
                definition: None,
            },
            Column {
                name: "name".into(),
                ty: "nvarchar(40)".into(),
                identity: String::new(),
                nullable: true,
                comment: String::new(),
                default: None,
                generated: String::new(),
                definition: None,
            },
        ],
        indexes: vec![
            Index {
                name: "pk".into(),
                columns: vec!["id".into()],
                primary: true,
                unique: true,
                constraint: true,
                partial: false,
                suffix: "([id])".into(),
            },
            Index {
                name: "filter".into(),
                columns: vec!["name".into()],
                primary: false,
                unique: true,
                constraint: false,
                partial: true,
                suffix: "([name] DESC) WHERE [name] IS NOT NULL".into(),
            },
        ],
        comment: String::new(),
        foreign_keys: vec![],
        checks: Default::default(),
        storage: String::new(),
        native: None,
    };
    assert_eq!(table.keys(), vec![vec!["id".to_owned()]]);
    let ddl = schema::create(e, &table, &table.at).unwrap();
    assert!(ddl[0].starts_with("CREATE TABLE [warehouse].[dbo].[t]]x]"));
    assert!(ddl[0].contains("[id] bigint IDENTITY(100,2) NOT NULL"));
    assert!(ddl[1].contains("([name] DESC) WHERE [name] IS NOT NULL"));
    let select = rows::select(
        e,
        &table,
        &["id".into()],
        &[rows::Filter { column: "name".into(), op: "=".into(), value: "O'Neil".into() }],
        true,
        Some(17),
    )
    .unwrap();
    assert_eq!(select, "SELECT TOP (17) [id] FROM [warehouse].[dbo].[t]]x] WITH (UPDLOCK, HOLDLOCK) WHERE [name] = N'O''Neil'");
}

#[test]
fn native_definitions_ignore_quoted_parentheses_and_commas() {
    let sql =
        "CREATE TABLE \"demo(\" (\"it)s\" VARCHAR(31) DEFAULT 'a,b''c', price DECIMAL(10,2), c TEXT AS (substr(\"it)s\",1,2))) STRICT";
    let (suffix, parts) = catalog::body(Engine::Sqlite, sql).unwrap();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[1], "price DECIMAL(10,2)");
    assert!(suffix.ends_with(" STRICT"));
    assert!(catalog::body(Engine::Mysql, "CREATE TABLE t (a int").is_err());
}

#[tokio::test]
async fn sqlite_cancel_after_first_write_batch_rolls_back() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE batch_test (id INTEGER PRIMARY KEY)").await;
    }
    sql(&a, "WITH RECURSIVE c(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM c WHERE x<1100) INSERT INTO batch_test SELECT x FROM c").await;
    sql(&b, "INSERT INTO batch_test VALUES(-1)").await;
    let pair = json!({"name":"batch_test","target":"batch_test"});
    let options = json!({"create":false,"data":true});
    let previews = execute(&a, &b, json!({"action":"copyPlan","pairs":[pair],"options":options})).await.unwrap();
    let req = json!({"action":"copy","source":at(&a,"a"),"target":at(&b,"b"),"pair":pair,"options":options,"stamp":previews[0]["stamp"]});
    let token = a.register("copy");
    let pane = a.clone();
    let channel = Channel::new(move |event| {
        if let tauri::ipc::InvokeResponseBody::Json(msg) = event {
            let progress: Value = serde_json::from_str(&msg).unwrap();
            if progress["side"] == "copy" && progress["rows"] == 250 {
                pane.cancel("copy");
            }
        }
        Ok(())
    });
    let job = Job { token, channel: Some(channel) };
    let result = run(&job, &a, Some(&b), serde_json::from_value(req).unwrap()).await;
    assert!(job.token.is_cancelled());
    assert!(result.err().unwrap().to_string().contains("cancelled"));
    assert_eq!(sql(&b, "SELECT * FROM batch_test").await, vec![vec![json!(-1)]]);
}

async fn replace_plan(a: &PaneDb, b: &PaneDb, names: &[&str]) -> Result<(Value, Value)> {
    let pairs = json!(names.iter().map(|n| json!({"name":n,"target":n})).collect::<Vec<_>>());
    let options = json!({"create":true,"data":true,"replace":true});
    let plans = execute(a, b, json!({"action":"copyPlan","pairs":pairs,"options":options})).await?;
    let stamps = plans.as_array().unwrap().iter().map(|p| p["stamp"].clone()).collect::<Vec<_>>();
    Ok((plans, json!({"action":"replace","pairs":pairs,"options":options,"stamps":stamps})))
}

async fn replace(a: &PaneDb, b: &PaneDb, names: &[&str]) -> Result<Value> {
    let (_, request) = replace_plan(a, b, names).await?;
    execute(a, b, request).await
}

#[tokio::test]
async fn sqlite_replace_leaves_nothing_of_the_old_table() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    sql(&a, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)").await;
    sql(&a, "CREATE INDEX ix ON t(name)").await;
    sql(&a, "INSERT INTO t VALUES (1,'one'),(2,'two')").await;
    sql(&b, "CREATE TABLE t (id INTEGER PRIMARY KEY, junk TEXT NOT NULL)").await;
    sql(&b, "CREATE INDEX ix ON t(junk)").await;
    sql(&b, "INSERT INTO t VALUES (1,'x'),(7,'y'),(8,'z')").await;
    let (plans, request) = replace_plan(&a, &b, &["t"]).await.unwrap();
    assert_eq!(plans[0]["drop"], "DROP TABLE \"main\".\"t\"");
    assert_eq!((&plans[0]["discarded"], &plans[0]["rows"]), (&json!(3), &json!(2)));
    // The per-table copy never drops anything.
    let single = json!({"action":"copy","pair":{"name":"t","target":"t"},"options":request["options"],"stamp":plans[0]["stamp"]});
    assert!(execute(&a, &b, single).await.is_err());
    // Rows that arrive in a busy source after the preview are copied too.
    sql(&a, "INSERT INTO t VALUES (3,'three')").await;
    assert_eq!(execute(&a, &b, request.clone()).await.unwrap()["rows"], 3);
    assert_eq!(execute(&a, &b, compare("t", "t")).await.unwrap()["equal"], 3);
    let diff = execute(&a, &b, json!({"action":"schema","pairs":[{"name":"t","target":"t"}]})).await.unwrap();
    assert_eq!(diff[0]["changes"], json!([]));
    // A target whose structure changed since the preview is not dropped.
    assert!(execute(&a, &b, request).await.unwrap_err().to_string().contains("stale"));
    // A target that does not exist yet is just created.
    sql(&a, "CREATE TABLE fresh (id INTEGER)").await;
    let (plans, request) = replace_plan(&a, &b, &["fresh"]).await.unwrap();
    assert_eq!(plans[0]["drop"], Value::Null);
    execute(&a, &b, request).await.unwrap();
}

#[tokio::test]
async fn sqlite_replace_never_drops_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let same = sqlite(dir.path(), "a.db", false).await;
    sql(&a, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;
    sql(&a, "CREATE TABLE u (id INTEGER PRIMARY KEY)").await;
    sql(&a, "INSERT INTO t VALUES (1)").await;
    assert!(replace(&a, &same, &["t"]).await.unwrap_err().to_string().contains("same"));
    // Not even as the target of another pair.
    let pairs = json!([{"name":"t","target":"u"},{"name":"u","target":"v"}]);
    let req = json!({"action":"copyPlan","pairs":pairs,"options":{"create":true,"data":true,"replace":true}});
    assert!(execute(&a, &same, req).await.unwrap_err().to_string().contains("same"));
    assert_eq!(sql(&a, "SELECT COUNT(*) FROM t").await[0][0], 1);
}

#[tokio::test]
async fn sqlite_replace_related_tables() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE parent (id INTEGER PRIMARY KEY)").await;
        sql(p, "CREATE TABLE child (id INTEGER PRIMARY KEY, p INTEGER NOT NULL REFERENCES parent(id) ON DELETE CASCADE)").await;
    }
    sql(&a, "INSERT INTO parent VALUES (1)").await;
    sql(&a, "INSERT INTO child VALUES (10,1)").await;
    sql(&b, "INSERT INTO parent VALUES (5)").await;
    sql(&b, "INSERT INTO child VALUES (50,5)").await;
    // Dropping only the parent would cascade into a table that was not selected.
    let error = replace(&a, &b, &["parent"]).await.unwrap_err().to_string();
    assert!(error.contains("referenced") && error.contains("child"), "{error}");
    assert!(replace(&a, &b, &["child", "parent"]).await.unwrap_err().to_string().contains("cycle"));
    assert_eq!(sql(&b, "SELECT id FROM child").await, vec![vec![json!(50)]]);
    assert_eq!(replace(&a, &b, &["parent", "child"]).await.unwrap()["rows"], 2);
    assert_eq!(sql(&b, "SELECT c.id,p.id FROM child c JOIN parent p ON p.id=c.p").await, vec![vec![json!(10), json!(1)]]);
    // A new table needs the parent it references.
    sql(&b, "DROP TABLE child").await;
    sql(&b, "DROP TABLE parent").await;
    assert!(replace(&a, &b, &["child"]).await.unwrap_err().to_string().contains("parentMissing"));
}

#[tokio::test]
async fn sqlite_replace_rolls_back_every_table() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(dir.path(), "a.db", false).await;
    let b = sqlite(dir.path(), "b.db", false).await;
    for p in [&a, &b] {
        sql(p, "CREATE TABLE ok (id INTEGER PRIMARY KEY)").await;
    }
    sql(&a, "INSERT INTO ok VALUES (1)").await;
    sql(&a, "CREATE TABLE bad (id INTEGER PRIMARY KEY, n INTEGER CHECK (n > 0))").await;
    sql(&a, "PRAGMA ignore_check_constraints = ON").await;
    sql(&a, "INSERT INTO bad VALUES (1,-1)").await;
    sql(&b, "CREATE TABLE bad (old TEXT)").await;
    sql(&b, "INSERT INTO ok VALUES (9)").await;
    sql(&b, "INSERT INTO bad VALUES ('keep')").await;
    assert!(replace(&a, &b, &["ok", "bad"]).await.is_err());
    assert_eq!(sql(&b, "SELECT id FROM ok").await, vec![vec![json!(9)]]);
    assert_eq!(sql(&b, "SELECT old FROM bad").await, vec![vec![json!("keep")]]);
    let ro = sqlite(dir.path(), "b.db", true).await;
    assert!(replace(&a, &ro, &["ok"]).await.unwrap_err().to_string().contains("readOnly"));
}

/// Replaces related tables in the second scratch database and checks that a failure keeps
/// the old ones. Only randomly named tables created here are touched.
async fn replace_live(var: &str) {
    let (Ok(source), Ok(target)) = (std::env::var(var), std::env::var(format!("{var}_COPY"))) else { return };
    let a = connect(crate::db::live_tests::session_from(&source)).await;
    let b = connect(crate::db::live_tests::session_from(&target)).await;
    let pg = a.engine() == Engine::Postgres;
    let tag = &uuid::Uuid::new_v4().simple().to_string()[..12];
    let (parent, child, bad) = (format!("nt_p_{tag}"), format!("nt_c_{tag}"), format!("nt_x_{tag}"));
    let serial = if pg { "BIGSERIAL" } else { "BIGINT AUTO_INCREMENT" };
    for p in [&a, &b] {
        sql(p, &format!("CREATE TABLE {parent} (id {serial} PRIMARY KEY, up BIGINT, tag INTEGER, CONSTRAINT k_{tag} CHECK (tag > 0), CONSTRAINT s_{tag} FOREIGN KEY (up) REFERENCES {parent}(id))")).await;
        sql(p, &format!("CREATE TABLE {child} (id INT PRIMARY KEY, parent_id BIGINT NOT NULL, CONSTRAINT f_{tag} FOREIGN KEY (parent_id) REFERENCES {parent}(id) ON DELETE CASCADE)")).await;
    }
    sql(&a, &format!("INSERT INTO {parent}(tag) VALUES (1),(2)")).await;
    sql(&a, &format!("INSERT INTO {child} VALUES (1,2)")).await;
    sql(&b, &format!("INSERT INTO {parent}(id,tag) VALUES (70,7),(80,8)")).await;
    sql(&b, &format!("INSERT INTO {child} VALUES (5,80)")).await;
    assert!(replace(&a, &b, &[&parent]).await.unwrap_err().to_string().contains("referenced"));
    assert!(replace(&a, &a, &[&parent, &child]).await.unwrap_err().to_string().contains("same"));
    // A second connection to the source's server is recognised whatever its address.
    let again = connect(crate::db::live_tests::session_from(&source.replace("127.0.0.1", "localhost"))).await;
    assert!(replace(&a, &again, &[&parent, &child]).await.unwrap_err().to_string().contains("same"));

    // A stale stamp on any table stops the whole run.
    sql(&a, &format!("CREATE TABLE {bad} (id INT PRIMARY KEY, parent_id BIGINT, n INT)")).await;
    sql(&a, &format!("INSERT INTO {bad} VALUES (1,1,1)")).await;
    let (_, mut request) = replace_plan(&a, &b, &[&parent, &child, &bad]).await.unwrap();
    request["stamps"][2] = json!("other");
    assert!(execute(&a, &b, request.clone()).await.unwrap_err().to_string().contains("stale"));
    let before = sql(&b, &format!("SELECT id FROM {parent} ORDER BY id")).await;
    assert_eq!(before, vec![vec![json!(70)], vec![json!(80)]]);

    let (plans, request) = replace_plan(&a, &b, &[&parent, &child, &bad]).await.unwrap();
    assert_eq!((&plans[0]["discarded"], &plans[2]["drop"]), (&json!(2), &Value::Null));
    assert_eq!(execute(&a, &b, request).await.unwrap()["rows"], 4);
    for name in [&parent, &child, &bad] {
        assert_eq!(execute(&a, &b, compare(name, name)).await.unwrap()["rows"], json!([]), "{name}");
        let diff = execute(&a, &b, json!({"action":"schema","pairs":[{"name":name,"target":name}]})).await.unwrap();
        assert_eq!(diff[0]["changes"], json!([]), "{diff}");
    }
    // Twice in a row, with the constraint names of the first run in place.
    assert_eq!(replace(&a, &b, &[&parent, &child]).await.unwrap()["rows"], 3);
    sql(&b, &format!("INSERT INTO {parent}(tag) VALUES (3)")).await;
    assert_eq!(sql(&b, &format!("SELECT MAX(id) FROM {parent}")).await[0][0], 3);

    // Only the child, with a row whose parent the target does not have: nothing is replaced.
    sql(&b, &format!("DELETE FROM {parent} WHERE id=2")).await;
    sql(&b, &format!("INSERT INTO {child} VALUES (77,1)")).await;
    replace(&a, &b, &[&child]).await.unwrap_err();
    assert_eq!(sql(&b, &format!("SELECT id FROM {child}")).await, vec![vec![json!(77)]]);
    assert_eq!(replace(&a, &b, &[&parent, &child]).await.unwrap()["rows"], 3);

    // Cancelled while the rows are copied: the old rows stay.
    let batch = (10..1200).map(|i| format!("({i},1)")).collect::<Vec<_>>().join(",");
    sql(&a, &format!("INSERT INTO {parent}(id,tag) VALUES {batch}")).await;
    let (_, mut request) = replace_plan(&a, &b, &[&parent, &child]).await.unwrap();
    request["source"] = at(&a, "a");
    request["target"] = at(&b, "b");
    let token = a.register("replace");
    let pane = a.clone();
    let channel = Channel::new(move |event| {
        if let tauri::ipc::InvokeResponseBody::Json(msg) = event {
            let progress: Value = serde_json::from_str(&msg).unwrap();
            if progress["side"] == "copy" && progress["rows"] == 250 {
                pane.cancel("replace");
            }
        }
        Ok(())
    });
    let job = Job { token, channel: Some(channel) };
    let error = run(&job, &a, Some(&b), serde_json::from_value(request).unwrap()).await.err().unwrap();
    assert!(format!("{error:#}").contains("cancelled"), "{error:#}");
    assert_eq!(sql(&b, &format!("SELECT COUNT(*) FROM {parent}")).await[0][0], 2);
    let left = if pg {
        "SELECT relname FROM pg_class WHERE relname LIKE '%nexterm%'"
    } else {
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA=DATABASE() AND TABLE_NAME LIKE '%nexterm%'"
    };
    assert_eq!(sql(&b, left).await, Vec::<Vec<Value>>::new());
    for p in [&a, &b] {
        for name in [&bad, &child, &parent] {
            sql(p, &format!("DROP TABLE {name}")).await;
        }
    }
}

#[tokio::test]
#[ignore = "requires NEXTERM_TEST_PG and NEXTERM_TEST_PG_COPY"]
async fn postgres_replace() {
    replace_live("NEXTERM_TEST_PG").await;
}

#[tokio::test]
#[ignore = "requires NEXTERM_TEST_MYSQL and NEXTERM_TEST_MYSQL_COPY"]
async fn mysql_replace() {
    replace_live("NEXTERM_TEST_MYSQL").await;
}

#[test]
fn mysql_stage_keeps_the_options_and_renames_constraints() {
    let native = "CREATE TABLE `t` (\n  `id` int NOT NULL,\n  `s` varchar(9) DEFAULT 'a),CONSTRAINT ',\n  PRIMARY KEY (`id`),\n  CONSTRAINT `c``1` CHECK ((`id` > 0))\n) ENGINE=InnoDB COMMENT='x'\nPARTITION BY HASH (`id`)";
    let table = Table {
        at: TableRef { database: "d".into(), schema: String::new(), name: "t".into(), kind: "table".into() },
        columns: vec![],
        indexes: vec![],
        comment: String::new(),
        foreign_keys: vec![],
        checks: Default::default(),
        storage: "InnoDB".into(),
        native: Some(native.into()),
    };
    let expected = |check: &str| {
        format!("CREATE TABLE `d`.`n` (\n  `id` int NOT NULL,\n  `s` varchar(9) DEFAULT 'a),CONSTRAINT ',\n  PRIMARY KEY (`id`),\n  CONSTRAINT {check} CHECK ((`id` > 0))\n) ENGINE=InnoDB COMMENT='x'\nPARTITION BY HASH (`id`)")
    };
    let (sql, rename) = replace::stage_sql(&table, "n", false);
    assert_eq!(sql, expected("`n_c0`"));
    assert_eq!(rename, ["ALTER TABLE `d`.`t` DROP CHECK `n_c0`, ADD CONSTRAINT `c``1` CHECK ((`id` > 0))"]);
    assert_eq!(replace::stage_sql(&table, "n", true), (expected("`c``1`"), vec![]));
}
