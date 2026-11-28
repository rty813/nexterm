// Column filters of the data tab, turned into a SQL condition.
import type { DbEngine } from "../types/domain";
import { quoteAlways, quoteString } from "./dbDialect";

export type FilterOp = "=" | "!=" | "<" | "<=" | ">" | ">=" | "contains" | "startsWith" | "isNull" | "notNull" | "in";

export interface ColumnFilter {
  column: string;
  op: FilterOp;
  value: string;
}

const NO_VALUE: FilterOp[] = ["isNull", "notNull"];

function literal(engine: DbEngine, v: string, numeric: boolean): string {
  const t = v.trim();
  if (numeric && /^-?\d+(\.\d+)?([eE][-+]?\d+)?$/.test(t)) return t;
  return quoteString(engine, v);
}

function likePattern(engine: DbEngine, v: string, starts: boolean): string {
  const escaped = v.replace(/[\\%_]/g, (c) => `\\${c}`);
  const pattern = starts ? `${escaped}%` : `%${escaped}%`;
  return `${quoteString(engine, pattern)} ESCAPE ${quoteString(engine, "\\")}`;
}

/** One filter as SQL; null when it is incomplete. `numeric`: the column holds numbers. */
export function filterSql(engine: DbEngine, f: ColumnFilter, numeric = false): string | null {
  const col = quoteAlways(engine, f.column);
  if (NO_VALUE.includes(f.op)) return `${col} IS ${f.op === "isNull" ? "" : "NOT "}NULL`;
  if (f.value === "" && f.op !== "=" && f.op !== "!=") return null;
  switch (f.op) {
    case "contains":
    case "startsWith": {
      const target = engine === "postgres" ? `CAST(${col} AS TEXT)` : col;
      const like = engine === "postgres" ? "ILIKE" : "LIKE";
      return `${target} ${like} ${likePattern(engine, f.value, f.op === "startsWith")}`;
    }
    case "in": {
      const items = f.value.split(",").map((s) => s.trim()).filter(Boolean);
      if (!items.length) return null;
      return `${col} IN (${items.map((i) => literal(engine, i, numeric)).join(", ")})`;
    }
    default:
      return `${col} ${f.op === "!=" ? "<>" : f.op} ${literal(engine, f.value, numeric)}`;
  }
}

/** All filters joined with AND, plus the free-text condition. */
export function combineFilters(engine: DbEngine, filters: ColumnFilter[], free: string, numericCols: Set<string>): string {
  const parts = filters.map((f) => filterSql(engine, f, numericCols.has(f.column))).filter((s): s is string => Boolean(s));
  const w = free.trim();
  if (w) parts.push(parts.length ? `(${w})` : w);
  return parts.join(" AND ");
}
