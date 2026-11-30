// Result grid: windowing over rows and columns, selection and copying.
import type { Cell, DbColumn } from "../types/db";
import { cellCopyText, cellText } from "./dbCell";

export const ROW_HEIGHT = 24;
export const MIN_COL = 60;
export const MAX_COL = 420;
const OVERSCAN = 10;

/** Prefix sums of column widths: `x[i]` is where column i starts; `x[n]` the total width. */
export function columnOffsets(widths: number[]): number[] {
  const x = [0];
  for (const w of widths) x.push(x[x.length - 1] + w);
  return x;
}

/** The rows and columns to draw for a viewport (with overscan). */
export function visibleRange(
  scrollTop: number,
  height: number,
  rowCount: number,
  scrollLeft: number,
  width: number,
  offsets: number[]
): { rows: [number, number]; cols: [number, number] } {
  const r0 = Math.max(0, Math.floor(scrollTop / ROW_HEIGHT) - OVERSCAN);
  const r1 = Math.min(rowCount, Math.ceil((scrollTop + height) / ROW_HEIGHT) + OVERSCAN);
  const n = offsets.length - 1;
  let c0 = 0;
  while (c0 < n && offsets[c0 + 1] < scrollLeft) c0++;
  let c1 = c0;
  while (c1 < n && offsets[c1] < scrollLeft + width) c1++;
  return { rows: [r0, r1], cols: [Math.max(0, c0 - 2), Math.min(n, c1 + 2)] };
}

/** Starting column widths from the header and the first rows. */
export function autoWidths(columns: DbColumn[], rows: Cell[][], charWidth = 7.2): number[] {
  return columns.map((c, i) => {
    // The header shows the name, the type (shortened) and a key / sort icon.
    let len = c.name.length + (c.dbType ? Math.min(c.dbType.length, 12) + 1 : 0) + 3;
    for (let r = 0; r < Math.min(rows.length, 200); r++) {
      const t = rows[r][i];
      len = Math.max(len, t === null ? 4 : cellText(t, 80).length);
    }
    return Math.round(Math.min(MAX_COL, Math.max(MIN_COL, len * charWidth + 20)));
  });
}

export interface CellPos {
  row: number;
  col: number;
}

/** A rectangular selection (anchor and focus, both inclusive). */
export interface Selection {
  anchor: CellPos;
  focus: CellPos;
}

export function selectionBounds(s: Selection): { r0: number; r1: number; c0: number; c1: number } {
  return {
    r0: Math.min(s.anchor.row, s.focus.row),
    r1: Math.max(s.anchor.row, s.focus.row),
    c0: Math.min(s.anchor.col, s.focus.col),
    c1: Math.max(s.anchor.col, s.focus.col),
  };
}

export function inSelection(s: Selection | null, row: number, col: number): boolean {
  if (!s) return false;
  const b = selectionBounds(s);
  return row >= b.r0 && row <= b.r1 && col >= b.c0 && col <= b.c1;
}

/** Move the focus with an arrow / page / home / end key; null for other keys. */
export function moveFocus(p: CellPos, key: string, rows: number, cols: number, page: number, ctrl: boolean): CellPos | null {
  const clamp = (r: number, c: number) => ({ row: Math.max(0, Math.min(rows - 1, r)), col: Math.max(0, Math.min(cols - 1, c)) });
  switch (key) {
    case "ArrowUp":
      return clamp(ctrl ? 0 : p.row - 1, p.col);
    case "ArrowDown":
      return clamp(ctrl ? rows - 1 : p.row + 1, p.col);
    case "ArrowLeft":
      return clamp(p.row, ctrl ? 0 : p.col - 1);
    case "ArrowRight":
      return clamp(p.row, ctrl ? cols - 1 : p.col + 1);
    case "PageUp":
      return clamp(p.row - page, p.col);
    case "PageDown":
      return clamp(p.row + page, p.col);
    case "Home":
      return clamp(ctrl ? 0 : p.row, 0);
    case "End":
      return clamp(ctrl ? rows - 1 : p.row, cols - 1);
    default:
      return null;
  }
}

/** The selected block as tab-separated text, with a header line when asked. */
export function selectionTsv(s: Selection, columns: DbColumn[], rowAt: (i: number) => Cell[], header: boolean, nullText = "NULL"): string {
  const b = selectionBounds(s);
  const lines: string[] = [];
  if (header) lines.push(columns.slice(b.c0, b.c1 + 1).map((c) => c.name).join("\t"));
  for (let r = b.r0; r <= b.r1; r++) {
    const row = rowAt(r);
    const cells: string[] = [];
    for (let c = b.c0; c <= b.c1; c++) cells.push(cellCopyText(row[c] ?? null, nullText));
    lines.push(cells.join("\t"));
  }
  return lines.join("\r\n");
}

/** Rows as INSERT-style value lists are produced by the backend; this is the JSON copy. */
export function rowsJson(columns: DbColumn[], rows: Cell[][]): string {
  return JSON.stringify(
    rows.map((r) => Object.fromEntries(columns.map((c, i) => [c.name, r[i]]))),
    null,
    2
  );
}
