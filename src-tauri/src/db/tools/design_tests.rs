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
    m.connect("design", session, Arc::new(Sink)).await.unwrap();
    m.get("design").unwrap()
}

async fn sqlite(dir: &std::path::Path, read_only: bool) -> Arc<PaneDb> {
    connect(SessionConfig {
        protocol: ProtocolType::Database,
        db: Some(DbConfig {
            engine: "sqlite".into(),
            file: dir.join("d.db").display().to_string(),
            read_only,
            options: Some(json!({"create": !read_only})),
            ..Default::default()
        }),
        ..Default::default()
    })
    .await
}

async fn sql(p: &PaneDb, text: &str) -> Vec<Vec<Value>> {
    p.conn("fixture", "").await.unwrap().conn().query(text).await.unwrap_or_else(|e| panic!("{text}: {e:#}")).rows
}

fn table(p: &PaneDb, name: &str) -> TableRef {
    let e = p.engine();
    TableRef {
        database: if e == Engine::Sqlite { "main".into() } else { p.info.database.clone() },
        schema: match e {
            Engine::Postgres => "public".into(),
            Engine::Sqlserver => "dbo".into(),
            _ => String::new(),
        },
        name: name.into(),
        kind: "table".into(),
    }
}

/// What the frontend sends back for an unchanged table.
fn unchanged(d: &Design) -> Value {
    let mut v = serde_json::to_value(d).unwrap();
    for key in ["columns", "indexes"] {
        for x in v[key].as_array_mut().unwrap() {
            x["orig"] = x["name"].clone();
        }
    }
    v
}

fn col<'v>(v: &'v mut Value, name: &str) -> &'v mut Value {
    v["columns"].as_array_mut().unwrap().iter_mut().find(|c| c["orig"] == name).unwrap()
}

fn index<'v>(v: &'v mut Value, name: &str) -> &'v mut Value {
    v["indexes"].as_array_mut().unwrap().iter_mut().find(|c| c["orig"] == name).unwrap()
}

fn drop_col(v: &mut Value, name: &str) {
    v["columns"].as_array_mut().unwrap().retain(|c| c["orig"] != name);
}

async fn save(p: &PaneDb, name: &str, stamp: &str, wanted: &Value) -> Result<()> {
    let w: Wanted = serde_json::from_value(wanted.clone()).unwrap();
    apply(p, &table(p, name), &w, stamp, "x", &CancellationToken::new()).await
}

async fn preview(p: &PaneDb, name: &str, stamp: &str, wanted: &Value) -> Result<Plan> {
    let w: Wanted = serde_json::from_value(wanted.clone()).unwrap();
    super::preview(p, &table(p, name), &w, stamp).await
}

/// Load, edit, save, and check that the result is exactly what was asked for.
async fn edit(p: &PaneDb, name: &str, change: impl FnOnce(&mut Value)) -> Value {
    let before = load(p, &table(p, name)).await.unwrap();
    let mut v = unchanged(&before);
    assert_eq!(preview(p, name, &before.stamp, &v).await.unwrap(), Plan::default(), "no edit, no statement");
    change(&mut v);
    eprintln!("{:#?}", preview(p, name, &before.stamp, &v).await.unwrap());
    save(p, name, &before.stamp, &v).await.unwrap_or_else(|e| panic!("{e:#}"));
    let now = v["name"].as_str().unwrap().to_owned();
    let after = load(p, &table(p, &now)).await.unwrap();
    let mut got = unchanged(&after);
    // Saving the same request against the new table changes nothing more.
    for key in ["columns", "indexes"] {
        for x in v[key].as_array_mut().unwrap() {
            x["orig"] = x["name"].clone();
        }
    }
    // SQLite numbers the indexes of UNIQUE constraints again.
    let locked = |v: &Value| v["indexes"].as_array().unwrap().iter().filter(|i| i["locked"] == true).cloned().collect::<Vec<_>>();
    let theirs = locked(&got);
    let list = v["indexes"].as_array_mut().unwrap();
    list.retain(|i| i["locked"] != true);
    list.extend(theirs);
    let again = preview(p, &now, &after.stamp, &v).await.unwrap();
    assert_eq!(again, Plan::default(), "{got:#}");
    got["stamp"] = json!(after.stamp);
    got
}

#[test]
fn splits_definitions_into_clauses() {
    let kinds = |e, s: &str| clauses(e, s).into_iter().map(|c| (c.kind, c.text)).collect::<Vec<_>>();
    use Kind::*;
    let c = |k, s: &str| (k, s.to_owned());
    assert_eq!(
        kinds(
            Engine::Mysql,
            "set('a','DEFAULT') CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL /*!80023 INVISIBLE */ DEFAULT 'it''s \\' COMMENT' COMMENT 'NOT NULL, x'"
        ),
        vec![
            c(Type, "set('a','DEFAULT')"),
            c(Charset, "CHARACTER SET utf8mb4"),
            c(Charset, "COLLATE utf8mb4_bin"),
            c(NotNull, "NOT NULL"),
            c(Other, "/*!80023 INVISIBLE */"),
            c(Default, "DEFAULT 'it''s \\' COMMENT'"),
            c(Comment, "COMMENT 'NOT NULL, x'"),
        ]
    );
    assert_eq!(
        kinds(Engine::Mysql, "timestamp(3) NULL DEFAULT NULL ON UPDATE CURRENT_TIMESTAMP(3)"),
        vec![c(Type, "timestamp(3)"), c(Null, "NULL"), c(Default, "DEFAULT NULL"), c(OnUpdate, "ON UPDATE CURRENT_TIMESTAMP(3)")]
    );
    assert_eq!(
        kinds(Engine::Sqlite, "INTEGER CONSTRAINT nn NOT NULL REFERENCES p(id) ON DELETE SET NULL NOT DEFERRABLE DEFAULT (1+2) CHECK (x IS NOT NULL)"),
        vec![
            c(Type, "INTEGER"),
            c(NotNull, "CONSTRAINT nn NOT NULL"),
            c(Constraint, "REFERENCES p(id) ON DELETE SET NULL NOT DEFERRABLE"),
            c(Default, "DEFAULT (1+2)"),
            c(Check, "CHECK (x IS NOT NULL)"),
        ]
    );
    assert_eq!(
        kinds(Engine::Mysql, "int(11) NOT NULL INVISIBLE DEFAULT 3 COMMENT 'x'"),
        vec![c(Type, "int(11)"), c(NotNull, "NOT NULL"), c(Other, "INVISIBLE"), c(Default, "DEFAULT 3"), c(Comment, "COMMENT 'x'")]
    );
    assert_eq!(
        kinds(Engine::Sqlite, "INTEGER PRIMARY KEY/* k */DESC -- x\nNOT NULL"),
        vec![c(Type, "INTEGER"), c(Primary, "PRIMARY KEY DESC"), c(NotNull, "NOT NULL")]
    );
    assert_eq!(kinds(Engine::Sqlite, "PRIMARY KEY"), vec![c(Primary, "PRIMARY KEY")]);
    assert_eq!(
        kinds(Engine::Sqlite, "TEXT GENERATED ALWAYS AS (a || 'AS') STORED"),
        vec![c(Type, "TEXT"), c(Generated, "GENERATED ALWAYS AS (a || 'AS') STORED")]
    );
}

#[test]
fn typed_text_stays_one_fragment() {
    for ok in ["varchar(20)", "enum('a,b',';')", "decimal(10, 2)", "ARRAY[1,2]", "'x'", "(now() + interval '1 day')"] {
        assert!(fragment(Engine::Postgres, ok), "{ok}");
    }
    for bad in ["int; DROP TABLE t", "int, b int", "int -- x", "int /* x */", "'open", "f(1", "1)", "'a\\'"] {
        assert!(!fragment(Engine::Mysql, bad), "{bad}");
    }
}

#[test]
fn defaults_are_a_single_expression() {
    for (e, ok) in [
        (Engine::Mysql, "CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3)"),
        (Engine::Mysql, "NULL ON UPDATE CURRENT_TIMESTAMP"),
        (Engine::Postgres, "'a' COLLATE \"C\""),
        (Engine::Postgres, "lower('CHECK') || 'x'"),
        (Engine::Sqlite, "(1 IS NOT NULL)"),
    ] {
        assert!(default_only(e, ok), "{ok}");
    }
    for bad in ["0 CHECK (a >= 0)", "0 UNIQUE", "0 NOT NULL", "0 DEFAULT 1", "0 REFERENCES p(id)", "'a' COLLATE NOCASE", "1; DROP TABLE t"] {
        assert!(!default_only(Engine::Sqlite, bad), "{bad}");
    }
    assert!(!default_only(Engine::Mysql, "0 AUTO_INCREMENT") && !default_only(Engine::Mysql, "0 INVISIBLE"));
}

#[test]
fn names_in_use_are_freed_first() {
    let steps = |names: &[&str], todo: &[(&str, &str)]| {
        let s = |x: &&str| x.to_string();
        rename_steps(Engine::Sqlserver, names.iter().map(s).collect(), todo.iter().map(|(a, b)| (s(a), s(b))).collect())
            .map_err(|e| e.to_string())
            .unwrap_or_else(|e| vec![(e, String::new())])
            .into_iter()
            .map(|(a, b)| format!("{a}>{b}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(steps(&["a", "b"], &[("a", "b"), ("b", "c")]), "b>c a>b");
    assert_eq!(steps(&["a", "b", "__nexterm_tmp_1"], &[("a", "b"), ("b", "a")]), "a>__nexterm_tmp_2 b>a __nexterm_tmp_2>b");
    assert_eq!(steps(&["a"], &[("a", "A")]), "a>A");
    // Held by something that stays: an error, not an endless search for a free name.
    assert_eq!(steps(&["a", "PK"], &[("a", "pk")]), "design:nameTaken · pk>");
}

#[test]
fn index_names_of_the_key_and_of_disabled_indexes_are_taken() {
    let mut pk = ix("t_pkey", &["n"], "USING btree (n)");
    (pk.primary, pk.unique, pk.constraint) = (true, true, true);
    let mut n = fixed("n", "integer");
    n.nullable = false;
    let t = fixture(vec![n], vec![pk, ix("ia", &["n"], "USING btree (n)")]);
    let run = |e, d: &Details, name: &str, primary: Value| {
        let w = json!({"name": "t", "columns": [{"orig": "n", "name": "n", "type": "integer", "nullable": false}], "primary": primary,
            "indexes": [{"orig": "ia", "name": name, "unique": false, "parts": [{"name": "n"}]}]});
        plan(e, "16.0", &t, d, &wanted(w)).map(|p| p.statements)
    };
    let d = Details::default();
    let e = run(Engine::Postgres, &d, "t_pkey", json!(["n"])).unwrap_err();
    assert!(e.to_string().contains("design:duplicateIndex"), "{e}");
    // The name is free once the key goes.
    assert_eq!(
        run(Engine::Postgres, &d, "t_pkey", json!([])).unwrap(),
        vec![r#"ALTER TABLE "s"."t" DROP CONSTRAINT "t_pkey""#, r#"ALTER INDEX "s"."ia" RENAME TO "t_pkey""#]
    );
    let mut d = Details::default();
    d.disabled.insert("IX_Off".into());
    assert!(run(Engine::Sqlserver, &d, "ix_off", json!(["n"])).unwrap_err().to_string().contains("design:duplicateIndex"));
}

#[test]
fn orphans_are_compared_row_by_row() {
    let s = |rows: &[(&str, &str)]| vec![Some(rows.iter().map(|(a, b)| (a.to_string(), "p".to_owned(), b.to_string())).collect::<Vec<_>>())];
    let ok = no_new_orphans;
    assert!(ok(&s(&[("2", "a"), ("3", "b")]), &s(&[("2", "a")])));
    assert!(!ok(&s(&[("2", "a")]), &s(&[("1", "a")])), "as many, but another row");
    assert!(!ok(&s(&[("1", "a")]), &s(&[("1", "b")])), "the same row by another key");
    assert!(!ok(&s(&[("1", "a")]), &s(&[("1", "a"), ("1", "a")])));
    assert!(!ok(&s(&[]), &vec![None]) && ok(&vec![None], &vec![None]));
}

#[test]
fn mysql_stamp_ignores_only_the_counter() {
    let sql = |n: u32, engine: &str| format!("CREATE TABLE `t` (\n  `id` int NOT NULL,\n  CHECK (`id` > 0)\n) ENGINE={engine} AUTO_INCREMENT={n} DEFAULT CHARSET=utf8mb4");
    let s = |n, engine: &str| stable(Engine::Mysql, &sql(n, engine)).unwrap();
    assert_eq!(s(1, "InnoDB"), s(99, "InnoDB"));
    assert_ne!(s(1, "InnoDB"), s(1, "MyISAM"));
    assert!(s(1, "InnoDB").contains("CHECK (`id` > 0)"));
}

#[test]
fn shows_defaults_without_the_servers_wrapping() {
    assert_eq!(strip_parens(Engine::Sqlserver, "((0))"), "0");
    assert_eq!(strip_parens(Engine::Sqlserver, "((1)+(2))"), "(1)+(2)");
    assert_eq!(strip_parens(Engine::Sqlserver, "(N'a)(')"), "N'a)('");
    assert_eq!(strip_cast("'a::b'::character varying", "character varying(20)"), "'a::b'");
    assert_eq!(strip_cast("'x'::text", "integer"), "'x'::text");
    assert_eq!(strip_cast("nextval('a'::regclass)", "integer"), "nextval('a'::regclass)");
    assert_eq!(strip_cast("('a'::text || 'b'::text)", "text"), "('a'::text || 'b'::text)");
}

fn fixed(name: &str, ty: &str) -> Column {
    Column {
        name: name.into(),
        ty: ty.into(),
        nullable: true,
        default: None,
        identity: String::new(),
        generated: String::new(),
        comment: String::new(),
        definition: None,
    }
}

fn ix(name: &str, cols: &[&str], suffix: &str) -> Index {
    Index {
        name: name.into(),
        columns: cols.iter().map(|c| c.to_string()).collect(),
        unique: false,
        primary: false,
        constraint: false,
        partial: false,
        suffix: suffix.into(),
    }
}

fn fixture(columns: Vec<Column>, indexes: Vec<Index>) -> Table {
    Table {
        at: TableRef { database: "d".into(), schema: "s".into(), name: "t".into(), kind: "table".into() },
        comment: String::new(),
        columns,
        indexes,
        foreign_keys: vec![],
        checks: BTreeMap::new(),
        native: None,
        storage: "InnoDB".into(),
    }
}

fn wanted(v: Value) -> Wanted {
    serde_json::from_value(v).unwrap()
}

fn mysql_col(name: &str, def: &str) -> Column {
    Column { nullable: !def.contains("NOT NULL"), definition: Some(def.into()), ..fixed(name, "") }
}

#[test]
fn mysql_is_one_statement_that_keeps_hidden_options() {
    let e = Engine::Mysql;
    let mut pk = ix("PRIMARY", &["id"], "(`id`)");
    (pk.primary, pk.unique) = (true, true);
    let mut name = mysql_col("name", "varchar(50) COLLATE utf8mb4_bin NOT NULL /*!80023 INVISIBLE */ DEFAULT 'a' COMMENT 'n'");
    name.comment = "n".into();
    let mut id = mysql_col("id", "int unsigned NOT NULL AUTO_INCREMENT");
    id.identity = "auto".into();
    let t = fixture(
        vec![id, name, mysql_col("at", "datetime DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP"), mysql_col("old", "text")],
        vec![pk, ix("ix_name", &["name"], "(`name`(10))"), ix("ft", &["old"], "FULLTEXT (`old`)")],
    );
    let base = json!({"name": "t", "primary": ["id"], "columns": [
        {"orig": "id", "name": "id", "type": "int unsigned", "nullable": false, "auto": true},
        {"orig": "name", "name": "name", "type": "varchar(50)", "nullable": false, "default": "'a'", "comment": "n"},
        {"orig": "at", "name": "at", "type": "datetime", "nullable": true, "default": "CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP"},
        {"orig": "old", "name": "old", "type": "text", "nullable": true},
    ], "indexes": [
        {"orig": "ix_name", "name": "ix_name", "unique": false, "parts": [{"name": "name", "length": 10}]},
        {"orig": "ft", "name": "ft", "unique": false},
    ]});
    let run = |v: &Value, version: &str| plan(e, version, &t, &Details::default(), &wanted(v.clone())).map(|p| p.statements);
    assert_eq!(run(&base, "8.0.36").unwrap(), Vec::<String>::new());

    let mut v = base.clone();
    v["name"] = json!("t2");
    v["comment"] = json!("it's");
    v["columns"][1] = json!({"orig": "name", "name": "title", "type": "varchar(80)", "nullable": true, "comment": "new"});
    v["columns"].as_array_mut().unwrap().insert(1, json!({"name": "code", "type": "char(4)", "nullable": false, "default": "'x'", "comment": "c"}));
    v["indexes"] = json!([
        {"orig": "ix_name", "name": "ix_title", "unique": false, "parts": [{"name": "title", "length": 10}]},
        {"orig": "ft", "name": "ft", "unique": false},
        {"name": "uq", "unique": true, "parts": [{"name": "code"}, {"name": "title", "desc": true}]},
    ]);
    assert_eq!(
        run(&v, "8.0.36").unwrap(),
        vec![
            "ALTER TABLE `d`.`t`\n  \
             ADD COLUMN `code` char(4) NOT NULL DEFAULT 'x' COMMENT 'c' AFTER `id`,\n  \
             CHANGE COLUMN `name` `title` varchar(80) COLLATE utf8mb4_bin NULL /*!80023 INVISIBLE */ COMMENT 'new',\n  \
             ADD UNIQUE INDEX `uq` (`code`, `title` DESC),\n  \
             RENAME INDEX `ix_name` TO `ix_title`,\n  \
             COMMENT = 'it''s',\n  \
             RENAME TO `d`.`t2`"
        ]
    );
    // Servers without RENAME INDEX build the index again, over the new column name.
    let old = run(&v, "10.4.12-MariaDB").unwrap().remove(0);
    assert!(old.contains("DROP INDEX `ix_name`") && old.contains("ADD INDEX `ix_title` (`title`(10))"), "{old}");

    // Moving one column mentions only that one; a non-text type loses the collation.
    let mut v = base.clone();
    let cols = v["columns"].as_array_mut().unwrap();
    let mut moved = cols.remove(1);
    moved["type"] = json!("int");
    moved["default"] = json!(null);
    cols.push(moved);
    assert_eq!(
        run(&v, "8.0.36").unwrap(),
        vec!["ALTER TABLE `d`.`t` MODIFY COLUMN `name` int NOT NULL /*!80023 INVISIBLE */ COMMENT 'n' AFTER `old`"]
    );

    let mut v = base.clone();
    v["columns"][0]["auto"] = json!(false);
    v["primary"] = json!(["id", "name"]);
    v["columns"].as_array_mut().unwrap().truncate(3);
    v["indexes"].as_array_mut().unwrap().truncate(1);
    assert_eq!(
        run(&v, "8.0.36").unwrap(),
        vec![
            "ALTER TABLE `d`.`t`\n  DROP INDEX `ft`,\n  DROP PRIMARY KEY,\n  DROP COLUMN `old`,\n  \
             MODIFY COLUMN `id` int unsigned NOT NULL,\n  ADD PRIMARY KEY (`id`, `name`)"
        ]
    );

    let bad = |f: &dyn Fn(&mut Value), code: &str| {
        let mut v = base.clone();
        f(&mut v);
        let e = run(&v, "8.0.36").unwrap_err().to_string();
        assert!(e.contains(code), "{e}");
    };
    bad(&|v| v["columns"][1]["name"] = json!("ID"), "design:duplicateColumn");
    bad(&|v| v["columns"][1]["type"] = json!("int; DROP TABLE x"), "design:type");
    bad(&|v| v["columns"][1]["type"] = json!("int NOT NULL"), "design:type");
    bad(&|v| v["columns"][1]["default"] = json!("'a', ADD x int"), "design:default");
    bad(&|v| v["columns"][1]["name"] = json!(" "), "design:name");
    bad(&|v| v["indexes"][0]["parts"] = json!([]), "design:indexColumns");
    bad(&|v| v["indexes"][1]["unique"] = json!(true), "design:index");
    bad(&|v| v["columns"] = json!([]), "design:noColumns");
}

#[test]
fn postgres_steps() {
    let e = Engine::Postgres;
    let mut s = fixed("s", "character varying(20)");
    s.default = Some("'1'::character varying".into());
    let mut n = fixed("n", "integer");
    n.nullable = false;
    let mut uq = ix("uq", &["n"], "USING btree (n)");
    (uq.unique, uq.constraint) = (true, true);
    let t = fixture(vec![s, n, fixed("a", "text"), fixed("b", "text")], vec![uq, ix("lower", &[""], "USING btree (lower(a))")]);
    let w = json!({"name": "t", "comment": "c", "columns": [
        {"orig": "s", "name": "s", "type": "integer", "nullable": true, "default": "'1'"},
        {"orig": "n", "name": "n", "type": "bigint", "nullable": true, "comment": "num"},
        {"orig": "a", "name": "b", "type": "text", "nullable": true},
        {"orig": "b", "name": "a", "type": "varchar(3)", "nullable": true},
        {"name": "id", "type": "bigint", "nullable": false, "auto": true},
    ], "primary": ["id"], "indexes": [
        {"orig": "uq", "name": "uq", "unique": true, "parts": [{"name": "n"}, {"name": "s"}]},
        {"orig": "lower", "name": "ix_lower", "unique": false},
    ]});
    let run = |version: &str| plan(e, version, &t, &Details::default(), &wanted(w.clone())).unwrap().statements;
    assert_eq!(
        run("16.2"),
        vec![
            r#"ALTER TABLE "s"."t" DROP CONSTRAINT "uq""#,
            r#"ALTER INDEX "s"."lower" RENAME TO "ix_lower""#,
            r#"ALTER TABLE "s"."t" RENAME COLUMN "a" TO "__nexterm_tmp_1""#,
            r#"ALTER TABLE "s"."t" RENAME COLUMN "b" TO "a""#,
            r#"ALTER TABLE "s"."t" RENAME COLUMN "__nexterm_tmp_1" TO "b""#,
            r#"ALTER TABLE "s"."t" ALTER COLUMN "s" DROP DEFAULT"#,
            r#"ALTER TABLE "s"."t" ALTER COLUMN "s" TYPE integer USING "s"::integer"#,
            r#"ALTER TABLE "s"."t" ALTER COLUMN "s" SET DEFAULT '1'"#,
            r#"ALTER TABLE "s"."t" ALTER COLUMN "n" TYPE bigint"#,
            r#"ALTER TABLE "s"."t" ALTER COLUMN "n" DROP NOT NULL"#,
            // No cast to varchar(n): too long values have to fail, not be cut.
            r#"ALTER TABLE "s"."t" ALTER COLUMN "a" TYPE varchar(3)"#,
            r#"ALTER TABLE "s"."t" ADD "id" bigint GENERATED BY DEFAULT AS IDENTITY NOT NULL"#,
            r#"ALTER TABLE "s"."t" ADD PRIMARY KEY ("id")"#,
            r#"ALTER TABLE "s"."t" ADD CONSTRAINT "uq" UNIQUE ("n", "s")"#,
            r#"COMMENT ON COLUMN "s"."t"."n" IS 'num'"#,
            r#"COMMENT ON TABLE "s"."t" IS 'c'"#,
        ]
    );
    let refuse = |f: &dyn Fn(&mut Value)| {
        let mut v = w.clone();
        f(&mut v);
        plan(e, "16.2", &t, &Details::default(), &wanted(v)).unwrap_err().to_string()
    };
    assert!(refuse(&|v| v["indexes"][0]["parts"][0]["desc"] = json!(true)).contains("design:constraintOrder · uq"));
    let long = "汉".repeat(22);
    assert!(refuse(&|v| v["name"] = json!(long)).contains("design:tooLong"));
    assert!(refuse(&|v| v["columns"][4]["name"] = json!(long)).contains("design:tooLong"));
    assert!(run("9.2.4").iter().any(|s| s.ends_with(r#"ADD "id" bigserial NOT NULL"#)));
}

#[test]
fn sqlserver_steps() {
    let e = Engine::Sqlserver;
    let mut a = fixed("a", "varchar(10)");
    a.default = Some("('x')".into());
    a.comment = "old".into();
    let mut b = fixed("b", "int");
    b.default = Some("((0))".into());
    let mut pk = ix("PK_t", &["b"], "([b])");
    (pk.primary, pk.unique, pk.constraint) = (true, true, true);
    b.nullable = false;
    let mut t = fixture(vec![a, b, fixed("c", "int")], vec![pk, ix("inc", &["a"], "([a])")]);
    t.at.schema = "dbo".into();
    let mut d = Details::default();
    d.special.insert("inc".into());
    d.commented.insert("a".into());
    // An empty comment is there as well: it is updated, not added.
    d.commented.insert(String::new());
    d.columns.insert("a".into(), MsColumn { collation: "Latin1_General_BIN".into(), default_name: "DF_a".into(), system_named: false });
    d.columns.insert("c".into(), MsColumn { default_name: "DF_c".into(), system_named: true, ..Default::default() });
    let w = json!({"name": "t'2", "comment": "T", "columns": [
        {"orig": "a", "name": "a]", "type": "nvarchar(20)", "nullable": false, "default": "'x'", "comment": "new"},
        {"orig": "b", "name": "b", "type": "int", "nullable": false, "default": "0"},
        {"name": "id", "type": "int", "nullable": false, "auto": true, "comment": "key"},
    ], "primary": ["id"], "indexes": [{"orig": "inc", "name": "inc2", "unique": false}]});
    assert_eq!(
        plan(e, "16.0", &t, &d, &wanted(w.clone())).unwrap().statements,
        vec![
            "ALTER TABLE [d].[dbo].[t] DROP CONSTRAINT [PK_t]",
            "EXEC sp_rename N'[dbo].[t].[inc]', N'inc2', N'INDEX'",
            "ALTER TABLE [d].[dbo].[t] DROP CONSTRAINT [DF_c]",
            "ALTER TABLE [d].[dbo].[t] DROP COLUMN [c]",
            "EXEC sp_rename N'[dbo].[t].[a]', N'a]', N'COLUMN'",
            "ALTER TABLE [d].[dbo].[t] DROP CONSTRAINT [DF_a]",
            "ALTER TABLE [d].[dbo].[t] ALTER COLUMN [a]]] nvarchar(20) COLLATE Latin1_General_BIN NOT NULL",
            "ALTER TABLE [d].[dbo].[t] ADD CONSTRAINT [DF_a] DEFAULT 'x' FOR [a]]]",
            "ALTER TABLE [d].[dbo].[t] ADD [id] int IDENTITY(1,1) NOT NULL",
            "ALTER TABLE [d].[dbo].[t] ADD CONSTRAINT [PK_t] PRIMARY KEY ([id])",
            "EXEC sys.sp_updateextendedproperty @name = N'MS_Description', @value = N'new', @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N't', @level2type = N'COLUMN', @level2name = N'a]'",
            "EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'key', @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N't', @level2type = N'COLUMN', @level2name = N'id'",
            "EXEC sys.sp_updateextendedproperty @name = N'MS_Description', @value = N'T', @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N't'",
            "EXEC sp_rename N'[dbo].[t]', N't''2'",
        ]
    );
    // `DEFAULT NULL` is a constraint too, and names are swapped through a third one.
    let mut n = fixed("n", "int");
    n.default = Some("(NULL)".into());
    let t2 = fixture(vec![n], vec![ix("ia", &["n"], "([n])"), ix("ib", &["n"], "([n] DESC)")]);
    let mut d2 = Details::default();
    d2.columns.insert("n".into(), MsColumn { default_name: "DF_n".into(), system_named: false, ..Default::default() });
    let w2 = json!({"name": "t", "columns": [{"orig": "n", "name": "n", "type": "int", "nullable": true, "default": "5"}], "indexes": [
        {"orig": "ia", "name": "ib", "unique": false, "parts": [{"name": "n"}]},
        {"orig": "ib", "name": "ia", "unique": false, "parts": [{"name": "n", "desc": true}]},
    ]});
    assert_eq!(
        plan(e, "16.0", &t2, &d2, &wanted(w2)).unwrap().statements,
        vec![
            "EXEC sp_rename N'[s].[t].[ia]', N'__nexterm_tmp_1', N'INDEX'",
            "EXEC sp_rename N'[s].[t].[ib]', N'ia', N'INDEX'",
            "EXEC sp_rename N'[s].[t].[__nexterm_tmp_1]', N'ib', N'INDEX'",
            "ALTER TABLE [d].[s].[t] DROP CONSTRAINT [DF_n]",
            "ALTER TABLE [d].[s].[t] ADD CONSTRAINT [DF_n] DEFAULT 5 FOR [n]",
        ]
    );
    let mut bad = w;
    bad["columns"][1]["auto"] = json!(true);
    assert!(plan(e, "16.0", &t, &d, &wanted(bad)).unwrap_err().to_string().contains("design:auto"));
}

#[tokio::test]
async fn sqlite_simple_changes_do_not_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let p = sqlite(dir.path(), false).await;
    sql(&p, "CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT, b TEXT, c TEXT)").await;
    sql(&p, "CREATE INDEX ix_a ON t(a)").await;
    sql(&p, "CREATE INDEX ix_low ON t(lower(b)) WHERE b IS NOT NULL").await;
    sql(&p, "INSERT INTO t VALUES (1,'a1','b1','c1')").await;
    let d = load(&p, &table(&p, "t")).await.unwrap();
    assert!(d.indexes.iter().any(|i| i.name == "ix_low" && i.fixed && !i.locked));
    let mut probe = unchanged(&d);
    col(&mut probe, "a")["name"] = json!("x");
    let plan = preview(&p, "t", &d.stamp, &probe).await;
    // The index parts still say `a`: the frontend sends new names.
    assert!(plan.is_err());
    let got = edit(&p, "t", |v| {
        v["name"] = json!("t2");
        // Swapped names.
        col(v, "a")["name"] = json!("b");
        col(v, "b")["name"] = json!("a");
        drop_col(v, "c");
        v["columns"].as_array_mut().unwrap().push(json!({"name": "c", "type": "INT", "nullable": false, "default": "7"}));
        index(v, "ix_a")["parts"] = json!([{"name": "b"}]);
        index(v, "ix_low")["name"] = json!("ix_lower");
        v["indexes"].as_array_mut().unwrap().push(json!({"name": "ix_new", "unique": true, "parts": [{"name": "c", "desc": true}, {"name": "id"}]}));
    })
    .await;
    assert_eq!(got["indexes"].as_array().unwrap().len(), 3);
    assert_eq!(sql(&p, "SELECT id, a, b, c FROM t2").await, vec![vec![json!(1), json!("b1"), json!("a1"), json!(7)]]);
}

#[tokio::test]
async fn sqlite_rebuild_keeps_everything_around_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let p = sqlite(dir.path(), false).await;
    sql(
        &p,
        "CREATE TABLE t (\n  id INTEGER PRIMARY KEY AUTOINCREMENT, -- the key\n  name varchar(10) COLLATE NOCASE DEFAULT 'x', qty INT NOT NULL CHECK (qty > 0),\n  up TEXT GENERATED ALWAYS AS (upper(name)) STORED,\n  gone TEXT UNIQUE,\n  UNIQUE (name, qty) -- last\n)",
    )
    .await;
    sql(&p, "CREATE TABLE child (tid INTEGER REFERENCES t(id) ON DELETE CASCADE)").await;
    sql(&p, "CREATE TABLE log (n INT)").await;
    sql(&p, "CREATE VIEW v AS SELECT id, name FROM t").await;
    sql(&p, "CREATE INDEX ix ON t(name DESC)").await;
    sql(&p, "CREATE TRIGGER tr AFTER INSERT ON t BEGIN INSERT INTO log VALUES (new.qty); END").await;
    sql(&p, "INSERT INTO t (name, qty) VALUES ('a', 1), ('b', 2), ('c', 3)").await;
    sql(&p, "DELETE FROM t WHERE id = 3").await;
    sql(&p, "INSERT INTO child VALUES (1), (2)").await;
    sql(&p, "DELETE FROM log").await;
    let got = edit(&p, "t", |v| {
        let c = col(v, "name");
        c["name"] = json!("title");
        c["type"] = json!("TEXT");
        c["nullable"] = json!(false);
        c["default"] = json!("'it''s'");
        drop_col(v, "gone");
        v["indexes"].as_array_mut().unwrap().retain(|i| i["parts"][0]["name"] != "gone" && i["definition"] != "(\"gone\")");
        index(v, "ix")["parts"] = json!([{"name": "title", "desc": true}]);
        v["columns"].as_array_mut().unwrap().push(json!({"name": "at", "type": "TEXT", "nullable": true, "default": "CURRENT_TIMESTAMP"}));
    })
    .await;
    assert_eq!(got["columns"].as_array().unwrap().len(), 5, "{got:#}");
    let ddl = sql(&p, "SELECT sql FROM sqlite_master WHERE name = 't'").await[0][0].as_str().unwrap().to_owned();
    for part in ["COLLATE NOCASE", "AUTOINCREMENT", "CHECK (qty > 0)", "UNIQUE (\"title\", qty)", "'it''s'", "-- last"] {
        assert!(ddl.contains(part), "{part} in {ddl}");
    }
    assert!(!ddl.contains("gone"));
    // Rows referring to the table, the view, the trigger and the sequence are all still there.
    assert_eq!(sql(&p, "SELECT count(*) FROM child").await[0][0], 2);
    assert_eq!(sql(&p, "SELECT title FROM v ORDER BY id").await.len(), 2);
    sql(&p, "INSERT INTO t (qty) VALUES (9)").await;
    assert_eq!(sql(&p, "SELECT id, title, up FROM t WHERE qty = 9").await[0], vec![json!(4), json!("it's"), json!("IT'S")]);
    assert_eq!(sql(&p, "SELECT n FROM log").await, vec![vec![json!(9)]]);
    let fk = sql(&p, "SELECT sql FROM sqlite_master WHERE name = 'child'").await;
    assert!(fk[0][0].as_str().unwrap().contains("REFERENCES t(id)"), "{fk:?}");
    assert!(sql(&p, "PRAGMA foreign_key_check").await.is_empty());
    assert!(sql(&p, "SELECT name FROM sqlite_master WHERE name LIKE '\\_\\_nexterm%' ESCAPE '\\'").await.is_empty());

    // The other table refers to the key, so it only changes once nothing does.
    let d = load(&p, &table(&p, "t")).await.unwrap();
    let mut v = unchanged(&d);
    v["primary"] = json!(["qty", "id"]);
    assert!(save(&p, "t", &d.stamp, &v).await.unwrap_err().to_string().contains("design:foreignKeys"));
    sql(&p, "DROP TABLE child").await;

    // A new key; the old one was part of the column.
    let got = edit(&p, "t", |v| v["primary"] = json!(["qty", "id"])).await;
    assert_eq!(got["primary"], json!(["qty", "id"]));
}

#[tokio::test]
async fn sqlite_failures_leave_the_table_alone() {
    let dir = tempfile::tempdir().unwrap();
    let p = sqlite(dir.path(), false).await;
    sql(&p, "CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT, u TEXT UNIQUE)").await;
    sql(&p, "INSERT INTO t VALUES (1, NULL, 'x'), (2, 'y', 'y')").await;
    let schema = "SELECT group_concat(sql, ';') FROM sqlite_master";
    let before = sql(&p, schema).await;
    let d = load(&p, &table(&p, "t")).await.unwrap();
    let base = unchanged(&d);
    let mut v = base.clone();
    col(&mut v, "a")["nullable"] = json!(false);
    let e = format!("{:#}", save(&p, "t", &d.stamp, &v).await.unwrap_err());
    assert!(e.contains("design:rolledBack") && e.contains("NOT NULL"), "{e}");
    assert_eq!(sql(&p, schema).await, before);
    assert_eq!(sql(&p, "SELECT count(*) FROM t").await[0][0], 2);

    let mut v = base.clone();
    v["indexes"] = json!([]);
    assert!(save(&p, "t", &d.stamp, &v).await.unwrap_err().to_string().contains("design:index"));

    // Someone else changed the table after it was loaded.
    sql(&p, "ALTER TABLE t ADD COLUMN later TEXT").await;
    let e = save(&p, "t", &d.stamp, &base).await.unwrap_err();
    assert!(e.to_string().contains("design:changed"), "{e:#}");
    assert_eq!(sql(&p, "SELECT count(*) FROM pragma_table_info('t')").await[0][0], 4);

    let ro = sqlite(dir.path(), true).await;
    assert!(load(&ro, &table(&ro, "t")).await.unwrap_err().to_string().contains("tools:readOnly"));
}

#[tokio::test]
async fn sqlite_rebuild_loses_no_row() {
    let dir = tempfile::tempdir().unwrap();
    let p = sqlite(dir.path(), false).await;
    // Both values become 1: the column's own IGNORE must not swallow a row.
    sql(&p, "CREATE TABLE a (id INTEGER PRIMARY KEY, v TEXT UNIQUE ON CONFLICT IGNORE)").await;
    sql(&p, "INSERT INTO a VALUES (1, '01'), (2, '1')").await;
    let d = load(&p, &table(&p, "a")).await.unwrap();
    let mut v = unchanged(&d);
    col(&mut v, "v")["type"] = json!("INTEGER");
    let e = format!("{:#}", save(&p, "a", &d.stamp, &v).await.unwrap_err());
    assert!(e.contains("design:rolledBack") && e.contains("UNIQUE"), "{e}");
    assert_eq!(sql(&p, "SELECT v FROM a ORDER BY id").await, vec![vec![json!("01")], vec![json!("1")]]);

    // Row numbers stay, also with a column called rowid.
    for name in ["v", "rowid"] {
        sql(&p, &format!("CREATE TABLE r_{name} ({name} TEXT)")).await;
        sql(&p, &format!("INSERT INTO r_{name} (_rowid_, {name}) VALUES (7, 'a'), (42, 'b')")).await;
        edit(&p, &format!("r_{name}"), |v| col(v, name)["default"] = json!("'x'")).await;
        assert_eq!(sql(&p, &format!("SELECT _rowid_ FROM r_{name} ORDER BY 1")).await, vec![vec![json!(7)], vec![json!(42)]]);
    }
    // `INTEGER PRIMARY KEY DESC` in the column is not the row number, the same key of the table is.
    sql(&p, "CREATE TABLE dsc (id INTEGER PRIMARY KEY DESC, v TEXT)").await;
    sql(&p, "INSERT INTO dsc (rowid, id, v) VALUES (7, 1, 'a'), (42, 2, 'b')").await;
    edit(&p, "dsc", |v| col(v, "v")["default"] = json!("'x'")).await;
    assert_eq!(sql(&p, "SELECT rowid, id FROM dsc ORDER BY id").await, vec![vec![json!(7), json!(1)], vec![json!(42), json!(2)]]);
    sql(&p, "CREATE TABLE w (k TEXT PRIMARY KEY, v TEXT) WITHOUT ROWID").await;
    sql(&p, "INSERT INTO w VALUES ('a', 'b')").await;
    edit(&p, "w", |v| col(v, "v")["default"] = json!("'x'")).await;

    // An ordinary table: renaming it is one statement, and its key stays as it was declared.
    let d = load(&p, &table(&p, "a")).await.unwrap();
    let mut v = unchanged(&d);
    assert_eq!(col(&mut v, "id")["nullable"], true);
    v["name"] = json!("a2");
    assert_eq!(preview(&p, "a", &d.stamp, &v).await.unwrap().statements, vec![r#"ALTER TABLE "main"."a" RENAME TO "a2""#]);
}

#[tokio::test]
async fn sqlite_rebuild_checks_constraints() {
    let dir = tempfile::tempdir().unwrap();
    let p = sqlite(dir.path(), false).await;
    sql(&p, "CREATE TABLE p (id INTEGER PRIMARY KEY, code TEXT NOT NULL UNIQUE, a TEXT, b TEXT, c TEXT, UNIQUE (a, b))").await;
    sql(&p, "CREATE TABLE c (pid REFERENCES p(id))").await;
    sql(&p, "INSERT INTO p VALUES (1, 'x', 'a', 'b', 'c')").await;
    sql(&p, "INSERT INTO c VALUES (1)").await;
    let d = load(&p, &table(&p, "p")).await.unwrap();
    // Children refer to the old key: it cannot go.
    let mut v = unchanged(&d);
    v["primary"] = json!(["code"]);
    v["name"] = json!("p2");
    let e = save(&p, "p", &d.stamp, &v).await.unwrap_err();
    assert!(e.to_string().contains("design:foreignKeys"), "{e:#}");
    assert_eq!(load(&p, &table(&p, "p")).await.unwrap().stamp, d.stamp);

    // A UNIQUE constraint goes with all of its columns, not with one.
    let without = |v: &mut Value, names: &[&str]| {
        names.iter().for_each(|n| drop_col(v, n));
        v["indexes"].as_array_mut().unwrap().retain(|i| !i["definition"].as_str().unwrap().contains("\"a\""));
    };
    let mut v = unchanged(&d);
    without(&mut v, &["a"]);
    let e = save(&p, "p", &d.stamp, &v).await.unwrap_err();
    assert!(e.to_string().contains("design:uniqueColumn · a, b"), "{e:#}");
    let got = edit(&p, "p", |v| {
        without(v, &["a", "b"]);
        v["name"] = json!("p2");
    })
    .await;
    assert_eq!(got["columns"].as_array().unwrap().len(), 3);
    assert_eq!(sql(&p, "PRAGMA foreign_key_check").await.len(), 0);

    // Violations that were there before are nobody's reason to refuse a change.
    sql(&p, "PRAGMA foreign_keys = OFF").await;
    sql(&p, "INSERT INTO c VALUES (99)").await;
    edit(&p, "p2", |v| col(v, "c")["default"] = json!("'z'")).await;
    let d = load(&p, &table(&p, "p2")).await.unwrap();
    let mut v = unchanged(&d);
    col(&mut v, "c")["default"] = json!("0 CHECK (c > 0)");
    assert!(save(&p, "p2", &d.stamp, &v).await.unwrap_err().to_string().contains("design:default"));
}

#[tokio::test]
async fn sqlite_rebuild_breaks_no_view_or_trigger() {
    let dir = tempfile::tempdir().unwrap();
    let p = sqlite(dir.path(), false).await;
    let columns = "(id INTEGER PRIMARY KEY, keep TEXT, gone TEXT UNIQUE)";
    let without = |v: &mut Value| {
        drop_col(v, "gone");
        v["indexes"].as_array_mut().unwrap().clear();
    };
    // By a view, by the table's own trigger, by another table's trigger.
    sql(&p, "CREATE TABLE log (x)").await;
    for (name, user) in [
        ("a", "CREATE VIEW va AS SELECT gone FROM a"),
        ("b", "CREATE TRIGGER tb AFTER INSERT ON b BEGIN INSERT INTO log VALUES (new.gone); END"),
        ("c", "CREATE TRIGGER tc AFTER INSERT ON log BEGIN DELETE FROM c WHERE c.gone = new.x; END"),
    ] {
        sql(&p, &format!("CREATE TABLE {name} {columns}")).await;
        sql(&p, user).await;
        let d = load(&p, &table(&p, name)).await.unwrap();
        let mut v = unchanged(&d);
        without(&mut v);
        let e = save(&p, name, &d.stamp, &v).await.unwrap_err().to_string();
        assert!(e.contains("design:brokenObject"), "{name}: {e}");
        assert_eq!(load(&p, &table(&p, name)).await.unwrap().stamp, d.stamp);
        // Changing something else, with the column still there, is fine.
        edit(&p, name, |v| col(v, "keep")["default"] = json!("'k'")).await;
    }
    assert!(sql(&p, "SELECT name FROM sqlite_master WHERE name LIKE '%probe%'").await.is_empty());

    // A view that never worked does not stop anything, and does not hide the others either.
    sql(&p, "CREATE VIEW dead AS SELECT absent FROM log").await;
    let d = load(&p, &table(&p, "a")).await.unwrap();
    let mut v = unchanged(&d);
    without(&mut v);
    let e = save(&p, "a", &d.stamp, &v).await.unwrap_err().to_string();
    assert!(e.contains("design:brokenObject · va"), "{e}");
    edit(&p, "a", |v| col(v, "keep")["default"] = json!("'z'")).await;

    // The preview is a whole script: it can be copied without leaving foreign keys off.
    let d = load(&p, &table(&p, "a")).await.unwrap();
    let mut v = unchanged(&d);
    col(&mut v, "keep")["type"] = json!("VARCHAR(9)");
    let script = preview(&p, "a", &d.stamp, &v).await.unwrap().script();
    assert_eq!((script[0].as_str(), script[1].as_str()), ("PRAGMA foreign_keys = OFF", "BEGIN IMMEDIATE"));
    assert_eq!(&script[script.len() - 2..], ["COMMIT", "PRAGMA foreign_keys = ON"]);
    for s in &script {
        sql(&p, s).await;
    }
    assert_eq!(sql(&p, "PRAGMA foreign_keys").await[0][0], 1);
    assert!(load(&p, &table(&p, "a")).await.unwrap().columns.iter().any(|c| c.ty == "VARCHAR(9)"));
}

#[tokio::test]
async fn sqlite_finds_every_broken_foreign_key() {
    let dir = tempfile::tempdir().unwrap();
    let p = sqlite(dir.path(), false).await;
    // An index is all that makes `code` a parent key: dropping it needs no rebuild.
    sql(&p, "CREATE TABLE p (id INTEGER PRIMARY KEY, code TEXT)").await;
    sql(&p, "CREATE UNIQUE INDEX u ON p (code)").await;
    sql(&p, "CREATE TABLE c (pc REFERENCES p(code))").await;
    let d = load(&p, &table(&p, "p")).await.unwrap();
    let mut v = unchanged(&d);
    v["indexes"] = json!([]);
    assert!(save(&p, "p", &d.stamp, &v).await.unwrap_err().to_string().contains("design:foreignKeys"));
    assert_eq!(load(&p, &table(&p, "p")).await.unwrap().stamp, d.stamp);
    edit(&p, "p", |v| index(v, "u")["name"] = json!("u2")).await;

    // One reference heals and another breaks: as many as before, but not the same.
    sql(&p, "CREATE TABLE k (k TEXT PRIMARY KEY)").await;
    sql(&p, "INSERT INTO k VALUES ('001'), ('2')").await;
    sql(&p, "CREATE TABLE r (k TEXT REFERENCES k(k))").await;
    sql(&p, "PRAGMA foreign_keys = OFF").await;
    sql(&p, "INSERT INTO r VALUES ('001'), ('02')").await;
    let d = load(&p, &table(&p, "r")).await.unwrap();
    let mut v = unchanged(&d);
    col(&mut v, "k")["type"] = json!("INTEGER");
    assert!(save(&p, "r", &d.stamp, &v).await.unwrap_err().to_string().contains("design:foreignKeys"));
    // The same row, but another of its keys to the same table.
    sql(&p, "CREATE TABLE two (a TEXT REFERENCES k(k), b TEXT REFERENCES k(k))").await;
    sql(&p, "INSERT INTO two VALUES ('02', '001')").await;
    let d2 = load(&p, &table(&p, "two")).await.unwrap();
    let mut v2 = unchanged(&d2);
    col(&mut v2, "a")["type"] = json!("INTEGER");
    col(&mut v2, "b")["type"] = json!("INTEGER");
    assert!(save(&p, "two", &d2.stamp, &v2).await.unwrap_err().to_string().contains("design:foreignKeys"));
    edit(&p, "two", |v| {
        col(v, "a")["name"] = json!("aa");
        col(v, "b")["default"] = json!("'2'");
    })
    .await;
    // The old violation alone stops nothing, also under a new name.
    edit(&p, "r", |v| {
        v["name"] = json!("r2");
        col(v, "k")["default"] = json!("'2'");
    })
    .await;
    assert_eq!(sql(&p, "SELECT k FROM r2 ORDER BY rowid").await, vec![vec![json!("001")], vec![json!("02")]]);
}

#[tokio::test]
async fn sqlite_reads_the_table_under_its_lock() {
    let dir = tempfile::tempdir().unwrap();
    let p = sqlite(dir.path(), false).await;
    sql(&p, "CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT)").await;
    sql(&p, "INSERT INTO t VALUES (1, 'x')").await;
    let d = load(&p, &table(&p, "t")).await.unwrap();
    let mut v = unchanged(&d);
    col(&mut v, "a")["default"] = json!("'q'");
    // Another program is adding a column while the user saves.
    let mut other = p.conn("other", "").await.unwrap();
    for s in ["BEGIN IMMEDIATE", "ALTER TABLE t ADD COLUMN audit TEXT", "UPDATE t SET audit = 'kept'"] {
        other.conn().run(s, 0).await.unwrap();
    }
    let (saved, _) = tokio::join!(save(&p, "t", &d.stamp, &v), async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        other.conn().run("COMMIT", 0).await.unwrap();
    });
    let e = saved.unwrap_err();
    assert!(e.to_string().contains("design:changed"), "{e:#}");
    assert_eq!(sql(&p, "SELECT audit FROM t").await, vec![vec![json!("kept")]]);

    // Stopped before it began: nothing runs.
    let d = load(&p, &table(&p, "t")).await.unwrap();
    let w: Wanted = serde_json::from_value({ let mut v = unchanged(&d); v["name"] = json!("t2"); v }).unwrap();
    let token = CancellationToken::new();
    token.cancel();
    let e = apply(&p, &table(&p, "t"), &w, &d.stamp, "x", &token).await.unwrap_err();
    assert!(e.to_string().contains("tools:cancelled"), "{e:#}");
    assert_eq!(load(&p, &table(&p, "t")).await.unwrap().stamp, d.stamp);
}

/// The same edits on a real server, in tables with random names.
async fn live(var: &str) {
    let Ok(url) = std::env::var(var) else { return };
    let p = connect(crate::db::live_tests::session_from(&url)).await;
    let pg = p.engine() == Engine::Postgres;
    let ms = p.engine() == Engine::Sqlserver;
    let my = p.engine() == Engine::Mysql;
    // As the server writes them, so that the table read back is the one asked for.
    let maria = p.info.version.contains("MariaDB");
    let varchar = |n: u32| if pg { format!("character varying({n})") } else { format!("varchar({n})") };
    let int = if pg { "integer" } else if maria { "int(11)" } else { "int" };
    let bigint = if maria { "bigint(20)" } else { "bigint" };
    let tag = &uuid::Uuid::new_v4().simple().to_string()[..10];
    let t = format!("nt_design_{tag}");
    let create = if pg {
        format!("CREATE TABLE {t} (id serial PRIMARY KEY, name varchar(20) DEFAULT 'a' NOT NULL, num varchar(9) DEFAULT '5', price numeric(10,2), total numeric GENERATED ALWAYS AS (price*2) STORED, old text, CONSTRAINT uq_{tag} UNIQUE (name))")
    } else if ms {
        format!("CREATE TABLE {t} (id int IDENTITY(1,1) PRIMARY KEY, name varchar(20) COLLATE Latin1_General_BIN DEFAULT 'a' NOT NULL, num varchar(9) DEFAULT '5', price numeric(10,2), total AS (price*2), old nvarchar(max), CONSTRAINT uq_{tag} UNIQUE (name))")
    } else {
        format!("CREATE TABLE {t} (id int unsigned AUTO_INCREMENT PRIMARY KEY, name varchar(20) COLLATE utf8mb4_bin DEFAULT 'a' NOT NULL COMMENT 'it''s', num varchar(9) DEFAULT '5', price decimal(10,2), total decimal(20,2) AS (price*2) STORED, old text, ts timestamp NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP, js json, UNIQUE KEY uq_{tag} (name), FULLTEXT KEY ft_{tag} (old)) COMMENT='first'")
    };
    sql(&p, &create).await;
    sql(&p, &format!("CREATE INDEX ix_{tag} ON {t} (price DESC)")).await;
    sql(&p, &format!("INSERT INTO {t} (name, num, price) VALUES ('n1', '11', 1.5), ('n2', '12', 2.5)")).await;
    let t2 = format!("{t}_2");
    let got = edit(&p, &t, |v| {
        v["name"] = json!(t2);
        v["comment"] = json!("表 'x'");
        let c = col(v, "name");
        c["name"] = json!("title");
        c["type"] = json!(varchar(60));
        c["default"] = json!("'b''c'");
        c["comment"] = json!("标题");
        let c = col(v, "num");
        c["type"] = json!(int);
        c["default"] = json!(if pg || maria { "5" } else { "'5'" });
        c["nullable"] = json!(false);
        c["comment"] = json!("n");
        drop_col(v, "old");
        v["columns"].as_array_mut().unwrap().push(json!({"name": "code", "type": if my { "char(4)".to_owned() } else { varchar(4) }, "nullable": true, "default": "'z'", "comment": "code"}));
        let list = v["indexes"].as_array_mut().unwrap();
        list.retain(|i| !i["name"].as_str().unwrap().starts_with("ft_"));
        index(v, &format!("uq_{tag}"))["parts"] = json!([{"name": "title"}, {"name": "num"}]);
        index(v, &format!("ix_{tag}"))["name"] = json!(format!("ixr_{tag}"));
        v["indexes"].as_array_mut().unwrap().push(json!({"name": format!("ixn_{tag}"), "unique": false, "parts": [{"name": "code"}, {"name": "price", "desc": true}]}));
    })
    .await;
    eprintln!("{got:#}");
    assert_eq!(got["comment"], "表 'x'");
    assert_eq!(got["indexes"].as_array().unwrap().len(), 3);
    let rows = sql(&p, &format!("SELECT title, num, total, code FROM {t2} ORDER BY id")).await;
    assert_eq!((&rows[0][0], &rows[0][1]), (&json!("n1"), &json!(11)));
    assert_eq!(rows.len(), 2);

    // The key moves to another column; new and swapped columns.
    edit(&p, &t2, |v| {
        if my {
            col(v, "id")["auto"] = json!(false);
            let cols = v["columns"].as_array_mut().unwrap();
            let last = cols.pop().unwrap();
            cols.insert(1, last);
            cols.insert(0, json!({"name": "first", "type": "timestamp", "nullable": true}));
        }
        col(v, "title")["name"] = json!("code");
        col(v, "code")["name"] = json!("title");
        for ix in v["indexes"].as_array_mut().unwrap() {
            for part in ix["parts"].as_array_mut().unwrap() {
                let n = part["name"].as_str().unwrap().to_owned();
                part["name"] = json!(match n.as_str() { "title" => "code", "code" => "title", n => n });
            }
        }
        v["primary"] = json!(["num", "id"]);
        col(v, "num")["comment"] = json!("");
    })
    .await;
    // A new automatic key instead of the old one.
    edit(&p, &t2, |v| {
        drop_col(v, "id");
        v["columns"].as_array_mut().unwrap().push(json!({"name": "id2", "type": bigint, "nullable": false, "auto": true}));
        v["primary"] = json!(["id2"]);
    })
    .await;
    assert_eq!(sql(&p, &format!("SELECT id2 FROM {t2} ORDER BY id2")).await, vec![vec![json!(1)], vec![json!(2)]]);

    // Index names are swapped and used again, and options the designer does not show stay.
    let (a, b) = (format!("ixr_{tag}"), format!("ixn_{tag}"));
    if pg {
        sql(&p, &format!("ALTER TABLE {t2} ADD CONSTRAINT late_{tag} UNIQUE (price) DEFERRABLE INITIALLY DEFERRED")).await;
    } else if my {
        sql(&p, &format!("ALTER TABLE {t2} ADD COLUMN hid int DEFAULT 3 INVISIBLE, ADD CONSTRAINT ck_{tag} CHECK (hid > 0)")).await;
    }
    edit(&p, &t2, |v| {
        index(v, &a)["name"] = json!(b);
        index(v, &b)["name"] = json!(format!("ixz_{tag}"));
        v["indexes"].as_array_mut().unwrap().push(json!({"name": a, "unique": false, "parts": [{"name": "num"}]}));
        if pg {
            index(v, &format!("late_{tag}"))["parts"] = json!([{"name": "price"}, {"name": "num"}]);
        } else if my {
            col(v, "hid")["nullable"] = json!(false);
            col(v, "hid")["type"] = json!(bigint);
        }
    })
    .await;
    edit(&p, &t2, |v| {
        index(v, &a)["name"] = json!(b);
        index(v, &b)["name"] = json!(a);
    })
    .await;
    if pg {
        let late = sql(&p, &format!("SELECT condeferrable, condeferred FROM pg_constraint WHERE conname = 'late_{tag}'")).await;
        assert_eq!(late, vec![vec![json!(true), json!(true)]]);
    } else if my {
        let extra = sql(&p, &format!("SELECT EXTRA FROM information_schema.COLUMNS WHERE TABLE_NAME = '{t2}' AND COLUMN_NAME = 'hid'")).await;
        assert!(extra[0][0].as_str().unwrap().contains("INVISIBLE"), "{extra:?}");
    }

    // Stopped at any moment, what is reported is what happened.
    let (mut stopped, mut done) = (0, 0);
    for i in 0..24u64 {
        let d = load(&p, &table(&p, &t2)).await.unwrap();
        let mut v = unchanged(&d);
        let c = col(&mut v, "num");
        c["type"] = json!(if c["type"] == int { bigint } else { int });
        let w: Wanted = serde_json::from_value(v).unwrap();
        let id = format!("race{i}");
        let token = p.register(&id);
        let canceller = Arc::clone(&p);
        let cancel_id = id.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(i * 9)).await;
            canceller.cancel(&cancel_id);
        });
        let result = apply(&p, &table(&p, &t2), &w, &d.stamp, &id, &token).await;
        p.unregister(&id);
        timer.await.unwrap();
        let same = load(&p, &table(&p, &t2)).await.unwrap().stamp == d.stamp;
        match result {
            Ok(()) => {
                assert!(!same, "round {i}: reported as saved");
                done += 1;
            }
            Err(e) => {
                assert!(same && format!("{e:#}").contains("tools:cancelled"), "round {i}: unchanged {same}, {e:#}");
                stopped += 1;
            }
        }
    }
    eprintln!("stopped {stopped}, done {done}");
    assert!(stopped > 0);

    if my {
        // Whatever quoting the server is set to, the tools read names in backquotes.
        let mut c = p.conn("mode", "").await.unwrap();
        for mode in ["ANSI", "ANSI_QUOTES,NO_BACKSLASH_ESCAPES,NO_ZERO_DATE", ""] {
            c.conn().run(&format!("SET SESSION sql_mode = '{mode}'"), 0).await.unwrap();
            c.conn().run(crate::db::tools::MYSQL_MODE, 0).await.unwrap();
            let now = c.conn().query("SELECT @@session.sql_mode").await.unwrap().texts(0).remove(0);
            assert!(!now.contains("ANSI") && !now.contains("NO_BACKSLASH") && now.contains("STRICT_ALL_TABLES"), "{mode}: {now}");
            assert_eq!(mode.contains("NO_ZERO_DATE"), now.contains("NO_ZERO_DATE"), "{mode}: {now}");
            let ddl = c.conn().query(&format!("SHOW CREATE TABLE {t2}")).await.unwrap().texts(1).remove(0);
            assert!(ddl.contains("`id2`"), "{ddl}");
        }
    }
    if pg {
        // The index of an exclusion constraint looks like any other one.
        sql(&p, &format!("ALTER TABLE {t2} ADD CONSTRAINT excl_{tag} EXCLUDE USING btree (price WITH =, num WITH =)")).await;
        let d = load(&p, &table(&p, &t2)).await.unwrap();
        assert!(d.indexes.iter().any(|i| i.name == format!("excl_{tag}") && i.fixed), "{d:?}");
        edit(&p, &t2, |v| index(v, &format!("excl_{tag}"))["name"] = json!(format!("excl2_{tag}"))).await;
        let kind = sql(&p, &format!("SELECT contype::text FROM pg_constraint WHERE conname = 'excl2_{tag}'")).await;
        assert_eq!(kind, vec![vec![json!("x")]]);

        // Somebody comments on the table while the user waits for the lock, on a server that
        // would keep the snapshot from before it.
        sql(&p, "ALTER ROLE CURRENT_USER SET default_transaction_isolation = 'repeatable read'").await;
        let d = load(&p, &table(&p, &t2)).await.unwrap();
        let mut v = unchanged(&d);
        v["comment"] = json!("mine");
        let mut other = p.conn("other", "").await.unwrap();
        other.conn().run("BEGIN", 0).await.unwrap();
        other.conn().run(&format!("COMMENT ON TABLE {t2} IS 'theirs'"), 0).await.unwrap();
        let (saved, _) = tokio::join!(save(&p, &t2, &d.stamp, &v), async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            other.conn().run("COMMIT", 0).await.unwrap();
        });
        sql(&p, "ALTER ROLE CURRENT_USER RESET default_transaction_isolation").await;
        assert!(saved.unwrap_err().to_string().contains("design:changed"));
        assert_eq!(load(&p, &table(&p, &t2)).await.unwrap().comment, "theirs");
        drop(other);
    }

    // Stopped while it was still being prepared: nothing runs.
    let d = load(&p, &table(&p, &t2)).await.unwrap();
    let mut v = unchanged(&d);
    v["comment"] = json!("never");
    let token = CancellationToken::new();
    token.cancel();
    let w: Wanted = serde_json::from_value(v).unwrap();
    assert!(apply(&p, &table(&p, &t2), &w, &d.stamp, "x", &token).await.unwrap_err().to_string().contains("tools:cancelled"));
    assert_eq!(load(&p, &table(&p, &t2)).await.unwrap().stamp, d.stamp);

    // A value that does not fit: nothing changes.
    let d = load(&p, &table(&p, &t2)).await.unwrap();
    let mut v = unchanged(&d);
    col(&mut v, "code")["type"] = json!(varchar(1));
    col(&mut v, "code")["default"] = json!(null);
    v["columns"].as_array_mut().unwrap().push(json!({"name": "extra", "type": "int", "nullable": true}));
    let e = save(&p, &t2, &d.stamp, &v).await.unwrap_err();
    eprintln!("{e:#}");
    let after = load(&p, &table(&p, &t2)).await.unwrap();
    assert_eq!(after.stamp, d.stamp);

    // Somebody else uses the table: waiting for it can be stopped, and nothing has changed.
    let mut other = p.conn("other", "").await.unwrap();
    other.conn().run(dialect::begin(p.engine()), 0).await.unwrap();
    other.conn().query(&format!("SELECT * FROM {t2}{}", if ms { " WITH (HOLDLOCK)" } else { "" })).await.unwrap();
    let mut v = unchanged(&d);
    v["columns"].as_array_mut().unwrap().push(json!({"name": "extra", "type": int, "nullable": true}));
    let token = p.register("stop");
    let canceller = Arc::clone(&p);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        canceller.cancel("stop");
    });
    let started = std::time::Instant::now();
    let w: Wanted = serde_json::from_value(v).unwrap();
    let e = apply(&p, &table(&p, &t2), &w, &d.stamp, "stop", &token).await.unwrap_err();
    eprintln!("stopped after {:?}: {e:#}", started.elapsed());
    assert!(started.elapsed() > Duration::from_millis(600) && started.elapsed() < Duration::from_secs(9));
    other.conn().run(dialect::rollback(p.engine()), 0).await.unwrap();
    drop(other);
    assert_eq!(load(&p, &table(&p, &t2)).await.unwrap().stamp, d.stamp);
    sql(&p, &format!("DROP TABLE {t2}")).await;
}

#[tokio::test]
#[ignore = "requires NEXTERM_TEST_PG"]
async fn postgres_design() {
    live("NEXTERM_TEST_PG").await;
}

#[tokio::test]
#[ignore = "requires NEXTERM_TEST_MYSQL"]
async fn mysql_design() {
    live("NEXTERM_TEST_MYSQL").await;
}

#[tokio::test]
#[ignore = "requires NEXTERM_TEST_MSSQL"]
async fn sqlserver_design() {
    live("NEXTERM_TEST_MSSQL").await;
}
