import { describe, expect, it } from "vitest";
import { dbFallbackLabel, dbSessionFromUrl, dbTargetSummary, parseDbUrl, redactUri } from "../utils/dbSession";
import { cellCopyText, cellText, parseEditInput, sameCell } from "../utils/dbCell";
import { autoWidths, columnOffsets, moveFocus, selectionTsv, visibleRange, ROW_HEIGHT } from "../utils/dbGrid";
import { addInsert, editCount, emptyEdits, setCell, setInsertCell, shownCell, toRowEdits, toggleDelete } from "../utils/dbEdits";
import { filterHistory, loadHistory, pushHistory, saveHistory } from "../utils/dbHistory";
import { completionSchema, formatterLanguage, quoteIdent, quoteString } from "../utils/dbDialect";
import { combineFilters, filterSql } from "../utils/dbFilter";
import { formatReply, keyTree, quoteArg, ttlText } from "../utils/redisKeys";
import { isTerminalSession } from "../types/domain";
import type { DbColumn } from "../types/db";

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

  it("turns column filters into SQL", () => {
    expect(filterSql("mysql", { column: "age", op: ">", value: "30" }, true)).toBe("`age` > 30");
    expect(filterSql("mysql", { column: "name", op: "=", value: "1 or 1=1" }, false)).toBe("`name` = '1 or 1=1'");
    expect(filterSql("postgres", { column: "name", op: "contains", value: "50%_" })).toBe(`CAST("name" AS TEXT) ILIKE '%50\\%\\_%' ESCAPE '\\'`);
    expect(filterSql("sqlserver", { column: "x", op: "isNull", value: "" })).toBe("[x] IS NULL");
    expect(filterSql("sqlite", { column: "id", op: "in", value: "1, 2,x" }, true)).toBe(`"id" IN (1, 2, 'x')`);
    expect(filterSql("sqlite", { column: "id", op: ">", value: "" })).toBeNull();
    expect(combineFilters("sqlite", [{ column: "id", op: ">", value: "1" }], "a = 1 or b = 2", new Set(["id"]))).toBe(`"id" > 1 AND (a = 1 or b = 2)`);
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
