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

/** Grid columns: top-level fields, or (`flat`) the fields inside sub-documents as `a.b` columns. */
export function docColumns(docs: Doc[], flat: boolean): DbColumn[] {
  const paths = mongoFieldPaths(docs).filter((p) => flat || !p.name.includes("."));
  const shown = flat ? paths.filter((p) => !paths.some((q) => q.name.startsWith(`${p.name}.`))) : paths;
  return shown.map((p) => ({ name: p.name, dbType: p.type, kind: p.kind as ColKind }));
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
