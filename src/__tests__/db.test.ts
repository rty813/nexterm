import { describe, expect, it } from "vitest";
import { dbFallbackLabel, dbSessionFromUrl, dbTargetSummary, parseDbUrl, redactUri } from "../utils/dbSession";
import { cellCopyText, cellText, parseEditInput, sameCell } from "../utils/dbCell";
import { autoWidths, columnOffsets, dropIndex, frozenFirst, loadGridLayout, mergeOrder, moveFocus, moveItem, nearestMatch, reorderShown, saveGridLayout, searchCells, selectionTsv, selectRows, visibleRange, ROW_HEIGHT, MIN_COL_SHRINK } from "../utils/dbGrid";
import { addInsert, deletePlan, deleteRows, duplicatedKeys, duplicateRows, editCount, emptyEdits, setCell, setInsertCell, shownCell, toRowEdits, toggleDelete } from "../utils/dbEdits";
import { filterHistory, loadHistory, pushHistory, saveHistory } from "../utils/dbHistory";
import { completionSchema, formatterLanguage, quoteIdent, quoteString } from "../utils/dbDialect";
import {
  invalidRules,
  mongoSuggestion,
  newFilterRule,
  pickedValues,
  ruleSql,
  rulesMongo,
  rulesSql,
  sortMongo,
  sortOrder,
  toggleSort,
  valuesLabel,
  type FilterRule,
} from "../utils/dbFilter";
import { cellKind, commonKind, extJsonKind } from "../utils/dbCell";
import { jsonTokens } from "../utils/jsonTokens";
import { formatReply, keyTree, quoteArg, ttlText } from "../utils/redisKeys";
import { isTerminalSession } from "../types/domain";
import type { ColumnInfo, DbColumn } from "../types/db";

describe("database connection URLs", () => {
  it("parses SQL engine URLs", () => {
    const p = parseDbUrl("mysql://root:p%40ss@db.example.com:3307/app?ssl-mode=REQUIRED")!;
    expect(p).toMatchObject({ host: "db.example.com", port: 3307, username: "root", password: "p@ss" });
    expect(p.db).toMatchObject({ engine: "mysql", database: "app", tls: { mode: "require" } });
    expect(parseDbUrl("postgresql://u@[::1]/postgres?sslmode=verify-full")).toMatchObject({ host: "::1", port: 5432, db: { engine: "postgres", tls: { mode: "verify-full" } } });
    expect(parseDbUrl("mariadb://h")!.db.variant).toBe("mariadb");
    expect(parseDbUrl("sqlserver://sa:x@h")!.db.engine).toBe("sqlserver");
    expect(parseDbUrl("sqlite:///C:/data/a.db")!.db.file).toBe("C:/data/a.db");
    expect(parseDbUrl("ssh://h")).toBeNull();
    expect(parseDbUrl("db.example.com")).toBeNull();
  });

  it("keeps Redis db numbers and MongoDB connection strings without the password", () => {
    const r = parseDbUrl("rediss://:secret@cache:6380/3")!;
    expect(r).toMatchObject({ host: "cache", port: 6380, username: "", password: "secret", db: { engine: "redis", options: { db: 3 }, tls: { mode: "require" } } });
    const m = parseDbUrl("mongodb+srv://bob:pw@cluster0.example.net/shop?retryWrites=true")!;
    expect(m.password).toBe("pw");
    expect(m.db.options).toEqual({ uri: "mongodb+srv://bob@cluster0.example.net/shop?retryWrites=true" });
    expect(m.db.database).toBe("shop");
    expect(redactUri("mongodb://bob:pw@h/x")).toBe("mongodb://bob:***@h/x");
  });

  it("builds sessions and labels", () => {
    const s = dbSessionFromUrl("postgres://alice@pg.example.com:6543/sales", "id1")!;
    expect(s).toMatchObject({ protocol: "database", host: "pg.example.com", port: 6543, label: "PostgreSQL pg.example.com/sales" });
    expect(dbTargetSummary(s)).toBe("PostgreSQL alice@pg.example.com:6543/sales");
    expect(dbFallbackLabel({ host: "", port: 0, username: "", db: { engine: "sqlite", variant: "", database: "", file: "C:\\x\\shop.db", readOnly: false } })).toBe("shop.db");
    expect(isTerminalSession(s)).toBe(false);
    expect(isTerminalSession({ protocol: "ssh" })).toBe(true);
    expect(isTerminalSession({ protocol: "adb", adb: { serial: "", connect: "usb", view: "logcat" } })).toBe(false);
  });
});

describe("database cells", () => {
  it("shows values on one line", () => {
    expect(cellText("a\nb\tc")).toBe("a↵b  c");
    expect(cellText({ $bin: "00ff", len: 2 })).toBe("0x00ff (2 B)");
    expect(cellText({ $text: "abc", len: 9000000, cut: true })).toBe("abc");
    expect(cellText(12)).toBe("12");
    expect(cellCopyText(null)).toBe("NULL");
    expect(cellCopyText('a"b')).toBe('"a""b"');
  });

  it("parses edits", () => {
    expect(parseEditInput("0xAB", "binary")).toEqual({ $bin: "ab", len: 1 });
    expect(parseEditInput("yes", "bool")).toBe(true);
    expect(parseEditInput("12345678901234567890", "number")).toBe("12345678901234567890");
    expect(sameCell(5, "5")).toBe(true);
    expect(sameCell(null, "")).toBe(false);
  });
});

describe("result grid", () => {
  const cols: DbColumn[] = [
    { name: "id", dbType: "int", kind: "number" },
    { name: "name", dbType: "text", kind: "text" },
  ];

  it("windows rows and columns", () => {
    const x = columnOffsets([100, 100, 100, 100, 100, 100, 100, 100]);
    expect(x[8]).toBe(800);
    const r = visibleRange(ROW_HEIGHT * 100, ROW_HEIGHT * 10, 1000, 350, 200, x);
    expect(r.rows).toEqual([90, 120]);
    expect(r.cols).toEqual([1, 8]);
    expect(autoWidths(cols, [[1, "a much longer name"]])[1]).toBeGreaterThan(autoWidths(cols, [[1, "a"]])[1]);
  });

  it("moves the focus and copies a block", () => {
    expect(moveFocus({ row: 0, col: 0 }, "ArrowUp", 10, 2, 5, false)).toEqual({ row: 0, col: 0 });
    expect(moveFocus({ row: 3, col: 0 }, "End", 10, 2, 5, true)).toEqual({ row: 9, col: 1 });
    expect(moveFocus({ row: 3, col: 0 }, "x", 10, 2, 5, false)).toBeNull();
    const rows = [[1, "a"], [2, null]];
    expect(selectionTsv({ anchor: { row: 1, col: 1 }, focus: { row: 0, col: 0 } }, cols, (i) => rows[i], true)).toBe("id\tname\r\n1\ta\r\n2\tNULL");
  });
});

describe("pending grid edits", () => {
  it("collects updates, deletions and inserts", () => {
    let e = emptyEdits();
    e = setCell(e, 0, "name", "x", "a");
    e = setCell(e, 1, "name", "b", "b");
    expect(editCount(e)).toBe(1);
    expect(shownCell(e, 0, "name", "a")).toBe("x");
    e = setCell(e, 0, "name", "a", "a");
    expect(editCount(e)).toBe(0);
    e = setCell(e, 2, "name", "y", "c");
    e = toggleDelete(e, [3, 2]);
    e = addInsert(e, { id: null });
    e = setInsertCell(e, 0, "name", "new");
    const edits = toRowEdits(e, (r) => ({ id: r + 1 }));
    expect(edits).toEqual([
      { op: "delete", key: { id: 3 } },
      { op: "delete", key: { id: 4 } },
      { op: "insert", values: { id: null, name: "new" } },
    ]);
    expect(editCount(toggleDelete(e, [2, 3]))).toBe(2);
  });
});

describe("deleting and duplicating rows", () => {
  const column = (name: string, extra: Partial<ColumnInfo> = {}): ColumnInfo => ({ name, dbType: "int", nullable: true, key: false, auto: false, ...extra });

  it("marks loaded rows and drops new ones", () => {
    let e = addInsert(addInsert(emptyEdits(), { a: 1 }), { a: 2 });
    // Rows 0-2 are loaded, 3 and 4 are new.
    expect(deletePlan(e, [3, 4], 3)).toEqual({ kind: "removeNew", count: 2 });
    expect(deleteRows(e, [3], 3)).toMatchObject({ inserts: [{ a: 2 }] });
    expect(deleteRows(e, [3], 3).deletes.size).toBe(0);
    expect(deletePlan(e, [1, 2, 3], 3)).toEqual({ kind: "delete", count: 3 });
    e = deleteRows(e, [1, 2, 3], 3);
    expect([...e.deletes]).toEqual([1, 2]);
    expect(e.inserts).toEqual([{ a: 2 }]);
    // Partly marked rows are all marked; only a fully marked selection is taken back.
    e = deleteRows(e, [0, 1], 3);
    expect([...e.deletes].sort()).toEqual([0, 1, 2]);
    expect(deletePlan(e, [0, 1], 3).kind).toBe("undelete");
    expect([...deleteRows(e, [0, 1], 3).deletes]).toEqual([2]);
  });

  it("copies the values the server does not fill in", () => {
    const meta = { columns: [column("id", { key: true, auto: true }), column("name"), column("code")], rowKey: ["id"], indexes: [{ name: "u", columns: ["code"], unique: true, primary: false }] };
    const copies = duplicateRows(meta, [{ __rowid__: 7, id: 1, name: null, code: 5 }, { name: "new" }])!;
    expect(copies).toEqual([{ name: null, code: 5 }, { name: "new" }]);
    expect(duplicatedKeys(meta, copies)).toEqual(["code"]);
    // NULL never clashes in a unique index.
    expect(duplicatedKeys(meta, [{ name: "a", code: null }])).toEqual([]);
    expect(duplicateRows(meta, [{ name: { $text: "abc", cut: true } }])).toBeNull();
    const typed = { columns: [column("a", { key: true }), column("b", { key: true })], rowKey: ["a", "b"], indexes: [] };
    expect(duplicatedKeys(typed, duplicateRows(typed, [{ a: 1, b: 2 }])!)).toEqual(["a", "b"]);
  });

  it("selects whole rows from the row numbers", () => {
    const rows = (a: number, b: number) => ({ anchor: { row: a, col: 0 }, focus: { row: b, col: 4 } });
    const cells = { anchor: { row: 5, col: 2 }, focus: { row: 3, col: 1 } };
    expect(selectRows(cells, 4, 4, "click")).toEqual(rows(4, 4));
    expect(selectRows(cells, 1, 4, "extend")).toEqual(rows(5, 1));
    expect(selectRows(cells, 4, 4, "menu")).toEqual(rows(3, 5));
    expect(selectRows(cells, 6, 4, "menu")).toEqual(rows(6, 6));
    expect(selectRows(null, 2, 4, "extend")).toEqual(rows(2, 2));
  });
});

describe("query history", () => {
  it("keeps the newest first without duplicates", () => {
    let h = pushHistory([], { sql: "select 1", database: "", at: 1, ok: true });
    h = pushHistory(h, { sql: "select 2", database: "", at: 2, ok: true });
    h = pushHistory(h, { sql: " select 1 ", database: "", at: 3, ok: false });
    expect(h.map((x) => x.sql)).toEqual(["select 1", "select 2"]);
    expect(pushHistory(h, { sql: "  ", database: "", at: 4, ok: true })).toBe(h);
    expect(filterHistory(h, "SELECT 2")).toHaveLength(1);
    const store = new Map<string, string>();
    const storage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) };
    saveHistory("s1", h, storage);
    expect(loadHistory("s1", storage)).toEqual(h);
    expect(loadHistory("other", storage)).toEqual([]);
  });
});

describe("dialects and filters", () => {
  it("quotes names and strings", () => {
    expect(quoteIdent("mysql", "users")).toBe("users");
    expect(quoteIdent("mysql", "order")).toBe("`order`");
    expect(quoteIdent("sqlserver", "my table")).toBe("[my table]");
    expect(quoteIdent("postgres", "Camel")).toBe("Camel");
    expect(quoteIdent("postgres", 'a"b')).toBe('"a""b"');
    expect(quoteString("mysql", "it's\\")).toBe("'it''s\\\\'");
    expect(formatterLanguage("postgres", "redshift")).toBe("redshift");
    expect(formatterLanguage("sqlserver")).toBe("transactsql");
  });

  it("builds completion namespaces", () => {
    const ns = completionSchema("postgres", [
      { name: "users", parent: "public", columns: ["id", "name"], kind: "table" },
      { name: "log", parent: "audit", columns: ["at"], kind: "table" },
    ], "public") as Record<string, { self: { label: string }; children: unknown }>;
    expect(Object.keys(ns).sort()).toEqual(["audit", "public", "users"]);
    expect(ns.users.children).toEqual([{ label: "id", type: "property" }, { label: "name", type: "property" }]);
  });

});

const rule = (column: string, op: FilterRule["op"], values: string[], type: FilterRule["type"] = "text", join: FilterRule["join"] = "and"): FilterRule => ({
  ...newFilterRule(column, type),
  op,
  values,
  join,
});

describe("visual filter and sort", () => {
  it("turns rules into SQL", () => {
    expect(ruleSql("mysql", rule("age", ">", ["30"], "number"))).toBe("`age` > 30");
    expect(ruleSql("mysql", rule("name", "=", ["1 or 1=1"]))).toBe("`name` = '1 or 1=1'");
    expect(ruleSql("postgres", rule("name", "contains", ["50%_"]))).toBe(String.raw`CAST("name" AS TEXT) ILIKE '%50\%\_%' ESCAPE '\'`);
    expect(ruleSql("sqlserver", rule("x", "isNull", []))).toBe("[x] IS NULL");
    expect(ruleSql("sqlite", rule("id", "in", ["1", "2"], "number"))).toBe(`"id" IN (1, 2)`);
    expect(ruleSql("sqlite", rule("id", "in", ["1", "x"], "number"))).toBeNull();
    expect(ruleSql("sqlite", rule("id", ">", [""], "number"))).toBeNull();
    expect(ruleSql("postgres", rule("t", "between", ["a", "b"]))).toBe(`("t" BETWEEN 'a' AND 'b')`);
    expect(ruleSql("postgres", rule("ok", "=", ["yes"], "bool"))).toBe(`"ok" = TRUE`);
    expect(ruleSql("mysql", rule("at", ">", ["NOW()"], "raw"))).toBe("`at` > NOW()");
    expect(ruleSql("mysql", rule("s", "=", [""]))).toBe("`s` = ''");
    const rules = [rule("a", "=", ["1"], "number"), rule("b", "=", ["2"], "number", "or"), { ...rule("c", "=", ["3"]), enabled: false }];
    expect(rulesSql("sqlite", rules)).toBe(`"a" = 1 OR "b" = 2`);
    expect(rulesSql("sqlite", rules, "x > 1")).toBe(`("a" = 1 OR "b" = 2) AND (x > 1)`);
    expect(rulesSql("sqlite", [], "x > 1")).toBe("x > 1");
    expect(invalidRules("sqlite", [rule("id", "=", ["abc"], "number")])).toHaveLength(1);
    expect(valuesLabel(rule("c", "in", ["a", "b", "c", "d"]))).toBe("a, b +2");
  });

  it("sorts by header clicks and the editor", () => {
    let s = toggleSort([], "a", false);
    expect(sortOrder(s)).toEqual([["a", false]]);
    s = toggleSort(s, "a", false);
    expect(sortOrder(s)).toEqual([["a", true]]);
    s = toggleSort(s, "b", true);
    expect(sortOrder(s)).toEqual([["a", true], ["b", false]]);
    expect(sortOrder(toggleSort(s, "a", false))).toEqual([]);
    expect(sortMongo(s)).toEqual({ a: -1, b: 1 });
  });

  it("turns rules into MongoDB filters", () => {
    expect(rulesMongo([rule("_id", "=", ["65A1b2c3d4e5f60718293a4b"], "objectId")])).toEqual({ _id: { $oid: "65a1b2c3d4e5f60718293a4b" } });
    expect(rulesMongo([rule("n", ">=", ["9007199254740993"], "number")])).toEqual({ n: { $gte: { $numberLong: "9007199254740993" } } });
    expect(rulesMongo([rule("s", "contains", ["a.b"]), rule("t", "notNull", [])])).toEqual({ $and: [{ s: { $regex: String.raw`a\.b`, $options: "i" } }, { t: { $ne: null } }] });
    expect(rulesMongo([rule("a", "=", ["1"], "number"), rule("b", "in", ["x", "y"], "text", "or"), rule("c", "=", ["true"], "bool")])).toEqual({
      $or: [{ a: 1 }, { $and: [{ b: { $in: ["x", "y"] } }, { c: true }] }],
    });
    expect(rulesMongo([rule("_id", "=", ["nope"], "objectId")])).toEqual({});
    expect(rulesMongo([])).toEqual({});
  });

  it("offers found values with the type that writes them back", () => {
    expect(mongoSuggestion({ $oid: "65a1b2c3d4e5f60718293a4b" })).toEqual({ label: "65a1b2c3d4e5f60718293a4b", value: "65a1b2c3d4e5f60718293a4b", type: "objectId" });
    expect(mongoSuggestion(3)?.type).toBe("number");
    expect(mongoSuggestion(null)).toBeNull();
    const date = mongoSuggestion({ $date: "2026-01-01T00:00:00Z" })!;
    expect(date).toMatchObject({ label: "2026-01-01T00:00:00Z", value: "2026-01-01T00:00:00Z", type: "time" });
    expect(mongoSuggestion({ $date: { $numberLong: "0" } })).toMatchObject({ value: "1970-01-01T00:00:00.000Z", type: "time" });
    expect(pickedValues([mongoSuggestion("a")!, mongoSuggestion(2)!])).toEqual({ type: "raw", values: ['"a"', "2"] });
    expect(pickedValues([mongoSuggestion("a")!, mongoSuggestion("b")!])).toEqual({ type: "text", values: ["a", "b"] });
  });
});

describe("colours by data type", () => {
  it("knows the kind of values", () => {
    expect(extJsonKind({ $oid: "x" })).toBe("objectid");
    expect(extJsonKind({ $date: "x" })).toBe("time");
    expect(extJsonKind({ $numberLong: "1" })).toBe("number");
    expect(extJsonKind({ a: 1 })).toBe("json");
    expect(commonKind(["number", "other", "number"])).toBe("number");
    expect(commonKind(["number", "text"])).toBe("other");
    expect(cellKind("other", 3)).toBe("number");
    expect(cellKind("other", { $bin: "00", len: 1 })).toBe("binary");
    expect(cellKind("time", "2026")).toBe("time");
  });

  it("colours JSON", () => {
    const kinds = jsonTokens(JSON.stringify({ _id: { $oid: "abc" }, n: 1.5, ok: true, z: null, s: "x:1", at: { $date: "2026" } }, null, 2))
      .filter((t) => t.kind !== "punct")
      .map((t) => `${t.kind}:${t.text}`);
    expect(kinds).toEqual([
      'key:"_id"', 'key:"$oid"', 'objectid:"abc"', 'key:"n"', "number:1.5", 'key:"ok"', "bool:true", 'key:"z"', "null:null",
      'key:"s"', 'string:"x:1"', 'key:"at"', 'key:"$date"', 'date:"2026"',
    ]);
  });
});

describe("redis keys", () => {
  it("groups keys into folders", () => {
    const t = keyTree(
      [
        { key: "user:1:name", type: "string", ttl: -1 },
        { key: "user:2:name", type: "string", ttl: -1 },
        { key: "plain", type: "hash", ttl: 1000 },
        { key: { $bin: "ff", len: 1 }, type: "string", ttl: -1 },
      ],
      ":"
    );
    expect(t.count).toBe(4);
    expect(t.keys.length).toBe(2);
    expect(t.folders[0]).toMatchObject({ name: "user", prefix: "user:", count: 2 });
    expect(t.folders[0].folders.map((f) => f.prefix)).toEqual(["user:1:", "user:2:"]);
    expect(keyTree(t.keys, "").folders).toEqual([]);
  });

  it("formats TTLs, arguments and replies", () => {
    expect(ttlText(-1)).toBe("");
    expect(ttlText(65_000)).toBe("1m 5s");
    expect(ttlText(90_000_000)).toBe("1d 1h");
    expect(quoteArg("a b")).toBe('"a b"');
    expect(quoteArg("plain")).toBe("plain");
    expect(formatReply(["a", 1, null, ["x"]])).toBe('1) "a"\n2) (integer) 1\n3) (nil)\n4) 1) "x"');
    expect(formatReply({ $status: "OK" })).toBe("OK");
    expect(formatReply({ $error: "ERR x" })).toBe("(error) ERR x");
  });
});

describe("quick connect database URLs", async () => {
  const { parseQuickConnectInput } = await import("../utils/quickConnect");
  it("opens database sessions", () => {
    const s = parseQuickConnectInput("redis://cache.local:6380/2")!;
    expect(s).toMatchObject({ protocol: "database", host: "cache.local", port: 6380, db: { engine: "redis", options: { db: 2 } } });
    expect(parseQuickConnectInput("root@db.example.com")!.protocol).toBe("ssh");
  });
});

describe("quick connect database URLs", () => {
  it("opens database sessions", async () => {
    const { parseQuickConnectInput } = await import("../utils/quickConnect");
    const s = parseQuickConnectInput("redis://db.example.com:6380/2")!;
    expect(s).toMatchObject({ protocol: "database", host: "db.example.com", port: 6380, db: { engine: "redis", options: { db: 2 } } });
    expect(parseQuickConnectInput("root@db.example.com")!.protocol).toBe("ssh");
  });
});

describe("rows per page and export limits", () => {
  it("reads typed row counts", async () => {
    const { parseRowLimit, loadFetchSize, saveFetchSize, pageSlice, pageCount } = await import("../utils/dbRows");
    expect(parseRowLimit(" 1,000 ")).toBe(1000);
    expect(parseRowLimit("0")).toBeNull();
    expect(parseRowLimit("1.5")).toBeNull();
    expect(parseRowLimit("-3")).toBeNull();
    expect(parseRowLimit("2000001", 1_000_000)).toBeNull();
    const store = new Map<string, string>();
    const storage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) };
    expect(loadFetchSize(storage)).toBe(1000);
    saveFetchSize(10000, storage);
    expect(loadFetchSize(storage)).toBe(10000);
    // "All rows" is not remembered.
    saveFetchSize(0, storage);
    expect(loadFetchSize(storage)).toBe(10000);
    store.set("nexterm.db.fetchSize", "abc");
    expect(loadFetchSize(storage)).toBe(1000);
    // 10000 fetched rows, 1000 per page: 10 pages.
    expect(pageCount(10000, 1000)).toBe(10);
    expect(pageCount(0, 1000)).toBe(1);
    expect(pageSlice(9, 1000, 10000)).toEqual({ page: 9, start: 9000, count: 1000 });
    expect(pageSlice(12, 1000, 2500)).toEqual({ page: 2, start: 2000, count: 500 });
    expect(pageSlice(0, 1000, 0)).toEqual({ page: 0, start: 0, count: 0 });
  });
});

describe("conditions in parentheses", () => {
  it("compiles groups to SQL and MongoDB", async () => {
    const f = await import("../utils/dbFilter");
    const a = rule("a", "=", ["1"], "number");
    const b = rule("b", "=", ["2"], "number");
    const c = rule("c", "=", ["3"], "number", "or");
    const nodes = [a, f.newFilterGroup([b, c])];
    expect(f.rulesSql("sqlite", nodes)).toBe(`"a" = 1 AND ("b" = 2 OR "c" = 3)`);
    expect(f.rulesSql("sqlite", nodes, "x > 1")).toBe(`"a" = 1 AND ("b" = 2 OR "c" = 3) AND (x > 1)`);
    expect(f.rulesMongo(nodes)).toEqual({ $and: [{ a: 1 }, { $or: [{ b: 2 }, { c: 3 }] }] });
    // A group of one term needs no parentheses; an empty or switched-off one is left out.
    expect(f.rulesSql("sqlite", [a, f.newFilterGroup([b], "or")])).toBe(`"a" = 1 OR "b" = 2`);
    expect(f.rulesSql("sqlite", [a, { ...f.newFilterGroup([b, c]), enabled: false }])).toBe(`"a" = 1`);
    expect(f.activeRules([a, { ...f.newFilterGroup([b, c]), enabled: false }])).toHaveLength(1);
    expect(f.invalidRules("sqlite", [f.newFilterGroup([rule("n", "=", ["x"], "number")])])).toHaveLength(1);
  });

  it("edits the tree", async () => {
    const f = await import("../utils/dbFilter");
    const a = rule("a", "=", ["1"], "number");
    const b = rule("b", "=", ["2"], "number", "or");
    let nodes: import("../utils/dbFilter").FilterNode[] = f.wrapNode([a, b], b.id);
    const g = nodes[1] as import("../utils/dbFilter").FilterGroup;
    expect(g.join).toBe("or");
    expect((g.children[0] as typeof a).join).toBe("and");
    const c = rule("c", "=", ["3"], "number", "or");
    nodes = f.appendTo(nodes, g.id, c);
    expect(f.rulesSql("sqlite", nodes)).toBe(`"a" = 1 OR ("b" = 2 OR "c" = 3)`);
    nodes = f.updateNode(nodes, c.id, { join: "and" });
    expect(f.rulesSql("sqlite", nodes)).toBe(`"a" = 1 OR ("b" = 2 AND "c" = 3)`);
    const d = rule("d", "isNull", []);
    nodes = f.insertAfter(nodes, b.id, d);
    expect((nodes[1] as typeof g).children.map((n) => n.id)).toEqual([b.id, d.id, c.id]);
    expect(f.rulesSql("sqlite", f.unwrapGroup(nodes, g.id))).toBe(`"a" = 1 OR "b" = 2 AND "d" IS NULL AND "c" = 3`);
    // Removing the last condition in parentheses removes them too.
    nodes = f.removeNode(f.removeNode(f.removeNode(nodes, b.id), c.id), d.id);
    expect(nodes.map((n) => n.id)).toEqual([a.id]);
  });

  it("lists nested MongoDB fields", async () => {
    const { mongoFieldPaths } = await import("../utils/dbFilter");
    const paths = mongoFieldPaths([
      { name: "x", _id: { $oid: "a" }, addr: { city: "c", geo: { lat: 1 } }, tags: [{ k: 1 }] },
      { name: "y", n: 2 },
    ]);
    expect(paths.map((p) => p.name)).toEqual(["_id", "name", "addr", "addr.city", "addr.geo", "addr.geo.lat", "tags", "n"]);
    expect(paths[0]).toMatchObject({ kind: "objectid", type: "ObjectId" });
    expect(paths.find((p) => p.name === "addr.geo.lat")?.kind).toBe("number");
  });
});

describe("recent conditions", () => {
  it("keeps the newest first", async () => {
    const { pushRecent, matchRecent, loadRecent, saveRecent, loadMongoView, saveMongoView } = await import("../utils/dbRecent");
    let l = pushRecent([], '{"a": 1}');
    l = pushRecent(l, " {} ");
    l = pushRecent(l, '{"a": 1}');
    expect(l).toEqual(['{"a": 1}', "{}"]);
    expect(pushRecent(l, "  ")).toBe(l);
    expect(pushRecent(["1", "2", "3"], "4", 3)).toEqual(["4", "1", "2"]);
    expect(matchRecent(l, "A")).toEqual(['{"a": 1}']);
    expect(matchRecent(l, "")).toEqual(l);
    const store = new Map<string, string>();
    const storage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) };
    saveRecent("mongoFilter", l, storage);
    expect(loadRecent("mongoFilter", storage)).toEqual(l);
    expect(loadRecent("other", storage)).toEqual([]);
    store.set("nexterm.db.recent.bad", "{");
    expect(loadRecent("bad", storage)).toEqual([]);
    expect(loadMongoView(storage)).toBe("docs");
    saveMongoView("table", storage);
    expect(loadMongoView(storage)).toBe("table");
  });
});

describe("time values and MongoDB fields in the grid", () => {
  it("writes times", async () => {
    const f = await import("../utils/dbFilter");
    expect(f.pickedTime("2026-11-28T10:05")).toBe("2026-11-28 10:05:00");
    expect(f.pickedTime("2026-11-28T10:05:30")).toBe("2026-11-28 10:05:30");
    expect(f.timeForPicker("2026-11-28 16:14:02.33+08")).toBe("2026-11-28T16:14:02");
    expect(f.timeForPicker("abc")).toBe("");
    expect(f.ruleSql("postgres", rule("created", ">=", ["2026-11-28 10:00:00"], "time"))).toBe(`"created" >= '2026-11-28 10:00:00'`);
    expect(f.ruleSql("postgres", rule("created", ">=", ["  "], "time"))).toBeNull();
    const m = f.rulesMongo([rule("at", "<", ["2026-11-28T10:00:00Z"], "time")]);
    expect(m).toEqual({ at: { $lt: { $date: "2026-11-28T10:00:00.000Z" } } });
    expect(f.invalidMongoRules([rule("at", "<", ["not a date"], "time")])).toHaveLength(1);
    expect(f.defaultValueType("time", "created", false)).toBe("time");
  });

  it("reads nested fields and builds quick conditions", async () => {
    const m = await import("../utils/dbMongo");
    const docs = [{ _id: { $oid: "a" }, name: "x", addr: { city: "c", geo: { lat: 1 } }, tags: ["t"] }];
    expect(m.getPath(docs[0], "addr.geo.lat")).toBe(1);
    expect(m.getPath(docs[0], "tags.0")).toBe("t");
    expect(m.getPath(docs[0], "addr.nope.x")).toBeUndefined();
    expect(m.docColumns(docs).map((c) => c.name)).toEqual(["_id", "name", "addr", "tags"]);
    expect(m.docColumns(docs, new Set(["addr"])).map((c) => c.name)).toEqual(["_id", "name", "addr", "addr.city", "addr.geo", "tags"]);
    const both = new Set(["addr", "addr.geo"]);
    expect(m.docColumns(docs, both).map((c) => c.name)).toEqual(["_id", "name", "addr", "addr.city", "addr.geo", "addr.geo.lat", "tags"]);
    expect(m.docColumns(docs, new Set(["tags"])).map((c) => c.name)).toEqual(["_id", "name", "addr", "tags", "tags.0"]);
    expect(m.isExpandable([1])).toBe(true);
    expect(m.isExpandable([])).toBe(false);
    expect(m.isExpandable({ $date: "x" })).toBe(false);
    expect(m.expandedParent("addr.geo.lat", both)).toBe("addr.geo");
    expect(m.expandedParent("addr.city", both)).toBe("addr");
    expect(m.expandedParent("name", both)).toBeNull();
    expect([...m.collapseField(both, "addr")]).toEqual([]);
    expect(m.isSubDocument({ a: 1 })).toBe(true);
    expect(m.isSubDocument({ $oid: "x" })).toBe(false);
    expect(m.isSubDocument([1])).toBe(false);
    // Time series: the time fields come first.
    const ts = [{ _id: { $oid: "a" }, v: 1, ts: { $date: "2026-11-28T00:00:00Z" } }];
    expect(m.docColumns(ts).map((c) => c.name)).toEqual(["ts", "_id", "v"]);
    expect(m.fieldPath(["items", 0, "name"])).toBe("items.0.name");
    expect(m.sortPairs('{"a": -1, "b": 1}')).toEqual([["a", true], ["b", false]]);
    expect(m.sortPairs("nope")).toEqual([]);
    const f = await import("../utils/dbFilter");
    expect(f.rulesMongo([m.quickRule("_id", { $oid: "65a1b2c3d4e5f60718293a4b" }, "=")])).toEqual({ _id: { $oid: "65a1b2c3d4e5f60718293a4b" } });
    expect(f.rulesMongo([m.quickRule("n", 3, "!=")])).toEqual({ n: { $ne: 3 } });
    expect(f.rulesMongo([m.quickRule("n", 3, ">=")])).toEqual({ n: { $gte: 3 } });
    expect(f.rulesMongo([m.quickRule("at", { $date: "2026-11-28T00:00:00Z" }, "<")])).toEqual({ at: { $lt: { $date: "2026-11-28T00:00:00.000Z" } } });
    expect(f.rulesMongo([m.quickRule("s", "a.b", "startsWith")])).toEqual({ s: { $regex: String.raw`^a\.b`, $options: "i" } });
    expect(f.rulesMongo([m.quickRule("x", null, "=")])).toEqual({ x: null });
    expect(f.rulesMongo([m.quickRule("x", undefined, "notNull")])).toEqual({ x: { $ne: null } });
    expect(f.quickFilterOps(null, true)).toEqual(["isNull", "notNull"]);
    expect(f.quickFilterOps(3, false)).toEqual(["=", "!=", "<", "<=", ">", ">=", "isNull", "notNull"]);
    expect(f.quickFilterOps("x", true)).toContain("contains");
  });
});

describe("sorting from headers and editing MongoDB values", () => {
  it("sets a column's sort", async () => {
    const f = await import("../utils/dbFilter");
    let s = f.setSortDir([], "a", "asc", false);
    expect(f.sortOrder(s)).toEqual([["a", false]]);
    s = f.setSortDir(s, "b", "desc", true);
    expect(f.sortOrder(s)).toEqual([["a", false], ["b", true]]);
    s = f.setSortDir(s, "a", "desc", true);
    expect(f.sortOrder(s)).toEqual([["a", true], ["b", true]]);
    expect(f.sortOrder(f.setSortDir(s, "b", "asc", false))).toEqual([["b", false]]);
    expect(f.sortOrder(f.setSortDir(s, "a", null, true))).toEqual([["b", true]]);
  });

  it("keeps the type of an edited value", async () => {
    const m = await import("../utils/dbMongo");
    expect(m.editedValue("x", " y ")).toEqual({ value: " y " });
    expect(m.editedValue(1.5, "2e3")).toEqual({ value: 2000 });
    expect(m.editedValue(1, "abc")).toEqual({ error: "number" });
    expect(m.editedValue(true, "false")).toEqual({ value: false });
    expect(m.editedValue(true, "maybe")).toEqual({ error: "bool" });
    expect(m.editedValue({ $oid: "a" }, 'ObjectId("65A1B2C3D4E5F60718293A4B")')).toEqual({ value: { $oid: "65a1b2c3d4e5f60718293a4b" } });
    expect(m.editedValue({ $oid: "a" }, "nope")).toEqual({ error: "objectId" });
    expect(m.editedValue({ $date: "x" }, "2026-11-28T10:00:00Z")).toEqual({ value: { $date: "2026-11-28T10:00:00.000Z" } });
    expect(m.editedValue({ $numberLong: "1" }, "9007199254740993")).toEqual({ value: { $numberLong: "9007199254740993" } });
    expect(m.editedValue(null, "5")).toEqual({ value: 5 });
    expect(m.editedValue(undefined, "hello")).toEqual({ value: "hello" });
    const d = { _id: 1, a: { b: 1 }, l: [1, 2] };
    expect(m.setPath(d, "a.b", 2)).toEqual({ _id: 1, a: { b: 2 }, l: [1, 2] });
    expect(m.setPath(d, "l.1", 9)).toEqual({ _id: 1, a: { b: 1 }, l: [1, 9] });
    expect(m.setPath(d, "new.x", true)).toEqual({ ...d, new: { x: true } });
    expect(d.a.b).toBe(1);
  });

  it("describes and creates indexes", async () => {
    const m = await import("../utils/dbMongo");
    expect(m.describeIndexKeys({ ts: -1, device: 1, body: "text" })).toBe("ts ↓, device ↑, body (text)");
    expect(m.numberOf({ $numberLong: "12" })).toBe(12);
    expect(m.indexFlags({ name: "x", key: {}, unique: true, expireAfterSeconds: 60 })).toEqual([{ key: "unique" }, { key: "ttl", value: "60" }]);
    const ok = m.indexCommand({ keys: '{"ts": -1, "device": 1}', name: "", unique: true, sparse: false, ttl: "3600", partial: "" });
    expect("command" in ok && ok.command("c")).toBe('{"createIndexes": "c", "indexes": [{"key": {"ts": -1, "device": 1}, "name": "ts_-1_device_1", "unique": true, "expireAfterSeconds": 3600}]}');
    expect(m.indexCommand({ keys: "[]", name: "", unique: false, sparse: false, ttl: "", partial: "" })).toEqual({ error: "keys" });
    expect(m.indexCommand({ keys: '{"a": 1}', name: "", unique: false, sparse: false, ttl: "x", partial: "" })).toEqual({ error: "ttl" });
    expect(m.indexCommand({ keys: '{"a": 1}', name: "", unique: false, sparse: false, ttl: "", partial: "{" })).toEqual({ error: "partial" });
  });
});

describe("grid columns and search", () => {
  it("keeps a column order when the columns change", () => {
    expect(mergeOrder([], ["a", "b", "c"])).toEqual(["a", "b", "c"]);
    expect(mergeOrder(["c", "a", "b"], ["a", "b", "c"])).toEqual(["c", "a", "b"]);
    // "b" is gone; "d" comes after "c" (the column before it), "x" first.
    expect(mergeOrder(["c", "a", "b"], ["x", "a", "c", "d"])).toEqual(["x", "c", "d", "a"]);
    expect(mergeOrder(["a", "a"], ["a"])).toEqual(["a"]);
  });

  it("moves a column to an insertion point", () => {
    expect(moveItem(["a", "b", "c", "d"], 0, 3)).toEqual(["b", "c", "a", "d"]);
    expect(moveItem(["a", "b", "c", "d"], 3, 0)).toEqual(["d", "a", "b", "c"]);
    expect(moveItem(["a", "b", "c", "d"], 1, 4)).toEqual(["a", "c", "d", "b"]);
    const same = ["a", "b"];
    expect(moveItem(same, 0, 1)).toBe(same);
    expect(moveItem(same, 0, 0)).toBe(same);
  });

  it("finds where a dragged column drops", () => {
    const x = columnOffsets([100, 50, 100]);
    expect(dropIndex(x, 10)).toBe(0);
    expect(dropIndex(x, 60)).toBe(1);
    expect(dropIndex(x, 130)).toBe(2);
    expect(dropIndex(x, 240)).toBe(3);
  });

  it("searches cells in the order shown", () => {
    const rows: (string | number | null)[][] = [
      ["Alice", 30, null],
      ["bob", 31, "alice@x"],
      ["Carol", 300, "c"],
    ];
    const at = (i: number) => rows[i];
    expect(searchCells(3, at, [0, 1, 2], "alice").matches).toEqual([{ row: 0, col: 0 }, { row: 1, col: 2 }]);
    expect(searchCells(3, at, [0, 1, 2], "alice", { caseSensitive: true }).matches).toEqual([{ row: 1, col: 2 }]);
    expect(searchCells(3, at, [0, 1, 2], "30", { wholeCell: true }).matches).toEqual([{ row: 0, col: 1 }]);
    // Shown order [2, 0]: positions are in that order; column 1 isn't searched.
    expect(searchCells(3, at, [2, 0], "c").matches).toEqual([{ row: 0, col: 1 }, { row: 1, col: 0 }, { row: 2, col: 0 }, { row: 2, col: 1 }]);
    expect(searchCells(3, at, [0, 1, 2], "").matches).toEqual([]);
    const capped = searchCells(3, at, [0, 1, 2], "a", {}, 2);
    expect(capped.matches.length).toBe(2);
    expect(capped.capped).toBe(true);
  });

  it("starts at the match nearest the selection", () => {
    const m = [{ row: 0, col: 1 }, { row: 2, col: 0 }, { row: 2, col: 3 }];
    expect(nearestMatch(m, null)).toBe(0);
    expect(nearestMatch(m, { row: 1, col: 0 })).toBe(1);
    expect(nearestMatch(m, { row: 2, col: 1 })).toBe(2);
    expect(nearestMatch(m, { row: 5, col: 0 })).toBe(0);
    expect(nearestMatch([], null)).toBe(-1);
  });

  it("remembers a grid layout per key", () => {
    const store = new Map<string, string>();
    const storage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) };
    expect(loadGridLayout("t1", storage)).toEqual({});
    saveGridLayout("t1", { order: ["b", "a"], hidden: ["c"], widths: { a: 5, b: 200 } }, storage);
    expect(loadGridLayout("t1", storage)).toEqual({ order: ["b", "a"], hidden: ["c"], widths: { a: MIN_COL_SHRINK, b: 200 } });
    saveGridLayout("t1", { frozen: ["b", "d"] }, storage);
    expect(loadGridLayout("t1", storage)).toEqual({ order: undefined, hidden: undefined, widths: {}, frozen: ["b", "d"] });
    saveGridLayout("t1", { hidden: [], widths: {} }, storage);
    expect(loadGridLayout("t1", storage)).toEqual({});
    store.set("nexterm.db.gridLayout", "not json");
    expect(loadGridLayout("t1", storage)).toEqual({});
    // Badly shaped frozen lists are ignored.
    store.set("nexterm.db.gridLayout", JSON.stringify({ t2: { frozen: "a,b" } }));
    expect(loadGridLayout("t2", storage).frozen).toBeUndefined();
  });

  it("shows frozen columns first and keeps hidden columns in place when reordering", () => {
    const name = (s: string) => s;
    expect(frozenFirst(["a", "b", "c", "d"], name, new Set(["c"]))).toEqual(["c", "a", "b", "d"]);
    expect(frozenFirst(["a", "b", "c", "d"], name, new Set(["d", "b"]))).toEqual(["b", "d", "a", "c"]);
    expect(frozenFirst(["a", "b"], name, new Set())).toEqual(["a", "b"]);

    expect(reorderShown(["a", "b", "c", "d"], ["a", "b", "c", "d"], 2, 0)).toEqual(["c", "a", "b", "d"]);
    // "h" is hidden: it keeps its slot in the stored order.
    expect(reorderShown(["a", "h", "b", "c"], ["a", "b", "c"], 0, 3)).toEqual(["b", "h", "c", "a"]);
    // Frozen "c" stays first; the others move among themselves.
    expect(reorderShown(["a", "b", "c", "d"], ["c", "a", "b", "d"], 3, 1)).toEqual(["c", "d", "a", "b"]);
    const ord = ["a", "b", "c"];
    expect(reorderShown(ord, ["a", "b", "c"], 0, 1)).toBe(ord);
    // Dropping a column where it already is changes nothing.
    // A displayed column the stored order doesn't know leaves the order alone.
    expect(reorderShown(ord, ["a", "x"], 0, 2)).toBe(ord);
  });
});
