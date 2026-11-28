// The visual filter & sort editor of tables and collections: rules, and the SQL condition /
// ORDER BY or MongoDB filter / sort they stand for.
import type { DbEngine } from "../types/domain";
import type { Cell, ColKind } from "../types/db";
import { cellFullText } from "./dbCell";
import { quoteAlways, quoteString } from "./dbDialect";

export type FilterOp =
  | "="
  | "!="
  | "<"
  | "<="
  | ">"
  | ">="
  | "contains"
  | "notContains"
  | "startsWith"
  | "endsWith"
  | "in"
  | "notIn"
  | "between"
  | "isNull"
  | "notNull";

export const FILTER_OPS: FilterOp[] = ["=", "!=", "<", "<=", ">", ">=", "contains", "notContains", "startsWith", "endsWith", "in", "notIn", "between", "isNull", "notNull"];

/** How a value is written: quoted text, a number, a boolean, a MongoDB ObjectId, or as typed
 *  (a SQL expression such as NOW(), or Extended JSON for MongoDB). */
export type ValueType = "text" | "number" | "bool" | "objectId" | "raw";

export interface FilterRule {
  id: string;
  enabled: boolean;
  /** How it joins the rules before it (AND binds tighter than OR, as in SQL). */
  join: "and" | "or";
  column: string;
  op: FilterOp;
  values: string[];
  type: ValueType;
}

export interface SortRule {
  id: string;
  enabled: boolean;
  column: string;
  desc: boolean;
}

let seq = 0;
export const ruleId = (): string => `r${Date.now().toString(36)}${(seq++).toString(36)}`;

/** How many values an operator takes. */
export function opArity(op: FilterOp): 0 | 1 | 2 | "many" {
  if (op === "isNull" || op === "notNull") return 0;
  if (op === "between") return 2;
  if (op === "in" || op === "notIn") return "many";
  return 1;
}

export function defaultValueType(kind: ColKind | undefined, column: string, mongo: boolean): ValueType {
  if (mongo && column === "_id") return "objectId";
  if (kind === "objectid") return "objectId";
  if (kind === "number") return "number";
  if (kind === "bool") return "bool";
  return "text";
}

export function newFilterRule(column: string, type: ValueType = "text"): FilterRule {
  return { id: ruleId(), enabled: true, join: "and", column, op: "=", values: [], type };
}

export function newSortRule(column: string, desc = false): SortRule {
  return { id: ruleId(), enabled: true, column, desc };
}

/** Values the rule's operator uses (empty ones left out). */
function usedValues(r: FilterRule): string[] {
  const a = opArity(r.op);
  if (a === 0) return [];
  if (a === "many") return r.values.filter((v) => v !== "");
  return r.values.slice(0, a);
}

/** Whether the rule says something (a column, and the values its operator needs). */
export function ruleComplete(r: FilterRule): boolean {
  if (!r.column.trim()) return false;
  const a = opArity(r.op);
  const v = usedValues(r);
  if (a === 0) return true;
  if (a === "many") return v.length > 0;
  if (v.length < a) return false;
  // "= ''" is a real condition; the others need something to compare with.
  return a === 1 && (r.op === "=" || r.op === "!=") && r.type === "text" ? true : v.every((x) => x !== "");
}

export function activeRules(rules: FilterRule[]): FilterRule[] {
  return rules.filter((r) => r.enabled && ruleComplete(r));
}

// ---- SQL ----

const NUMBER = /^[-+]?(\d+(\.\d*)?|\.\d+)([eE][-+]?\d+)?$/;

/** A value as a SQL literal; null when it does not fit the type. */
export function sqlValue(engine: DbEngine, v: string, type: ValueType): string | null {
  switch (type) {
    case "number":
      return NUMBER.test(v.trim()) ? v.trim() : null;
    case "bool": {
      const t = v.trim().toLowerCase();
      const b = ["1", "true", "t", "yes", "y"].includes(t) ? true : ["0", "false", "f", "no", "n"].includes(t) ? false : null;
      if (b === null) return null;
      return engine === "postgres" ? (b ? "TRUE" : "FALSE") : b ? "1" : "0";
    }
    case "raw":
      return v.trim() || null;
    default:
      return quoteString(engine, v);
  }
}

function likeSql(engine: DbEngine, col: string, v: string, mode: "contains" | "startsWith" | "endsWith", not: boolean): string {
  const escaped = v.replace(/[\\%_]/g, (c) => `\\${c}`);
  const pattern = mode === "startsWith" ? `${escaped}%` : mode === "endsWith" ? `%${escaped}` : `%${escaped}%`;
  const target =
    engine === "postgres" ? `CAST(${col} AS TEXT)` : engine === "clickhouse" ? `toString(${col})` : engine === "sqlserver" ? `CAST(${col} AS NVARCHAR(MAX))` : col;
  const like = engine === "postgres" || engine === "clickhouse" ? "ILIKE" : "LIKE";
  return `${target} ${not ? "NOT " : ""}${like} ${quoteString(engine, pattern)} ESCAPE ${quoteString(engine, "\\")}`;
}

/** One rule as SQL; null when it is incomplete or a value does not fit its type. */
export function ruleSql(engine: DbEngine, r: FilterRule): string | null {
  if (!ruleComplete(r)) return null;
  const col = quoteAlways(engine, r.column);
  const v = usedValues(r);
  switch (r.op) {
    case "isNull":
      return `${col} IS NULL`;
    case "notNull":
      return `${col} IS NOT NULL`;
    case "contains":
    case "notContains":
      return likeSql(engine, col, v[0], "contains", r.op === "notContains");
    case "startsWith":
    case "endsWith":
      return likeSql(engine, col, v[0], r.op, false);
    case "in":
    case "notIn": {
      const items = v.map((x) => sqlValue(engine, x, r.type));
      if (items.some((x) => x === null)) return null;
      return `${col} ${r.op === "notIn" ? "NOT IN" : "IN"} (${items.join(", ")})`;
    }
    case "between": {
      const [a, b] = v.map((x) => sqlValue(engine, x, r.type));
      if (a === null || b === null) return null;
      return `(${col} BETWEEN ${a} AND ${b})`;
    }
    default: {
      const x = sqlValue(engine, v[0], r.type);
      if (x === null) return null;
      return `${col} ${r.op === "!=" ? "<>" : r.op} ${x}`;
    }
  }
}

/** The WHERE condition of the enabled rules, AND the free-text condition typed in the bar. */
export function rulesSql(engine: DbEngine, rules: FilterRule[], free = ""): string {
  let expr = "";
  let first = true;
  let hasOr = false;
  for (const r of rules) {
    if (!r.enabled) continue;
    const s = ruleSql(engine, r);
    if (!s) continue;
    if (first) expr = s;
    else {
      expr += r.join === "or" ? ` OR ${s}` : ` AND ${s}`;
      hasOr ||= r.join === "or";
    }
    first = false;
  }
  const w = free.trim();
  if (!w) return expr;
  if (!expr) return w;
  return `${hasOr ? `(${expr})` : expr} AND (${w})`;
}

/** Rules that are enabled but cannot be used (a value does not fit its type). */
export function invalidRules(engine: DbEngine, rules: FilterRule[]): string[] {
  return rules.filter((r) => r.enabled && ruleComplete(r) && !ruleSql(engine, r)).map((r) => r.id);
}

export function sortOrder(sorts: SortRule[]): [string, boolean][] {
  const seen = new Set<string>();
  const out: [string, boolean][] = [];
  for (const s of sorts) {
    if (!s.enabled || !s.column || seen.has(s.column)) continue;
    seen.add(s.column);
    out.push([s.column, s.desc]);
  }
  return out;
}

/** A header click: sort by the column (ascending, then descending, then off); `add` keeps the others. */
export function toggleSort(sorts: SortRule[], column: string, add: boolean): SortRule[] {
  const i = sorts.findIndex((s) => s.enabled && s.column === column);
  const others = add ? sorts.filter((_, j) => j !== i) : [];
  if (i < 0) return [...others, newSortRule(column)];
  if (!sorts[i].desc) {
    const next = { ...sorts[i], desc: true };
    return add ? sorts.map((s, j) => (j === i ? next : s)) : [next];
  }
  return others;
}

// ---- MongoDB ----

function regexEscape(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** A value as Extended JSON; undefined when it does not fit the type. */
export function mongoValue(v: string, type: ValueType): unknown {
  switch (type) {
    case "number": {
      if (!NUMBER.test(v.trim())) return undefined;
      const n = Number(v);
      // Integers beyond 2^53 keep every digit.
      return Number.isSafeInteger(n) || !/^[-+]?\d+$/.test(v.trim()) ? n : { $numberLong: v.trim() };
    }
    case "bool": {
      const t = v.trim().toLowerCase();
      return ["1", "true", "t", "yes"].includes(t) ? true : ["0", "false", "f", "no"].includes(t) ? false : undefined;
    }
    case "objectId":
      return /^[0-9a-f]{24}$/i.test(v.trim()) ? { $oid: v.trim().toLowerCase() } : undefined;
    case "raw":
      try {
        return JSON.parse(v);
      } catch {
        return undefined;
      }
    default:
      return v;
  }
}

/** One rule as a MongoDB condition; null when incomplete or a value does not fit. */
export function ruleMongo(r: FilterRule): Record<string, unknown> | null {
  if (!ruleComplete(r)) return null;
  const f = r.column.trim();
  const v = usedValues(r);
  const one = () => mongoValue(v[0], r.type);
  const regex = (pattern: string) => ({ $regex: pattern, $options: "i" });
  switch (r.op) {
    case "isNull":
      return { [f]: null };
    case "notNull":
      return { [f]: { $ne: null } };
    case "contains":
      return { [f]: regex(regexEscape(v[0])) };
    case "notContains":
      return { [f]: { $not: regex(regexEscape(v[0])) } };
    case "startsWith":
      return { [f]: regex(`^${regexEscape(v[0])}`) };
    case "endsWith":
      return { [f]: regex(`${regexEscape(v[0])}$`) };
    case "in":
    case "notIn": {
      const items = v.map((x) => mongoValue(x, r.type));
      if (items.some((x) => x === undefined)) return null;
      return { [f]: { [r.op === "in" ? "$in" : "$nin"]: items } };
    }
    case "between": {
      const [a, b] = v.map((x) => mongoValue(x, r.type));
      if (a === undefined || b === undefined) return null;
      return { [f]: { $gte: a, $lte: b } };
    }
    default: {
      const x = one();
      if (x === undefined) return null;
      const op = { "=": null, "!=": "$ne", "<": "$lt", "<=": "$lte", ">": "$gt", ">=": "$gte" }[r.op as "=" | "!=" | "<" | "<=" | ">" | ">="];
      return { [f]: op ? { [op]: x } : x };
    }
  }
}

/** The filter document of the enabled rules (AND before OR, as in SQL). */
export function rulesMongo(rules: FilterRule[]): Record<string, unknown> {
  const groups: Record<string, unknown>[][] = [];
  for (const r of rules) {
    if (!r.enabled) continue;
    const c = ruleMongo(r);
    if (!c) continue;
    if (!groups.length || r.join === "or") groups.push([c]);
    else groups[groups.length - 1].push(c);
  }
  const and = (g: Record<string, unknown>[]) => (g.length === 1 ? g[0] : { $and: g });
  if (!groups.length) return {};
  return groups.length === 1 ? and(groups[0]) : { $or: groups.map(and) };
}

export function invalidMongoRules(rules: FilterRule[]): string[] {
  return rules.filter((r) => r.enabled && ruleComplete(r) && !ruleMongo(r)).map((r) => r.id);
}

export function sortMongo(sorts: SortRule[]): Record<string, 1 | -1> {
  return Object.fromEntries(sortOrder(sorts).map(([c, desc]) => [c, desc ? -1 : 1]));
}

// ---- suggestions ----

export interface Suggestion {
  /** Shown in the list. */
  label: string;
  /** The value as the rule stores it. */
  value: string;
  type: ValueType;
}

/** A SQL cell offered as a value (NULL is not: use "is NULL"). */
export function sqlSuggestion(cell: Cell, type: ValueType): Suggestion | null {
  if (cell === null) return null;
  const text = cellFullText(cell);
  return { label: text, value: text, type };
}

/** A MongoDB value (Extended JSON) offered as a value, with the type that writes it back. */
export function mongoSuggestion(v: unknown): Suggestion | null {
  if (v === null || v === undefined) return null;
  if (typeof v === "string") return { label: v, value: v, type: "text" };
  if (typeof v === "number") return { label: String(v), value: String(v), type: "number" };
  if (typeof v === "boolean") return { label: String(v), value: String(v), type: "bool" };
  const o = v as Record<string, unknown>;
  if (typeof o.$oid === "string") return { label: o.$oid, value: o.$oid, type: "objectId" };
  if (typeof o.$numberLong === "string") return { label: o.$numberLong, value: o.$numberLong, type: "number" };
  const json = JSON.stringify(v);
  const date = o.$date;
  const label = typeof date === "string" ? date : typeof date === "object" && date ? JSON.stringify(date) : json;
  return { label, value: json, type: "raw" };
}

/** Values picked from suggestions, as one type (mixed types are written as Extended JSON). */
export function pickedValues(picked: Suggestion[]): { type: ValueType; values: string[] } | null {
  if (!picked.length) return null;
  const type = picked[0].type;
  if (picked.every((p) => p.type === type)) return { type, values: picked.map((p) => p.value) };
  return {
    type: "raw",
    values: picked.map((p) => (p.type === "raw" ? p.value : JSON.stringify(mongoValue(p.value, p.type)))),
  };
}

/** Short text of a rule's values for its value button. */
export function valuesLabel(r: FilterRule): string {
  const v = usedValues(r);
  const a = opArity(r.op);
  if (a === 0) return "";
  if (a === 2) return v.length === 2 ? `${v[0]} ~ ${v[1]}` : "";
  if (a === "many") return v.length > 2 ? `${v.slice(0, 2).join(", ")} +${v.length - 2}` : v.join(", ");
  return v[0] ?? "";
}
