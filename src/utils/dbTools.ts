import type { DbInfo } from "../types/db";
import type { DataComparison, Pair, SchemaComparison, Tool } from "../types/dbTools";
import type { SessionConfig } from "../types/domain";
import { dbConfigOf, dbTargetSummary } from "./dbSession";

export function supportsDbTools(info: Pick<DbInfo, "engine" | "variant">): boolean {
  return ["mysql", "postgres", "sqlite", "sqlserver"].includes(info.engine) && !["doris", "starrocks"].includes(info.variant);
}

/** How a connection is named in the pickers. */
export function connectionLabel(label: string, summary: string): string {
  return label && label !== summary ? `${label} · ${summary}` : summary;
}

/** The saved sessions a tool can use with a connection of `engine`, without the ones in `open`. */
export function savedConnections(sessions: SessionConfig[], engine: string, open: string[]): { session: SessionConfig; label: string }[] {
  const connected = new Set(open);
  return sessions
    .filter((s) => {
      const cfg = dbConfigOf(s);
      return s.protocol === "database" && cfg.engine === engine && supportsDbTools({ engine, variant: cfg.variant ?? "" }) && !connected.has(s.id);
    })
    .map((session) => ({ session, label: connectionLabel(session.label.trim(), dbTargetSummary(session)) }))
    .sort((a, b) => (a.session.group || "").localeCompare(b.session.group || "", "zh") || a.label.localeCompare(b.label, "zh"));
}

export function availableTables(tool: Tool, source: string[], target: string[]): string[] {
  return tool === "schema" ? [...new Set([...source, ...target])] : source;
}

export function tablePairs(names: string[], mapping: Map<string, string>, source: string[]): Pair[] {
  // A manually matched table must not also produce a DROP for the same name.
  const remapped = new Set(names.map((n) => mapping.get(n)).filter((n) => !!n));
  const existing = new Set(source);
  return names.filter((n) => existing.has(n) || !remapped.has(n)).map((name) => ({ name, target: mapping.get(name) ?? name }));
}

export function safeChanges(tables: SchemaComparison[]): Set<string> {
  const selected = new Set<string>();
  tables.forEach((t, i) =>
    t.changes.forEach((c, j) => {
      if (!c.risk && c.sql.length) selected.add(`${i}.${j}`);
    })
  );
  return selected;
}

export function schemaScript(tables: SchemaComparison[], selected: Set<string>, engine: string): string {
  const steps = tables.map((table, i) => ({ target: table.target, parents: table.parents, i }));
  const { order } = dependencyOrder(steps);
  const sql = (order ?? steps).flatMap(({ i }) => tables[i].changes.flatMap((c, j) => (selected.has(`${i}.${j}`) ? c.sql : [])));
  const separator = engine === "sqlserver" ? ";\nGO\n" : ";\n";
  return sql.length ? sql.join(separator) + separator : "";
}

/** Stable order within each level. The input list is the reviewed order,
 * and only dependencies also in the selection participate. */
export function dependencyOrder<T extends { target: string; parents: string[] }>(items: T[]): { order?: T[]; cycle?: string[] } {
  const names = new Set(items.map((it) => it.target));
  const dependents = new Map<string, number[]>();
  const ready: number[] = [];
  const counts = items.map(({ target, parents }, i) => {
    const known = new Set(parents.filter((p) => p !== target && names.has(p)));
    if (!known.size) ready.push(i);
    for (const p of known) {
      const list = dependents.get(p) ?? [];
      list.push(i);
      dependents.set(p, list);
    }
    return known.size;
  });
  const order = [];
  for (let i = 0; i < ready.length; i++) {
    const item = items[ready[i]];
    order.push(item);
    for (const n of dependents.get(item.target) ?? []) {
      if (--counts[n] === 0) ready.push(n);
    }
  }
  if (order.length !== items.length) return { cycle: items.filter((_, i) => counts[i]).map((it) => it.target) };
  return { order };
}

export function toggle<T>(set: Set<T>, key: T): Set<T> {
  const next = new Set(set);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  return next;
}

export function rowKey(data: DataComparison, index: number): string {
  const row = data.rows[index];
  const cells = row.source ?? row.target ?? [];
  return data.key.map((name) => `${name} = ${cells[data.columns.indexOf(name)]}`).join(", ");
}

export function selectRows(data: DataComparison, selected: Set<number>, indices: number[], checked: boolean, allowDelete: boolean): Set<number> {
  const next = new Set(selected);
  for (const i of indices) {
    if (checked && (data.rows[i]?.op !== "delete" || allowDelete)) next.add(i);
    else next.delete(i);
  }
  return next;
}

export function selectedOps(data: DataComparison, selected: Set<number>) {
  const counts = { insert: 0, update: 0, delete: 0 };
  for (const i of selected) counts[data.rows[i].op]++;
  return counts;
}

export function outputName(database: string, suffix: string, format: string) {
  const name = database.replace(/[\\/:*?"<>|\x00-\x1f]/g, "_").slice(0, 90);
  return `${name || "nexterm"}-${suffix}.${format === "markdown" ? "md" : format}`;
}

/** No values land in browser storage. The exported report records exactly
 * the preview (abbreviated values stay marked), not an executable dump. */
export function diffReport(pair: Pair, data: DataComparison, source: string, target: string): string {
  return JSON.stringify(
    {
      source,
      target,
      fromTable: pair.name,
      toTable: pair.target,
      matchedBy: data.key,
      excluded: data.skipped,
      equal: data.equal,
      columns: data.columns,
      differences: data.rows.map(({ op, source, target, changed, abbreviated }) => ({
        op,
        source,
        target,
        changed: changed.map((i) => data.columns[i]),
        abbreviated,
      })),
    },
    null,
    2
  );
}
