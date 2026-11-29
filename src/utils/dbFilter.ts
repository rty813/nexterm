// The visual filter & sort editor of tables and collections: rules, and the SQL condition /
// ORDER BY or MongoDB filter / sort they stand for.
import type { DbEngine } from "../types/domain";
import type { Cell, ColKind } from "../types/db";
import { cellFullText, commonKind, extJsonKind } from "./dbCell";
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
export type ValueType = "text" | "number" | "bool" | "time" | "objectId" | "raw";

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

/** Conditions in parentheses. */
export interface FilterGroup {
  id: string;
  enabled: boolean;
  /** How it joins the nodes before it. */
  join: "and" | "or";
  children: FilterNode[];
}

export type FilterNode = FilterRule | FilterGroup;

export const isGroup = (n: FilterNode): n is FilterGroup => "children" in n;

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
  if (kind === "time") return "time";
  return "text";
}

export function newFilterRule(column: string, type: ValueType = "text"): FilterRule {
  return { id: ruleId(), enabled: true, join: "and", column, op: "=", values: [], type };
}

export function newFilterGroup(children: FilterNode[], join: "and" | "or" = "and"): FilterGroup {
  return { id: ruleId(), enabled: true, join, children };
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

/** The rules of enabled nodes (a rule in a switched-off group is off too). */
function enabledRules(nodes: FilterNode[]): FilterRule[] {
  return nodes.flatMap((n) => (!n.enabled ? [] : isGroup(n) ? enabledRules(n.children) : [n]));
}

/** Rules in use: enabled (with every group around them) and complete. */
export function activeRules(nodes: FilterNode[]): FilterRule[] {
  return enabledRules(nodes).filter(ruleComplete);
}

// ---- editing the tree ----

function mapNodes(nodes: FilterNode[], f: (n: FilterNode) => FilterNode[]): FilterNode[] {
  return nodes.flatMap((n) => f(n).map((m) => (m === n && isGroup(m) ? { ...m, children: mapNodes(m.children, f) } : m)));
}

export function updateNode(nodes: FilterNode[], id: string, patch: Partial<FilterRule> | Partial<FilterGroup>): FilterNode[] {
  return mapNodes(nodes, (n) => (n.id === id ? [{ ...n, ...patch } as FilterNode] : [n]));
}

/** Removes a node; a group left empty goes too. */
export function removeNode(nodes: FilterNode[], id: string): FilterNode[] {
  const prune = (list: FilterNode[]): FilterNode[] =>
    list.flatMap((n): FilterNode[] => {
      if (!isGroup(n)) return [n];
      const children = prune(n.children);
      return children.length ? [{ ...n, children }] : [];
    });
  return prune(mapNodes(nodes, (n) => (n.id === id ? [] : [n])));
}

/** `node` right after the node `id`, in the same parentheses. */
export function insertAfter(nodes: FilterNode[], id: string, node: FilterNode): FilterNode[] {
  return mapNodes(nodes, (n) => (n.id === id ? [n, node] : [n]));
}

/** `node` at the end of the group `id` (null: of the top level). */
export function appendTo(nodes: FilterNode[], id: string | null, node: FilterNode): FilterNode[] {
  if (id === null) return [...nodes, node];
  return mapNodes(nodes, (n) => (n.id === id && isGroup(n) ? [{ ...n, children: [...n.children, node] }] : [n]));
}

/** Puts the node in parentheses (a group holding just it). */
export function wrapNode(nodes: FilterNode[], id: string): FilterNode[] {
  return mapNodes(nodes, (n) => (n.id === id ? [newFilterGroup([{ ...n, join: "and" }], n.join)] : [n]));
}

/** Takes the parentheses away: the nodes of the group take its place. */
export function unwrapGroup(nodes: FilterNode[], id: string): FilterNode[] {
  return mapNodes(nodes, (n) => (n.id === id && isGroup(n) ? n.children.map((c, i) => (i === 0 ? { ...c, join: n.join } : c)) : [n]));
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
    case "time":
      // As written: the database reads it in its own time zone and format.
      return v.trim() ? quoteString(engine, v.trim()) : null;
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

/** Enabled nodes joined (AND binds tighter than OR); a group of several terms in parentheses. */
function nodesSql(engine: DbEngine, nodes: FilterNode[]): { expr: string; terms: number; hasOr: boolean } {
  let expr = "";
  let terms = 0;
  let hasOr = false;
  for (const n of nodes) {
    if (!n.enabled) continue;
    let s: string | null;
    if (isGroup(n)) {
      const inner = nodesSql(engine, n.children);
      s = inner.terms === 0 ? null : inner.terms > 1 ? `(${inner.expr})` : inner.expr;
    } else s = ruleSql(engine, n);
    if (!s) continue;
    if (terms === 0) expr = s;
    else {
      expr += n.join === "or" ? ` OR ${s}` : ` AND ${s}`;
      hasOr ||= n.join === "or";
    }
    terms++;
  }
  return { expr, terms, hasOr };
}

/** The WHERE condition of the enabled rules, AND the free-text condition typed in the bar. */
export function rulesSql(engine: DbEngine, rules: FilterNode[], free = ""): string {
  const { expr, hasOr } = nodesSql(engine, rules);
  const w = free.trim();
  if (!w) return expr;
  if (!expr) return w;
  return `${hasOr ? `(${expr})` : expr} AND (${w})`;
}

/** Rules that are enabled but cannot be used (a value does not fit its type). */
export function invalidRules(engine: DbEngine, rules: FilterNode[]): string[] {
  return activeRules(rules).filter((r) => !ruleSql(engine, r)).map((r) => r.id);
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
    case "time": {
      // Without a zone the time is local, as the picker shows it.
      const ms = Date.parse(v.trim());
      return Number.isNaN(ms) ? undefined : { $date: new Date(ms).toISOString() };
    }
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

/** Enabled nodes as one condition (AND before OR, as in SQL); null when none is usable. */
function nodesMongo(nodes: FilterNode[]): Record<string, unknown> | null {
  const groups: Record<string, unknown>[][] = [];
  for (const n of nodes) {
    if (!n.enabled) continue;
    const c = isGroup(n) ? nodesMongo(n.children) : ruleMongo(n);
    if (!c) continue;
    if (!groups.length || n.join === "or") groups.push([c]);
    else groups[groups.length - 1].push(c);
  }
  const and = (g: Record<string, unknown>[]) => (g.length === 1 ? g[0] : { $and: g });
  if (!groups.length) return null;
  return groups.length === 1 ? and(groups[0]) : { $or: groups.map(and) };
}

/** The filter document of the enabled rules. */
export function rulesMongo(rules: FilterNode[]): Record<string, unknown> {
  return nodesMongo(rules) ?? {};
}

export function invalidMongoRules(rules: FilterNode[]): string[] {
  return activeRules(rules).filter((r) => !ruleMongo(r)).map((r) => r.id);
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
  if (typeof date === "string") return { label: date, value: date, type: "time" };
  if (date && typeof date === "object" && typeof (date as { $numberLong?: unknown }).$numberLong === "string") {
    const iso = new Date(Number((date as { $numberLong: string }).$numberLong)).toISOString();
    return { label: iso, value: iso, type: "time" };
  }
  return { label: json, value: json, type: "raw" };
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

/**
 * Field paths of MongoDB documents for the field picker: top-level fields and the fields of
 * sub-documents (`address.city`), not inside arrays; `_id` first, then in the order seen.
 */
export function mongoFieldPaths(docs: Record<string, unknown>[], maxDepth = 4): { name: string; kind: ColKind; type: string }[] {
  const seen = new Map<string, ColKind[]>();
  const walk = (o: Record<string, unknown>, prefix: string, depth: number) => {
    for (const [k, v] of Object.entries(o)) {
      const path = prefix ? `${prefix}.${k}` : k;
      const kind = extJsonKind(v);
      seen.set(path, [...(seen.get(path) ?? []), kind]);
      if (kind === "json" && v && typeof v === "object" && !Array.isArray(v) && depth < maxDepth) walk(v as Record<string, unknown>, path, depth + 1);
    }
  };
  for (const d of docs.slice(0, 500)) walk(d, "", 1);
  const names = [...seen.keys()].sort((a, b) => (a === "_id" ? -1 : b === "_id" ? 1 : 0));
  return names.map((name) => {
    const kind = commonKind(seen.get(name) ?? []);
    return { name, kind, type: kind === "objectid" ? "ObjectId" : kind === "other" ? "" : kind };
  });
}

/** A picked local date and time (`<input type="datetime-local">`) as a condition value. */
export function pickedTime(local: string): string {
  // "2026-11-28T10:05" / "2026-11-28T10:05:30" -> "2026-11-28 10:05:00" / "2026-11-28 10:05:30"
  const m = /^(\d{4}-\d{2}-\d{2})T(\d{2}:\d{2})(:\d{2})?/.exec(local);
  return m ? `${m[1]} ${m[2]}${m[3] ?? ":00"}` : local;
}

/** A condition value as `<input type="datetime-local">` shows it ("" when it is not a time). */
export function timeForPicker(v: string): string {
  const m = /^(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2}(:\d{2})?)/.exec(v.trim());
  return m ? `${m[1]}T${m[2]}` : "";
}

/**
 * Sets the sort of a column from the header menu: `dir` null takes the column out; `add`
 * keeps the other columns (the column keeps its place, or is added last), otherwise it replaces them.
 */
export function setSortDir(sorts: SortRule[], column: string, dir: "asc" | "desc" | null, add: boolean): SortRule[] {
  const live = sorts.filter((s) => s.enabled);
  if (dir === null) return live.filter((s) => s.column !== column);
  const desc = dir === "desc";
  if (!add) return [newSortRule(column, desc)];
  return live.some((s) => s.column === column) ? live.map((s) => (s.column === column ? { ...s, desc } : s)) : [...live, newSortRule(column, desc)];
}

/** Conditions a cell's value offers in its "Filter by this value" menu. */
export function quickFilterOps(value: unknown, textual: boolean): FilterOp[] {
  if (value === null || value === undefined) return ["isNull", "notNull"];
  const ops: FilterOp[] = ["=", "!=", "<", "<=", ">", ">="];
  if (textual) ops.push("contains", "notContains", "startsWith", "endsWith");
  return [...ops, "isNull", "notNull"];
}

/** An ORDER BY list typed in the box (`a DESC, "b c"`) as [column, descending] pairs; null when it can't be read. */
export function parseOrderBy(text: string): [string, boolean][] | null {
  const t = text.trim().replace(/^order\s+by\s+/i, "");
  if (!t) return [];
  const out: [string, boolean][] = [];
  const parts: string[] = [];
  let cur = "";
  let quote = "";
  for (const c of t) {
    if (quote) {
      cur += c;
      if (c === quote) quote = "";
    } else if (c === '"' || c === "`" || c === "[") {
      quote = c === "[" ? "]" : c;
      cur += c;
    } else if (c === ",") {
      parts.push(cur);
      cur = "";
    } else cur += c;
  }
  if (quote) return null;
  parts.push(cur);
  for (const p of parts) {
    const m = /^\s*("([^"]+)"|`([^`]+)`|\[([^\]]+)\]|([^\s"`[\]]+))\s*(asc|desc)?\s*$/i.exec(p);
    if (!m) return null;
    out.push([m[2] ?? m[3] ?? m[4] ?? m[5], (m[6] ?? "").toLowerCase() === "desc"]);
  }
  return out;
}

/** The sort shown in the ORDER BY box. */
export function formatOrderBy(order: [string, boolean][]): string {
  return order.map(([c, desc]) => `${/^[\w$.]+$/.test(c) ? c : `"${c}"`}${desc ? " DESC" : ""}`).join(", ");
}
