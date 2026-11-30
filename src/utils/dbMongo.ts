// MongoDB documents in the grid: nested fields as columns, quick filters and sorts.
import type { DbColumn } from "../types/db";
import { commonKind, extJsonKind } from "./dbCell";
import { mongoSuggestion, newFilterRule, type FilterOp, type FilterRule } from "./dbFilter";

type Doc = Record<string, unknown>;

/** The value at a dotted path (`address.city`); undefined when a level is missing. */
export function getPath(doc: unknown, path: string): unknown {
  let cur: unknown = doc;
  for (const part of path.split(".")) {
    if (cur === null || typeof cur !== "object") return undefined;
    cur = Array.isArray(cur) ? (/^\d+$/.test(part) ? cur[Number(part)] : undefined) : (cur as Doc)[part];
  }
  return cur;
}

/** Most array items shown as columns when an array is expanded. */
const MAX_ITEMS = 50;

/**
 * Grid columns: the top-level fields, time fields first (time series read best that way), then
 * `_id`, then the others as seen. A field in `expanded` keeps its column and is followed by
 * the fields (or array items) inside it as `a.b` / `a.0` columns, which can be expanded in turn.
 */
export function docColumns(docs: Doc[], expanded: ReadonlySet<string> = new Set()): DbColumn[] {
  const sample = docs.slice(0, 500);
  const valuesAt = (path: string) => sample.map((d) => getPath(d, path)).filter((v) => v !== undefined);
  const column = (path: string): DbColumn => {
    const kind = commonKind(valuesAt(path).map(extJsonKind));
    return { name: path, dbType: kind === "objectid" ? "ObjectId" : kind === "other" ? "" : kind, kind };
  };
  const childKeys = (path: string): string[] => {
    const keys = new Set<string>();
    for (const v of valuesAt(path)) {
      if (Array.isArray(v)) v.slice(0, MAX_ITEMS).forEach((_, i) => keys.add(String(i)));
      else if (isSubDocument(v)) Object.keys(v as Doc).forEach((k) => keys.add(k));
    }
    return [...keys];
  };
  const show = (path: string): DbColumn[] => [column(path), ...(expanded.has(path) ? childKeys(path).flatMap((k) => show(`${path}.${k}`)) : [])];
  const top: string[] = [];
  for (const d of sample) for (const k of Object.keys(d)) if (!top.includes(k)) top.push(k);
  const rank = (c: DbColumn) => (c.kind === "time" ? 0 : c.name === "_id" ? 1 : 2);
  return top
    .map(column)
    .sort((x, y) => rank(x) - rank(y))
    .flatMap((c) => show(c.name));
}

/** Whether a value holds other values (a sub-document or a non-empty array): double-click expands it. */
export function isExpandable(v: unknown): boolean {
  return isSubDocument(v) || (Array.isArray(v) && v.length > 0);
}

/** A copy of `doc` with `value` at the dotted path (missing sub-documents are added). */
export function setPath(doc: Doc, path: string, value: unknown): Doc {
  const [head, ...rest] = path.split(".");
  const cur = doc[head];
  if (!rest.length) return { ...doc, [head]: value };
  if (Array.isArray(cur)) {
    const i = Number(rest[0]);
    const copy = [...cur];
    copy[i] = rest.length === 1 ? value : setPath((copy[i] ?? {}) as Doc, rest.slice(1).join("."), value);
    return { ...doc, [head]: copy };
  }
  return { ...doc, [head]: setPath((cur && typeof cur === "object" ? cur : {}) as Doc, rest.join("."), value) };
}

const NUMBER = /^[-+]?(\d+(\.\d*)?|\.\d+)([eE][-+]?\d+)?$/;

export type EditError = "number" | "bool" | "objectId" | "date" | "long";

/**
 * The value typed over a cell, as Extended JSON of the same type as before (a number stays a
 * number, an ObjectId an ObjectId, a date a date). A field that was missing or null takes JSON
 * (`5`, `true`, `{"a": 1}`) or else the text. An `error` names what was expected.
 */
export function editedValue(before: unknown, text: string): { value: unknown } | { error: EditError } {
  const t = text.trim();
  if (typeof before === "string") return { value: text };
  if (typeof before === "number") return NUMBER.test(t) ? { value: Number(t) } : { error: "number" };
  if (typeof before === "boolean") {
    const l = t.toLowerCase();
    const b = ["true", "1", "yes"].includes(l) ? true : ["false", "0", "no"].includes(l) ? false : null;
    return b === null ? { error: "bool" } : { value: b };
  }
  if (before && typeof before === "object" && !Array.isArray(before)) {
    const o = before as Doc;
    if ("$oid" in o) {
      const m = /^(?:ObjectId\(\s*["']?)?([0-9a-f]{24})(?:["']?\s*\))?$/i.exec(t);
      return m ? { value: { $oid: m[1].toLowerCase() } } : { error: "objectId" };
    }
    if ("$date" in o) {
      const ms = Date.parse(t);
      return Number.isNaN(ms) ? { error: "date" } : { value: { $date: new Date(ms).toISOString() } };
    }
    if ("$numberLong" in o) return /^[-+]?\d+$/.test(t) ? { value: { $numberLong: t.replace(/^\+/, "") } } : { error: "long" };
    if ("$numberDecimal" in o) return NUMBER.test(t) ? { value: { $numberDecimal: t } } : { error: "number" };
    if ("$numberDouble" in o || "$numberInt" in o) return NUMBER.test(t) ? { value: Number(t) } : { error: "number" };
  }
  try {
    return { value: JSON.parse(t) };
  } catch {
    return { value: text };
  }
}

/** Whether a value is a sub-document that can be expanded into columns (not an array or an Extended JSON scalar). */
export function isSubDocument(v: unknown): boolean {
  if (!v || typeof v !== "object" || Array.isArray(v)) return false;
  const keys = Object.keys(v);
  return keys.length > 0 && !keys.some((k) => k.startsWith("$"));
}

/** The expanded field a column comes from (`addr` for `addr.city`), or null. */
export function expandedParent(column: string, expanded: ReadonlySet<string>): string | null {
  for (let i = column.lastIndexOf("."); i > 0; i = column.lastIndexOf(".", i - 1)) {
    const parent = column.slice(0, i);
    if (expanded.has(parent)) return parent;
  }
  return null;
}

/** Collapses `field` and the fields expanded inside it. */
export function collapseField(expanded: ReadonlySet<string>, field: string): Set<string> {
  return new Set([...expanded].filter((x) => x !== field && !x.startsWith(`${field}.`)));
}

/** A path in a document tree as a MongoDB field path (`items.0.name`). */
export function fieldPath(path: (string | number)[]): string {
  return path.map(String).join(".");
}

/** The sort document typed in the sort box as [field, descending] pairs ([] when it is not JSON). */
export function sortPairs(sort: string): [string, boolean][] {
  if (!sort.trim()) return [];
  try {
    const o = JSON.parse(sort);
    if (!o || typeof o !== "object" || Array.isArray(o)) return [];
    return Object.entries(o as Record<string, unknown>).map(([k, v]) => [k, Number(v) < 0]);
  } catch {
    return [];
  }
}

/** A filter rule comparing `field` with a document value (`isNull` / `notNull` take none). */
export function quickRule(field: string, value: unknown, op: FilterOp): FilterRule {
  const s = mongoSuggestion(value ?? null);
  if (!s || op === "isNull" || op === "notNull") return { ...newFilterRule(field), op: op === "notNull" ? "notNull" : "isNull" };
  return { ...newFilterRule(field, s.type), op, values: [s.value] };
}

// ---- indexes ----

/** An index as `listIndexes` returns it. */
export interface MongoIndex {
  name: string;
  key: Record<string, unknown>;
  unique?: boolean;
  sparse?: boolean;
  hidden?: boolean;
  expireAfterSeconds?: unknown;
  partialFilterExpression?: unknown;
  [other: string]: unknown;
}

/** A number in a command reply (plain, or Extended JSON `$numberLong` / `$numberInt` / `$numberDouble`). */
export function numberOf(v: unknown): number {
  if (typeof v === "number") return v;
  if (v && typeof v === "object") {
    const o = v as Doc;
    for (const k of ["$numberLong", "$numberInt", "$numberDouble", "$numberDecimal"]) if (typeof o[k] === "string") return Number(o[k]);
  }
  return 0;
}

/** `ts ↓, device ↑`; special indexes name their kind: `body (text)`. */
export function describeIndexKeys(key: Record<string, unknown>): string {
  return Object.entries(key)
    .map(([f, v]) => {
      const n = numberOf(v);
      return typeof v === "string" ? `${f} (${v})` : n < 0 ? `${f} ↓` : `${f} ↑`;
    })
    .join(", ");
}

/** The properties shown for an index: unique, sparse, TTL, partial, hidden. */
export function indexFlags(ix: MongoIndex): { key: string; value?: string; detail?: string }[] {
  const out: { key: string; value?: string; detail?: string }[] = [];
  if (ix.name === "_id_") out.push({ key: "id" });
  if (ix.unique) out.push({ key: "unique" });
  if (ix.sparse) out.push({ key: "sparse" });
  if (ix.expireAfterSeconds !== undefined) out.push({ key: "ttl", value: String(numberOf(ix.expireAfterSeconds)) });
  if (ix.partialFilterExpression !== undefined) out.push({ key: "partial", detail: JSON.stringify(ix.partialFilterExpression) });
  if (ix.hidden) out.push({ key: "hidden" });
  return out;
}

/**
 * The `createIndexes` command of the create-index form (as text, so that the keys keep their
 * order), or what is wrong with the form. Without a name the server's own naming is used
 * (`field_1_other_-1`).
 */
export function indexCommand(form: { keys: string; name: string; unique: boolean; sparse: boolean; ttl: string; partial: string }):
  | { command: (collection: string) => string }
  | { error: "keys" | "ttl" | "partial" } {
  let keys: unknown;
  try {
    keys = JSON.parse(form.keys);
  } catch {
    return { error: "keys" };
  }
  if (!keys || typeof keys !== "object" || Array.isArray(keys) || !Object.keys(keys).length) return { error: "keys" };
  const ttl = form.ttl.trim();
  if (ttl && !/^\d+$/.test(ttl)) return { error: "ttl" };
  const partial = form.partial.trim();
  if (partial) {
    try {
      const v = JSON.parse(partial);
      if (!v || typeof v !== "object" || Array.isArray(v)) return { error: "partial" };
    } catch {
      return { error: "partial" };
    }
  }
  const name = form.name.trim() || Object.entries(keys as Doc).map(([k, v]) => `${k}_${typeof v === "object" ? numberOf(v) : v}`).join("_");
  const parts = [`"key": ${form.keys.trim()}`, `"name": ${JSON.stringify(name)}`];
  if (form.unique) parts.push(`"unique": true`);
  if (form.sparse) parts.push(`"sparse": true`);
  if (ttl) parts.push(`"expireAfterSeconds": ${Number(ttl)}`);
  if (partial) parts.push(`"partialFilterExpression": ${partial}`);
  return { command: (collection) => `{"createIndexes": ${JSON.stringify(collection)}, "indexes": [{${parts.join(", ")}}]}` };
}
