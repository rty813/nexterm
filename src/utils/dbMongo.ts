// MongoDB documents in the grid: nested fields as columns, quick filters and sorts.
import type { ColKind, DbColumn } from "../types/db";
import { mongoFieldPaths, mongoSuggestion, newFilterRule, type FilterOp, type FilterRule } from "./dbFilter";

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

/**
 * Grid columns: the top-level fields, time fields first (time series read best that way), then
 * `_id`, then the others as seen. A field in `expanded` is shown as the fields inside it
 * (`a.b`), and those can be expanded in turn.
 */
export function docColumns(docs: Doc[], expanded: ReadonlySet<string> = new Set()): DbColumn[] {
  const paths = mongoFieldPaths(docs);
  const children = (parent: string) => paths.filter((p) => p.name.startsWith(`${parent}.`) && !p.name.slice(parent.length + 1).includes("."));
  const show = (p: (typeof paths)[number]): (typeof paths)[number][] => {
    const kids = expanded.has(p.name) ? children(p.name) : [];
    return kids.length ? kids.flatMap(show) : [p];
  };
  const top = paths.filter((p) => !p.name.includes("."));
  const rank = (p: (typeof paths)[number]) => (p.kind === "time" ? 0 : p.name === "_id" ? 1 : 2);
  const ordered = [...top].sort((x, y) => rank(x) - rank(y));
  return ordered.flatMap(show).map((p) => ({ name: p.name, dbType: p.type, kind: p.kind as ColKind }));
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

/** A filter rule for "field = / ≠ this value" from a document value (null: "is null" / "is not null"). */
export function quickRule(field: string, value: unknown, not: boolean): FilterRule {
  const s = mongoSuggestion(value ?? null);
  if (!s) return { ...newFilterRule(field), op: not ? "notNull" : "isNull" };
  const op: FilterOp = not ? "!=" : "=";
  return { ...newFilterRule(field, s.type), op, values: [s.value] };
}
