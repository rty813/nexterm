// The table designer's draft (components/DbStructure.tsx): what the user edits, and what is sent
// to the backend, which works out the statements (src-tauri/src/db/tools/design.rs).
import type { DesignPart, DesignWanted, TableDesign } from "../types/db";
import type { DbEngine } from "../types/domain";
import { quoteString } from "./dbDialect";

export interface DraftColumn {
  id: string;
  /** Its name in the database; none for a new column. */
  orig?: string;
  name: string;
  type: string;
  nullable: boolean;
  /** SQL text; empty: no default. */
  default: string;
  auto: boolean;
  comment: string;
  generated: boolean;
  /** Dropped when saved (new columns are simply taken out). */
  removed?: boolean;
}

/** Index parts refer to columns by id, so renaming a column needs nothing else. */
export interface DraftPart {
  column: string;
  length?: number;
  desc: boolean;
}

export interface DraftIndex {
  id: string;
  orig?: string;
  name: string;
  unique: boolean;
  parts: DraftPart[];
  fixed: boolean;
  locked: boolean;
  /** A UNIQUE constraint: its columns cannot be descending. */
  constraint: boolean;
  definition: string;
  removed?: boolean;
}

export interface Draft {
  /** The table's name in the database. */
  orig: string;
  name: string;
  comment: string;
  columns: DraftColumn[];
  primary: string[];
  indexes: DraftIndex[];
}

/** What the designer can change on an engine. */
export interface DesignCaps {
  comments: boolean;
  /** Columns can be put anywhere, not only at the end. */
  order: boolean;
  /** New columns can count up by themselves. */
  auto: boolean;
  /** ... existing ones too. */
  autoExisting: boolean;
  /** Index parts take a prefix length. */
  prefix: boolean;
}

export function designCaps(engine: DbEngine): DesignCaps {
  const mysql = engine === "mysql";
  return { comments: engine !== "sqlite", order: mysql, auto: engine !== "sqlite", autoExisting: mysql, prefix: mysql };
}

let seq = 0;
const newId = (kind: string) => `${kind}${++seq}`;

export function draftOf(d: TableDesign): Draft {
  const columns = d.columns.map((c): DraftColumn => ({ ...c, id: `c:${c.name}`, orig: c.name, default: c.default ?? "" }));
  return {
    orig: d.name,
    name: d.name,
    comment: d.comment,
    columns,
    primary: d.primary.map((n) => `c:${n}`),
    indexes: d.indexes.map((i) => ({
      ...i,
      id: `i:${i.name}`,
      orig: i.name,
      parts: i.parts.map((p) => ({ column: `c:${p.name}`, length: p.length, desc: p.desc })),
    })),
  };
}

export const liveColumns = (d: Draft) => d.columns.filter((c) => !c.removed);

function freeName(base: string, taken: string[]): string {
  const used = new Set(taken.map((n) => n.toLowerCase()));
  if (!used.has(base)) return base;
  for (let i = 2; ; i++) if (!used.has(`${base}_${i}`)) return `${base}_${i}`;
}

export function addColumn(d: Draft, engine: DbEngine): Draft {
  const type = engine === "postgres" ? "text" : engine === "sqlite" ? "TEXT" : engine === "sqlserver" ? "nvarchar(255)" : "varchar(255)";
  const name = freeName("new_column", d.columns.map((c) => c.name));
  const col: DraftColumn = { id: newId("n"), name, type, nullable: true, default: "", auto: false, comment: "", generated: false };
  return { ...d, columns: [...d.columns, col] };
}

export function patchColumn(d: Draft, id: string, patch: Partial<DraftColumn>): Draft {
  return { ...d, columns: d.columns.map((c) => (c.id === id ? { ...c, ...patch } : c)) };
}

/** Drops a column, or takes back dropping it. */
export function toggleColumn(d: Draft, id: string): Draft {
  const col = d.columns.find((c) => c.id === id);
  if (!col) return d;
  if (col.orig !== undefined) return patchColumn(d, id, { removed: !col.removed });
  return {
    ...d,
    columns: d.columns.filter((c) => c.id !== id),
    primary: d.primary.filter((p) => p !== id),
    indexes: d.indexes.map((i) => ({ ...i, parts: i.parts.filter((p) => p.column !== id) })),
  };
}

export function moveColumn(d: Draft, id: string, by: -1 | 1): Draft {
  const from = d.columns.findIndex((c) => c.id === id);
  const to = from + by;
  if (from < 0 || to < 0 || to >= d.columns.length) return d;
  const columns = [...d.columns];
  [columns[from], columns[to]] = [columns[to], columns[from]];
  return { ...d, columns };
}

/** The key's columns are in the order they were chosen. */
export function togglePrimary(d: Draft, id: string): Draft {
  return { ...d, primary: d.primary.includes(id) ? d.primary.filter((p) => p !== id) : [...d.primary, id] };
}

export function addIndex(d: Draft, table: string): Draft {
  const name = freeName(`idx_${table}`.toLowerCase(), d.indexes.map((i) => i.name));
  return { ...d, indexes: [...d.indexes, { id: newId("x"), name, unique: false, parts: [], fixed: false, locked: false, constraint: false, definition: "" }] };
}

export function patchIndex(d: Draft, id: string, patch: Partial<DraftIndex>): Draft {
  return { ...d, indexes: d.indexes.map((i) => (i.id === id ? { ...i, ...patch } : i)) };
}

export function toggleIndex(d: Draft, id: string): Draft {
  const ix = d.indexes.find((i) => i.id === id);
  if (!ix) return d;
  return ix.orig !== undefined ? patchIndex(d, id, { removed: !ix.removed }) : { ...d, indexes: d.indexes.filter((i) => i.id !== id) };
}

/** Parts whose column stays. */
export function liveParts(d: Draft, ix: DraftIndex): DraftPart[] {
  const live = new Set(liveColumns(d).map((c) => c.id));
  return ix.parts.filter((p) => live.has(p.column));
}

/** An index goes when the user drops it, or with the last of its columns. */
export function indexGone(d: Draft, ix: DraftIndex): boolean {
  if (ix.removed) return true;
  if (ix.locked) return d.columns.some((c) => c.removed && lockedOn(ix, c.orig ?? ""));
  return ix.orig !== undefined && !ix.fixed && ix.parts.length > 0 && liveParts(d, ix).length === 0;
}

/** SQLite's UNIQUE constraints come without parts: their columns are in the definition. */
function lockedOn(ix: DraftIndex, column: string): boolean {
  return ix.definition.includes(`"${column.replace(/"/g, '""')}"`);
}

/** Spaces around a typed name are slips; those of an existing name belong to it. */
const nameOf = (x: { orig?: string; name: string }) => (x.name === x.orig ? x.name : x.name.trim());

export function wantedOf(d: Draft): DesignWanted {
  const cols = liveColumns(d);
  const names = new Map(cols.map((c) => [c.id, nameOf(c)]));
  return {
    name: nameOf(d),
    comment: d.comment,
    columns: cols.map((c) => ({
      orig: c.orig,
      name: nameOf(c),
      type: c.type.trim(),
      // The backend makes key columns NOT NULL where the engine does; SQLite allows NULL in them.
      nullable: c.nullable,
      default: c.default.trim() || undefined,
      auto: c.auto,
      comment: c.comment,
    })),
    primary: d.primary.flatMap((id) => names.get(id) ?? []),
    indexes: d.indexes
      .filter((i) => !indexGone(d, i))
      .map((i) => ({
        orig: i.orig,
        name: nameOf(i),
        unique: i.unique,
        parts: liveParts(d, i).map((p): DesignPart => ({ name: names.get(p.column)!, length: p.length, desc: p.desc })),
      })),
  };
}

const COLUMN_FIELDS = ["name", "type", "nullable", "default", "auto", "comment"] as const;
export type ColumnField = (typeof COLUMN_FIELDS)[number];

/** The fields of a column that differ from the database (all of a new column's are new). */
export function changedFields(base: Draft, c: DraftColumn): Set<ColumnField> {
  const old = base.columns.find((x) => x.id === c.id);
  return new Set(old ? COLUMN_FIELDS.filter((f) => old[f] !== c[f]) : []);
}

function indexChanged(base: Draft, ix: DraftIndex): boolean {
  const old = base.indexes.find((x) => x.id === ix.id);
  return !old || old.name !== ix.name || old.unique !== ix.unique || JSON.stringify(old.parts) !== JSON.stringify(ix.parts);
}

/** How many things saving would change. */
export function changeCount(base: Draft, d: Draft): number {
  const order = (x: Draft) => x.columns.filter((c) => c.orig !== undefined).map((c) => c.id).join();
  return (
    Number(base.name !== d.name) +
    Number(base.comment !== d.comment) +
    Number(base.primary.join() !== d.primary.join()) +
    Number(order(base) !== order(d)) +
    d.columns.filter((c) => c.removed || c.orig === undefined || changedFields(base, c).size > 0).length +
    d.indexes.filter((i) => i.removed || i.orig === undefined || indexChanged(base, i)).length
  );
}

/** What has to be fixed before saving: a key of `db.design.error` and the name it is about. */
export function draftProblem(d: Draft, engine: DbEngine): { key: string; name: string } | null {
  const w = wantedOf(d);
  const same = (n: string) => (engine === "postgres" ? n : n.toLowerCase());
  const duplicate = (names: string[]) => names.find((n, i) => names.findIndex((x) => same(x) === same(n)) !== i);
  if (!w.columns.length) return { key: "noColumns", name: "" };
  if (!w.name || w.columns.some((c) => !c.name) || w.indexes.some((i) => !i.name)) return { key: "name", name: "" };
  const col = duplicate(w.columns.map((c) => c.name));
  if (col !== undefined) return { key: "duplicateColumn", name: col };
  const untyped = w.columns.find((c) => !c.type && engine !== "sqlite");
  if (untyped) return { key: "type", name: untyped.name };
  const ix = duplicate(w.indexes.map((i) => i.name));
  if (ix !== undefined) return { key: "duplicateIndex", name: ix };
  const live = d.indexes.filter((i) => !indexGone(d, i));
  const empty = live.find((i) => !i.fixed && liveParts(d, i).length === 0);
  if (empty) return { key: "indexColumns", name: empty.name };
  const order = live.find((i) => i.constraint && i.unique && liveParts(d, i).some((p) => p.desc));
  if (order) return { key: "constraintOrder", name: order.name };
  if (engine === "postgres") {
    // The server would cut them (NAMEDATALEN); a Chinese character takes three bytes.
    const typed = [{ orig: d.orig, name: w.name }, ...w.columns, ...w.indexes].filter((x) => x.name !== x.orig);
    const long = typed.find((x) => new TextEncoder().encode(x.name).length > 63);
    if (long) return { key: "tooLong", name: long.name };
  }
  return null;
}

/** Existing columns whose data goes or is converted, for the warning before saving. */
export function riskyColumns(base: Draft, d: Draft): { dropped: string[]; retyped: string[] } {
  const old = d.columns.filter((c) => c.orig !== undefined);
  return {
    dropped: old.filter((c) => c.removed).map((c) => c.orig!),
    retyped: old.filter((c) => !c.removed && changedFields(base, c).has("type")).map((c) => c.orig!),
  };
}

const QUOTED_TYPE = /char|text|enum|\bset\b|clob|string|date|time|year|json|uuid|uniqueidentifier|inet|name/i;
const VALUE_WORD = /^(null|session_user)$|^(current_\w+|localtime(stamp)?|on\s+update)\b/i;
/** One string literal and nothing else (`'it''s'`, `N'x'`, `b'0'`). */
const LITERAL = /^(n|e|b|x|_\w+)?'([^'\\]|''|\\.)*'$/i;

/**
 * A default as SQL. Plain words typed for a text or date column get their quotes (`abc` → `'abc'`),
 * and expressions the parentheses MySQL and SQLite want. A default cannot name columns, so words
 * without any quote, bracket or operator of SQL are meant as text; everything else stays as typed.
 */
export function tidyDefault(engine: DbEngine, type: string, raw: string): string {
  const s = raw.trim();
  if (!s || VALUE_WORD.test(s) || s.startsWith("(") || LITERAL.test(s) || /^[-+]?\d+(\.\d+)?$/.test(s)) return s;
  if (s.includes("(")) {
    const wrap = engine === "sqlite" || (engine === "mysql" && !/^(now|localtime|localtimestamp)\(\d*\)(\s+on\s+update\b.*)?$/i.test(s));
    return wrap ? `(${s})` : s;
  }
  if (/['"`)[\]\\]|\|\||::/.test(s)) return s;
  return QUOTED_TYPE.test(type) ? quoteString(engine, s) : s;
}

const TYPES: Partial<Record<DbEngine, string[]>> = {
  mysql: ["int", "int unsigned", "bigint", "bigint unsigned", "smallint", "tinyint", "tinyint(1)", "decimal(10,2)", "float", "double", "varchar(255)", "char(36)", "text", "mediumtext", "longtext", "date", "datetime", "timestamp", "time", "year", "json", "enum('a','b')", "varbinary(255)", "blob", "longblob", "bit(1)"],
  postgres: ["integer", "bigint", "smallint", "numeric(10,2)", "real", "double precision", "boolean", "text", "character varying(255)", "character(36)", "date", "timestamp without time zone", "timestamp with time zone", "time without time zone", "interval", "uuid", "json", "jsonb", "bytea", "inet", "text[]"],
  sqlserver: ["int", "bigint", "smallint", "tinyint", "bit", "decimal(10,2)", "money", "float", "real", "nvarchar(255)", "nvarchar(max)", "varchar(255)", "varchar(max)", "nchar(10)", "char(10)", "date", "datetime2(7)", "datetime", "datetimeoffset(7)", "time(7)", "uniqueidentifier", "varbinary(max)", "xml"],
  sqlite: ["INTEGER", "TEXT", "REAL", "NUMERIC", "BLOB", "VARCHAR(255)", "BOOLEAN", "DATE", "DATETIME"],
};

/** Offered while typing a type; any type of the server can be typed. */
export function typeSuggestions(engine: DbEngine): string[] {
  return TYPES[engine] ?? [];
}

export function defaultSuggestions(engine: DbEngine): string[] {
  const now = engine === "sqlserver" ? ["getdate()", "newid()"] : ["CURRENT_TIMESTAMP"];
  if (engine === "mysql") now.push("CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP");
  if (engine === "postgres") now.push("gen_random_uuid()", "true", "false");
  return ["''", "0", ...now];
}
