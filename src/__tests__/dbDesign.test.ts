import { describe, expect, it } from "vitest";
import type { TableDesign } from "../types/db";
import {
  addColumn,
  addIndex,
  changeCount,
  changedFields,
  draftOf,
  draftProblem,
  indexGone,
  liveParts,
  moveColumn,
  patchColumn,
  patchIndex,
  riskyColumns,
  tidyDefault,
  toggleColumn,
  toggleIndex,
  togglePrimary,
  wantedOf,
} from "../utils/dbDesign";
import { dbDesignResources } from "../i18n.dbDesign";

const col = (name: string, type = "varchar(255)", extra = {}) => ({ name, type, nullable: true, default: null, auto: false, comment: "", generated: false, ...extra });
const design: TableDesign = {
  stamp: "s",
  name: "users",
  comment: "",
  columns: [col("id", "int unsigned", { nullable: false, auto: true }), col("name", "varchar(255)", { default: "'a'" }), col("phone")],
  primary: ["id"],
  primaryLocked: false,
  indexes: [
    { name: "ix_phone", unique: false, parts: [{ name: "phone", desc: false }], fixed: false, locked: false, constraint: false, definition: "(`phone`)" },
    { name: "ft", unique: false, parts: [], fixed: true, locked: false, constraint: false, definition: "FULLTEXT (`name`)" },
  ],
};
const base = draftOf(design);

describe("table designer draft", () => {
  it("sends an untouched table back as it was", () => {
    expect(changeCount(base, base)).toBe(0);
    const w = wantedOf(base);
    expect(w.columns.map((c) => [c.orig, c.name, c.default])).toEqual([["id", "id", undefined], ["name", "name", "'a'"], ["phone", "phone", undefined]]);
    expect(w.primary).toEqual(["id"]);
    expect(w.indexes[0]).toEqual({ orig: "ix_phone", name: "ix_phone", unique: false, parts: [{ name: "phone", length: undefined, desc: false }] });
  });

  it("does not turn SQLite's nullable key columns into NOT NULL", () => {
    // `id INTEGER PRIMARY KEY` reads as nullable: sending anything else would rebuild the table.
    const lite = { ...design, columns: [col("id", "INTEGER"), col("name", "TEXT")], indexes: [] };
    expect(wantedOf(draftOf(lite)).columns.map((c) => c.nullable)).toEqual([true, true]);
  });

  it("keeps the spaces of existing names and drops those of typed ones", () => {
    const odd = draftOf({ ...design, name: " t ", columns: [col(" code ")], primary: [" code "], indexes: [{ ...design.indexes[0], name: " ix ", parts: [{ name: " code ", desc: false }] }] });
    const w = wantedOf(odd);
    expect([w.name, w.columns[0].name, w.primary[0], w.indexes[0].name, w.indexes[0].parts[0].name]).toEqual([" t ", " code ", " code ", " ix ", " code "]);
    const typed = wantedOf(patchIndex(patchColumn({ ...odd, name: " t2 " }, "c: code ", { name: " code2 " }), "i: ix ", { name: " ix2 " }));
    expect([typed.name, typed.columns[0].name, typed.primary[0], typed.indexes[0].name]).toEqual(["t2", "code2", "code2", "ix2"]);
  });

  it("lets keys and indexes follow a renamed column", () => {
    let d = patchColumn(base, "c:phone", { name: " mobile " });
    d = patchColumn(d, "c:id", { name: "uid" });
    expect(changeCount(base, d)).toBe(2);
    expect([...changedFields(base, d.columns[2])]).toEqual(["name"]);
    const w = wantedOf(d);
    expect(w.columns[2]).toMatchObject({ orig: "phone", name: "mobile" });
    expect(w.primary).toEqual(["uid"]);
    expect(w.indexes[0].parts[0].name).toBe("mobile");
  });

  it("drops an index with its last column and restores both", () => {
    const d = toggleColumn(base, "c:phone");
    expect(indexGone(d, d.indexes[0])).toBe(true);
    expect(wantedOf(d).indexes.map((i) => i.name)).toEqual(["ft"]);
    expect(riskyColumns(base, d)).toEqual({ dropped: ["phone"], retyped: [] });
    expect(changeCount(base, d)).toBe(1);
    expect(toggleColumn(d, "c:phone")).toEqual({ ...base, columns: base.columns.map((c, i) => (i === 2 ? { ...c, removed: false } : c)) });
    expect(changeCount(base, toggleColumn(d, "c:phone"))).toBe(0);
  });

  it("only loses a UNIQUE constraint of SQLite together with its column", () => {
    const lite = draftOf({ ...design, indexes: [{ name: "auto_1", unique: true, parts: [], fixed: true, locked: true, constraint: true, definition: '("phone")' }] });
    expect(wantedOf(toggleColumn(lite, "c:name")).indexes).toHaveLength(1);
    expect(wantedOf(toggleColumn(lite, "c:phone")).indexes).toHaveLength(0);
  });

  it("adds, moves and removes columns and indexes", () => {
    let d = addColumn(addColumn(base, "mysql"), "mysql");
    expect(d.columns.slice(3).map((c) => c.name)).toEqual(["new_column", "new_column_2"]);
    const [a, b] = d.columns.slice(3).map((c) => c.id);
    d = togglePrimary(moveColumn(d, a, -1), a);
    d = addIndex(d, "users");
    const ix = d.indexes[2];
    expect(draftProblem(d, "mysql")).toEqual({ key: "indexColumns", name: "idx_users" });
    d = patchIndex(d, ix.id, { parts: [{ column: a, desc: true, length: 5 }] });
    expect(draftProblem(d, "mysql")).toBeNull();
    let w = wantedOf(d);
    expect(w.columns.map((c) => c.name)).toEqual(["id", "name", "new_column", "phone", "new_column_2"]);
    expect(w.primary).toEqual(["id", "new_column"]);
    expect(w.indexes[2]).toEqual({ orig: undefined, name: "idx_users", unique: false, parts: [{ name: "new_column", length: 5, desc: true }] });
    // A new column that is taken out leaves nothing behind.
    d = toggleIndex(toggleColumn(toggleColumn(d, a), b), ix.id);
    w = wantedOf(d);
    expect(w).toEqual(wantedOf(base));
    expect(changeCount(base, d)).toBe(0);
    expect(liveParts(d, d.indexes[0])).toHaveLength(1);
    // Moving an existing column is a change by itself.
    expect(changeCount(base, moveColumn(base, "c:phone", -1))).toBe(1);
    expect(moveColumn(base, "c:id", -1)).toBe(base);
  });

  it("finds what cannot be saved", () => {
    expect(draftProblem(patchColumn(base, "c:name", { name: "ID" }), "mysql")).toEqual({ key: "duplicateColumn", name: "ID" });
    expect(draftProblem(patchColumn(base, "c:name", { name: "ID" }), "postgres")).toBeNull();
    expect(draftProblem(patchColumn(base, "c:name", { name: " " }), "mysql")?.key).toBe("name");
    expect(draftProblem(patchColumn(base, "c:name", { type: "" }), "mysql")?.key).toBe("type");
    expect(draftProblem(patchColumn(base, "c:name", { type: "" }), "sqlite")).toBeNull();
    expect(draftProblem(patchIndex(base, "i:ft", { name: "IX_PHONE" }), "mysql")?.key).toBe("duplicateIndex");
    expect(draftProblem(["c:id", "c:name", "c:phone"].reduce(toggleColumn, base), "mysql")?.key).toBe("noColumns");
    // PostgreSQL would cut a name of more than 63 bytes, and turn a descending constraint into an index.
    const long = "客户订单明细历史记录归档数据统计汇总分析报表";
    expect(draftProblem({ ...base, name: long }, "postgres")).toEqual({ key: "tooLong", name: long });
    expect(draftProblem({ ...base, name: long.slice(0, 21) }, "postgres")).toBeNull();
    expect(draftProblem({ ...base, name: long }, "mysql")).toBeNull();
    const uq = draftOf({ ...design, indexes: [{ ...design.indexes[0], unique: true, constraint: true }] });
    const desc = patchIndex(uq, "i:ix_phone", { parts: [{ column: "c:phone", desc: true }] });
    expect(draftProblem(desc, "postgres")?.key).toBe("constraintOrder");
    expect(draftProblem(patchIndex(desc, "i:ix_phone", { unique: false }), "postgres")).toBeNull();
    // The old name of a dropped column is free.
    expect(draftProblem(patchColumn(toggleColumn(base, "c:phone"), "c:name", { name: "phone" }), "mysql")).toBeNull();
  });
});

describe("defaults typed by hand", () => {
  it("quotes words for text and dates, and leaves SQL alone", () => {
    const my = (type: string, s: string) => tidyDefault("mysql", type, s);
    expect(my("varchar(20)", " abc ")).toBe("'abc'");
    expect(my("varchar(255)", "https://a.b/c d")).toBe("'https://a.b/c d'");
    // Quotes, brackets and operators: SQL, or a mistake the server points out.
    for (const s of ["it's", "'a' || 'b'", "ARRAY['a']"]) expect(tidyDefault("postgres", "text", s)).toBe(s);
    expect(tidyDefault("postgres", "text", "lower('ABC') || 'x'")).toBe("lower('ABC') || 'x'");
    expect(my("varchar(20)", "concat('a', 'b')")).toBe("(concat('a', 'b'))");
    expect(tidyDefault("sqlite", "TEXT", "lower('ABC') || 'x'")).toBe("(lower('ABC') || 'x')");
    expect(my("datetime", "now() ON UPDATE now()")).toBe("now() ON UPDATE now()");
    expect(my("enum('a','b')", "a")).toBe("'a'");
    expect(my("date", "2024-01-01")).toBe("'2024-01-01'");
    expect(my("varchar(20)", "user")).toBe("'user'");
    for (const s of ["", "''", "'x'", "b'0'", "0", "-1.5", "NULL", "CURRENT_TIMESTAMP", "CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3)", "now()", "(uuid())"]) expect(my("varchar(20)", s)).toBe(s);
    expect(my("char(36)", "uuid()")).toBe("(uuid())");
    expect(my("int", "abc")).toBe("abc");
    expect(tidyDefault("sqlite", "TEXT", "datetime('now')")).toBe("(datetime('now'))");
    expect(tidyDefault("postgres", "uuid", "gen_random_uuid()")).toBe("gen_random_uuid()");
    expect(tidyDefault("postgres", "boolean", "true")).toBe("true");
    expect(tidyDefault("postgres", "jsonb", "'{}'::jsonb")).toBe("'{}'::jsonb");
    expect(tidyDefault("sqlserver", "nvarchar(9)", "中")).toBe("N'中'");
  });
});

it("has the same strings in both languages", () => {
  const keys = (o: object, at = ""): string[] => Object.entries(o).flatMap(([k, v]) => (typeof v === "object" ? keys(v, `${at}${k}.`) : [`${at}${k}`]));
  expect(keys(dbDesignResources["en-US"])).toEqual(keys(dbDesignResources["zh-CN"]));
});
