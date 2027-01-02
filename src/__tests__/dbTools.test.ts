import { describe, expect, it } from "vitest";
import {
  availableTables,
  dependencyOrder,
  diffReport,
  outputName,
  rowKey,
  safeChanges,
  savedConnections,
  schemaScript,
  selectedOps,
  selectRows,
  supportsDbTools,
  tablePairs,
  toggle,
} from "../utils/dbTools";
import type { DataComparison, SchemaComparison } from "../types/dbTools";
import { dbToolResources } from "../i18n.dbTools";
import type { DbConfig, SessionConfig } from "../types/domain";

describe("scope of database tools", () => {
  it("excludes other protocols and nontransactional MySQL variants", () => {
    for (const engine of ["mysql", "postgres", "sqlite", "sqlserver"]) {
      expect(supportsDbTools({ engine, variant: "" })).toBe(true);
    }
    for (const engine of ["mongodb", "redis", "clickhouse"]) {
      expect(supportsDbTools({ engine, variant: "" })).toBe(false);
    }
    for (const variant of ["doris", "starrocks"]) expect(supportsDbTools({ engine: "mysql", variant })).toBe(false);
  });

  it("offers saved sessions of the same engine that are not connected yet", () => {
    const session = (id: string, db: Partial<DbConfig>, rest: Partial<SessionConfig> = {}) =>
      ({ id, label: id, group: "", protocol: "database", host: "h", port: 3306, username: "u", db, ...rest }) as SessionConfig;
    const list = [
      session("b", { engine: "mysql" }, { group: "z" }),
      session("a", { engine: "mysql", variant: "mariadb", database: "shop" }),
      session("open", { engine: "mysql" }),
      session("doris", { engine: "mysql", variant: "doris" }),
      session("pg", { engine: "postgres" }),
      session("ssh", {}, { protocol: "ssh", db: null }),
    ];
    const found = savedConnections(list, "mysql", ["open"]);
    expect(found.map((s) => s.session.id)).toEqual(["a", "b"]);
    expect(found[0].label).toBe("a · MariaDB u@h/shop");
    expect(savedConnections(list, "redis", [])).toEqual([]);
  });

  it("adds target-only tables only to schema comparisons", () => {
    const left = ["people", "items"],
      right = ["items", "old"];
    expect(availableTables("schema", left, right)).toEqual(["people", "items", "old"]);
    for (const tool of ["data", "dictionary", "transfer"] as const) expect(availableTables(tool, left, right)).toEqual(left);
  });

  it("does not propose dropping an object already matched under a different name", () => {
    const names = ["constructor", "items", "__proto__", "legacy"];
    const mapping = new Map([["constructor", "__proto__"]]);
    expect(tablePairs(names, mapping, names.slice(0, 2))).toEqual([
      { name: "constructor", target: "__proto__" },
      { name: "items", target: "items" },
      { name: "legacy", target: "legacy" },
    ]);
  });

  it("keeps explicit names and file extensions separate", () => {
    expect(outputName("a:b/c", "dictionary", "markdown")).toBe("a_b_c-dictionary.md");
    expect(outputName("db", "transfer", "sql")).toBe("db-transfer.sql");
  });
});

const tables: SchemaComparison[] = [
  {
    name: "t",
    target: "t",
    parents: [],
    sourceColumns: ["a"],
    targetColumns: ["b"],
    changes: [
      { kind: "column", name: "a", source: "int", target: null, risk: false, sql: ["ALTER TABLE t ADD a int"] },
      { kind: "column", name: "b", source: null, target: "text", risk: true, sql: ["ALTER TABLE t DROP COLUMN b"] },
      { kind: "primary", name: "pk", source: "a", target: "b", risk: true, sql: [] },
    ],
  },
  {
    name: "t2",
    target: "t2",
    parents: [],
    sourceColumns: [],
    targetColumns: [],
    changes: [{ kind: "table", name: "t2", source: "t2", target: null, risk: false, sql: ["CREATE TABLE t2 (a int)", "CREATE INDEX i ON t2(a)"] }],
  },
];

describe("review before writing", () => {
  it("puts parents first, leaves self references alone and reports cycles before any copy", () => {
    const child = { target: "child", parents: ["parent", "other", "parent"] };
    const parent = { target: "parent", parents: ["parent"] };
    expect(dependencyOrder([child, parent]).order).toEqual([parent, child]);
    expect(dependencyOrder([child, { ...parent, parents: ["child"] }]).cycle).toEqual(["child", "parent"]);
    expect(schemaScript([{ ...tables[0], parents: ["t2"] }, tables[1]], safeChanges(tables), "mysql")).toMatch(/^CREATE TABLE t2/);
  });
  it("only preselects supported, non-destructive changes and preserves order", () => {
    const selected = safeChanges(tables);
    expect([...selected]).toEqual(["0.0", "1.0"]);
    expect(schemaScript(tables, selected, "sqlite")).toBe("ALTER TABLE t ADD a int;\nCREATE TABLE t2 (a int);\nCREATE INDEX i ON t2(a);\n");
    const all = toggle(selected, "0.1");
    expect(schemaScript(tables, all, "sqlserver")).toContain("DROP COLUMN b;\nGO\n");
    expect(schemaScript(tables, selected, "sqlite")).not.toContain("DROP");
    expect(schemaScript(tables, new Set(), "sqlite")).toBe("");
  });

  const data: DataComparison = {
    stamp: "internal",
    columns: ["a", "b", "c"],
    key: ["b", "a"],
    skipped: ["local"],
    equal: 4,
    rows: [
      { op: "insert", source: ["1", "'n'", "NULL"], target: null, changed: [], abbreviated: false, sql: "insert ..." },
      { op: "delete", source: null, target: ["2", "'n'", "val"], changed: [], abbreviated: false, sql: "delete ..." },
      { op: "update", source: ["3", "'n'", "''"], target: ["3", "'n'", "NULL"], changed: [2], abbreviated: false, sql: "update ..." },
    ],
  };
  it("select all cannot implicitly enable deletion, even on the delete page", () => {
    const chosen = selectRows(data, new Set(), [0, 1, 2], true, false);
    expect(selectedOps(data, chosen)).toEqual({ insert: 1, update: 1, delete: 0 });
    expect(selectRows(data, chosen, [1], true, false)).toEqual(chosen);
    expect(selectRows(data, chosen, [1], true, true).size).toBe(3);
    expect(selectRows(data, chosen, [2], false, false)).toEqual(new Set([0]));
    expect(rowKey(data, 1)).toBe("b = 'n', a = 2");
  });
  it("reports differences including NULL/empty and composite keys, without preview stamps or executable SQL", () => {
    const report = JSON.parse(diffReport({ name: "t", target: "u" }, data, "source", "target"));
    expect(report.matchedBy).toEqual(["b", "a"]);
    expect(report.differences[2]).toEqual({
      op: "update",
      source: ["3", "'n'", "''"],
      target: ["3", "'n'", "NULL"],
      changed: ["c"],
      abbreviated: false,
    });
    expect(report.stamp).toBeUndefined();
    expect(report.differences[1].sql).toBeUndefined();
  });
  it("keeps Chinese and English strings and substitution parameters aligned", () => {
    const zh = dbToolResources["zh-CN"].dbTools;
    const en = dbToolResources["en-US"].dbTools;
    expect(Object.keys(zh).sort()).toEqual(Object.keys(en).sort());
    expect(Object.keys(zh.error).sort()).toEqual(Object.keys(en.error).sort());
    const args = (s: string) => (s.match(/\{\{\w+\}\}/g) ?? []).sort();
    for (const [k, v] of Object.entries(zh)) {
      if (typeof v === "string") expect(args(v)).toEqual(args(en[k as Exclude<keyof typeof en, "error">]));
    }
  });
});
