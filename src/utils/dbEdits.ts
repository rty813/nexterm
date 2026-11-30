// Pending grid edits of a table page, and the change list sent to `db_edit_apply`.
import type { Cell, RowEdit } from "../types/db";
import { sameCell } from "./dbCell";

export interface PendingEdits {
  /** Changed cells of loaded rows: row index → column → new value. */
  updates: Map<number, Map<string, Cell>>;
  /** Rows marked for deletion (indexes into the loaded rows). */
  deletes: Set<number>;
  /** New rows (column → value). */
  inserts: Record<string, Cell>[];
}

export function emptyEdits(): PendingEdits {
  return { updates: new Map(), deletes: new Set(), inserts: [] };
}

export function editCount(e: PendingEdits): number {
  let n = e.deletes.size + e.inserts.length;
  for (const [row, cols] of e.updates) if (!e.deletes.has(row) && cols.size) n++;
  return n;
}

/** Set a loaded row's cell; setting it back to the original drops the change. */
export function setCell(e: PendingEdits, row: number, column: string, value: Cell, original: Cell): PendingEdits {
  const updates = new Map(e.updates);
  const cols = new Map(updates.get(row) ?? []);
  if (sameCell(value, original)) cols.delete(column);
  else cols.set(column, value);
  if (cols.size) updates.set(row, cols);
  else updates.delete(row);
  return { ...e, updates };
}

export function setInsertCell(e: PendingEdits, index: number, column: string, value: Cell): PendingEdits {
  const inserts = e.inserts.map((r, i) => (i === index ? { ...r, [column]: value } : r));
  return { ...e, inserts };
}

export function addInsert(e: PendingEdits, defaults: Record<string, Cell> = {}): PendingEdits {
  return { ...e, inserts: [...e.inserts, { ...defaults }] };
}

export function removeInsert(e: PendingEdits, index: number): PendingEdits {
  return { ...e, inserts: e.inserts.filter((_, i) => i !== index) };
}

export function toggleDelete(e: PendingEdits, rows: number[]): PendingEdits {
  const deletes = new Set(e.deletes);
  const all = rows.every((r) => deletes.has(r));
  for (const r of rows) {
    if (all) deletes.delete(r);
    else deletes.add(r);
  }
  return { ...e, deletes };
}

/** The value shown for a loaded row's cell (pending edit or original). */
export function shownCell(e: PendingEdits, row: number, column: string, original: Cell): Cell {
  const v = e.updates.get(row)?.get(column);
  return v === undefined ? original : v;
}

/**
 * The changes for the backend. `keyOf(row)` gives a loaded row's key values (the columns
 * that identify it, with their original values). Deletions come first, then updates, then
 * inserts, so a key freed by a deletion can be reused.
 */
export function toRowEdits(e: PendingEdits, keyOf: (row: number) => Record<string, Cell>): RowEdit[] {
  const out: RowEdit[] = [];
  for (const row of [...e.deletes].sort((a, b) => a - b)) out.push({ op: "delete", key: keyOf(row) });
  for (const [row, cols] of [...e.updates].sort((a, b) => a[0] - b[0])) {
    if (e.deletes.has(row) || !cols.size) continue;
    out.push({ op: "update", key: keyOf(row), set: Object.fromEntries(cols) });
  }
  for (const values of e.inserts) out.push({ op: "insert", values: { ...values } });
  return out;
}
