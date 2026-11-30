import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowDown, ArrowUp, KeyRound, PanelRightOpen } from "lucide-react";
import type { Cell, DbColumn } from "../types/db";
import { cellKind, cellText, editText, parseEditInput } from "../utils/dbCell";
import {
  ROW_HEIGHT,
  autoWidths,
  columnOffsets,
  inSelection,
  moveFocus,
  rowsJson,
  selectionBounds,
  selectionTsv,
  visibleRange,
  MIN_COL,
  type CellPos,
  type Selection,
} from "../utils/dbGrid";
import { backend } from "../services/backend";
import { useContextMenu, type MenuItem } from "./ContextMenu";

export interface GridRowState {
  /** Marked for deletion. */
  deleted?: boolean;
  /** A new row (not saved yet). */
  inserted?: boolean;
  /** Columns with unsaved changes. */
  changed?: Set<string>;
}

interface DbResultGridProps {
  columns: DbColumn[];
  rowCount: number;
  /** The row's cells as shown (pending edits applied). */
  rowAt: (i: number) => Cell[];
  rowState?: (i: number) => GridRowState | undefined;
  /** Columns that are the row key (marked in the header). */
  keyColumns?: string[];
  /** Hidden columns (SQLite rowid). */
  hidden?: Set<string>;
  /** Present: cells can be edited. */
  onEdit?: (row: number, col: number, value: Cell) => void;
  /** The order shown in the header (arrows). */
  sort?: [string, boolean][];
  /** Present: right-clicking a header offers ascending / descending.
   *  `add` keeps the other sort columns; `dir` null takes this column out. */
  onSortSet?: (column: string, dir: "asc" | "desc" | null, add: boolean) => void;
  /** A header double-click (expands a MongoDB sub-document); it never sorts. */
  onHeaderDoubleClick?: (column: string) => void;
  /** Extra items for the header menu. */
  headerMenu?: (column: string) => MenuItem[];
  /** A cell double-click; true when it was handled (no editing then). */
  onCellDoubleClick?: (row: number, col: number) => boolean;
  /** Edits reach `onEdit` as the text typed (the caller converts it). */
  rawEdit?: boolean;
  onOpenCell?: (row: number, col: number) => void;
  /** Extra items for the cell menu. */
  extraMenu?: (row: number, col: number, selectedRows: number[]) => MenuItem[];
  /** Number shown in the row header (offset of the page). */
  rowBase?: number;
  nullText?: string;
  emptyText?: string;
  /** Present: each row has a button that opens the whole row (or document). */
  onOpenRow?: (row: number) => void;
  /** Another value scrolls back to the top and clears the selection (a new page). */
  resetKey?: unknown;
  /** A new `key` selects the first cell of `row`, scrolls to it and focuses the grid (a row just added). */
  reveal?: { row: number; key: number } | null;
}

/** A virtualized grid of query results: only the visible rows and columns are rendered. */
export const DbResultGrid: React.FC<DbResultGridProps> = ({
  columns, rowCount, rowAt, rowState, keyColumns = [], hidden, onEdit, sort = [], onSortSet, onHeaderDoubleClick, headerMenu, onCellDoubleClick, rawEdit, onOpenCell, extraMenu, rowBase = 0, nullText = "NULL", emptyText, onOpenRow, resetKey, reveal,
}) => {
  const { t } = useTranslation();
  const openMenu = useContextMenu();
  const scroll = useRef<HTMLDivElement>(null);
  const [vp, setVp] = useState({ top: 0, left: 0, width: 800, height: 400 });
  const shownCols = useMemo(() => columns.map((c, i) => ({ c, i })).filter(({ c }) => !hidden?.has(c.name)), [columns, hidden]);
  const sample = useMemo(() => {
    const rows: Cell[][] = [];
    for (let i = 0; i < Math.min(rowCount, 200); i++) rows.push(rowAt(i));
    return rows;
    // Widths are measured once per column set.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [columns]);
  const [widths, setWidths] = useState<number[]>([]);
  useEffect(() => {
    const all = autoWidths(columns, sample);
    setWidths(shownCols.map(({ i }) => all[i]));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [columns, hidden]);
  const offsets = useMemo(() => columnOffsets(widths.length === shownCols.length ? widths : shownCols.map(() => 120)), [widths, shownCols]);
  const gutter = Math.max(44, String(rowBase + rowCount).length * 8 + 18) + (onOpenRow ? 20 : 0);
  const [sel, setSel] = useState<Selection | null>(null);
  const [editing, setEditing] = useState<{ pos: CellPos; text: string } | null>(null);

  useEffect(() => {
    setSel(null);
    setEditing(null);
  }, [columns]);

  useEffect(() => {
    setSel(null);
    setEditing(null);
    if (scroll.current) scroll.current.scrollTop = 0;
  }, [resetKey]);

  useEffect(() => {
    const el = scroll.current;
    if (!el) return;
    const update = () => setVp({ top: el.scrollTop, left: el.scrollLeft, width: el.clientWidth, height: el.clientHeight });
    update();
    const ro = new ResizeObserver(update);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Waits for the row to be there (it is added in the same update that asks for it).
  const revealed = useRef(0);
  useEffect(() => {
    if (!reveal || revealed.current === reveal.key || reveal.row >= rowCount) return;
    revealed.current = reveal.key;
    const p = { row: reveal.row, col: 0 };
    setEditing(null);
    setSel({ anchor: p, focus: p });
    scroll.current?.focus();
    // Once the grid has grown by the new row (it can take a render or two), else the scroll stops short of it.
    const go = (tries: number) => {
      const el = scroll.current;
      if (!el) return;
      if (el.scrollHeight < (p.row + 2) * ROW_HEIGHT && tries < 10) requestAnimationFrame(() => go(tries + 1));
      else scrollIntoView(p);
    };
    go(0);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reveal?.key, reveal?.row, rowCount]);

  const range = visibleRange(vp.top, vp.height - ROW_HEIGHT, rowCount, Math.max(0, vp.left - gutter), vp.width - gutter, offsets);
  const total = offsets[offsets.length - 1];

  const scrollIntoView = (p: CellPos) => {
    const el = scroll.current;
    if (!el) return;
    const top = p.row * ROW_HEIGHT;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (top + ROW_HEIGHT * 2 > el.scrollTop + el.clientHeight) el.scrollTop = top + ROW_HEIGHT * 2 - el.clientHeight;
    const x0 = offsets[p.col];
    const x1 = offsets[p.col + 1];
    if (x0 < el.scrollLeft) el.scrollLeft = x0;
    else if (x1 + gutter > el.scrollLeft + el.clientWidth) el.scrollLeft = x1 + gutter - el.clientWidth;
  };

  /** Column index in `columns` of a shown column position. */
  const colAt = (shown: number) => shownCols[shown]?.i ?? 0;

  const copy = useCallback(
    (header: boolean) => {
      if (!sel) return;
      const b = selectionBounds(sel);
      const cols = shownCols.slice(b.c0, b.c1 + 1);
      const s: Selection = { anchor: { row: b.r0, col: 0 }, focus: { row: b.r1, col: cols.length - 1 } };
      const text = selectionTsv(s, cols.map((x) => x.c), (r) => cols.map((x) => rowAt(r)[x.i]), header, nullText);
      void backend.writeClipboard(text);
    },
    [sel, shownCols, rowAt, nullText]
  );

  const selectedRows = (): number[] => {
    if (!sel) return [];
    const b = selectionBounds(sel);
    const out: number[] = [];
    for (let r = b.r0; r <= b.r1; r++) out.push(r);
    return out;
  };

  const startEdit = (p: CellPos, initial?: string) => {
    if (!onEdit) {
      onOpenCell?.(p.row, colAt(p.col));
      return;
    }
    const v = rowAt(p.row)[colAt(p.col)];
    setEditing({ pos: p, text: initial ?? editText(v) });
  };

  const commitEdit = (text: string, setNull = false) => {
    if (!editing || !onEdit) return;
    const col = colAt(editing.pos.col);
    onEdit(editing.pos.row, col, setNull ? null : rawEdit ? text : parseEditInput(text, columns[col].kind));
    setEditing(null);
    scroll.current?.focus();
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (editing) return;
    const ctrl = e.ctrlKey || e.metaKey;
    if (ctrl && e.key.toLowerCase() === "c") {
      e.preventDefault();
      copy(e.shiftKey);
      return;
    }
    if (ctrl && e.key.toLowerCase() === "a") {
      e.preventDefault();
      setSel({ anchor: { row: 0, col: 0 }, focus: { row: rowCount - 1, col: shownCols.length - 1 } });
      return;
    }
    if (!sel) return;
    if (e.key === "Enter" || e.key === "F2") {
      e.preventDefault();
      startEdit(sel.focus);
      return;
    }
    if (onEdit && (e.key === "Delete" || e.key === "Backspace") && !ctrl) {
      e.preventDefault();
      const b = selectionBounds(sel);
      for (let r = b.r0; r <= b.r1; r++) for (let c = b.c0; c <= b.c1; c++) onEdit(r, colAt(c), e.shiftKey ? null : "");
      return;
    }
    const page = Math.max(1, Math.floor(vp.height / ROW_HEIGHT) - 1);
    const next = moveFocus(sel.focus, e.key, rowCount, shownCols.length, page, ctrl);
    if (next) {
      e.preventDefault();
      setSel(e.shiftKey ? { anchor: sel.anchor, focus: next } : { anchor: next, focus: next });
      scrollIntoView(next);
      return;
    }
    if (onEdit && e.key.length === 1 && !ctrl && !e.altKey) {
      e.preventDefault();
      startEdit(sel.focus, e.key);
    }
  };

  const down = useRef<CellPos | null>(null);
  const onCellDown = (e: React.MouseEvent, p: CellPos) => {
    if (e.button !== 0) {
      if (!inSelection(sel, p.row, p.col)) setSel({ anchor: p, focus: p });
      return;
    }
    scroll.current?.focus({ preventScroll: true });
    if (editing) commitEdit((document.querySelector(".db-cell-editor") as HTMLTextAreaElement | null)?.value ?? editing.text);
    down.current = p;
    setSel(e.shiftKey && sel ? { anchor: sel.anchor, focus: p } : { anchor: p, focus: p });
  };
  const onCellEnter = (p: CellPos) => {
    if (down.current) setSel((s) => (s ? { anchor: s.anchor, focus: p } : s));
  };
  useEffect(() => {
    const up = () => (down.current = null);
    window.addEventListener("mouseup", up);
    return () => window.removeEventListener("mouseup", up);
  }, []);

  const menu = (e: React.MouseEvent, p: CellPos) => {
    e.preventDefault();
    const col = colAt(p.col);
    const items: MenuItem[] = [
      { label: t("db.grid.copy"), onClick: () => copy(false) },
      { label: t("db.grid.copyWithHeader"), onClick: () => copy(true) },
      {
        label: t("db.grid.copyJson"),
        onClick: () => {
          const rows = selectedRows();
          void backend.writeClipboard(rowsJson(columns, rows.map((r) => rowAt(r))));
        },
      },
      { label: t("db.grid.viewCell"), onClick: () => onOpenCell?.(p.row, col) },
    ];
    if (onEdit) {
      items.push({ type: "separator" }, { label: t("db.grid.setNull"), onClick: () => onEdit(p.row, col, null) });
    }
    const extra = extraMenu?.(p.row, col, selectedRows()) ?? [];
    if (extra.length) items.push({ type: "separator" }, ...extra);
    openMenu(e, items);
  };

  /** The header menu: sort ascending / descending (alone or after the others), and the caller's items. */
  const openHeaderMenu = (e: React.MouseEvent, name: string) => {
    e.preventDefault();
    const items: MenuItem[] = [];
    if (onSortSet) {
      const cur = sort.find(([n]) => n === name);
      const others = sort.some(([n]) => n !== name);
      items.push(
        { label: t("db.grid.sortAsc"), checked: cur ? !cur[1] && sort.length === 1 : false, onClick: () => onSortSet(name, "asc", false) },
        { label: t("db.grid.sortDesc"), checked: cur ? cur[1] && sort.length === 1 : false, onClick: () => onSortSet(name, "desc", false) }
      );
      if (others) {
        items.push(
          { label: t("db.grid.sortAddAsc"), onClick: () => onSortSet(name, "asc", true) },
          { label: t("db.grid.sortAddDesc"), onClick: () => onSortSet(name, "desc", true) }
        );
      }
      if (cur) items.push({ label: t("db.grid.sortOff"), onClick: () => onSortSet(name, null, true) });
    }
    const extra = headerMenu?.(name) ?? [];
    if (extra.length) items.push(...(items.length ? [{ type: "separator" } as MenuItem] : []), ...extra);
    if (items.length) openMenu(e, items);
  };

  // Column resize
  const resizing = useRef<{ i: number; x: number; w: number } | null>(null);
  useEffect(() => {
    const move = (e: MouseEvent) => {
      const r = resizing.current;
      if (!r) return;
      setWidths((ws) => ws.map((w, i) => (i === r.i ? Math.max(MIN_COL, r.w + e.clientX - r.x) : w)));
    };
    const up = () => (resizing.current = null);
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
    return () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
  }, []);

  const rows: React.ReactNode[] = [];
  for (let r = range.rows[0]; r < range.rows[1]; r++) {
    const cells = rowAt(r);
    const st = rowState?.(r);
    const tr: React.ReactNode[] = [];
    for (let c = range.cols[0]; c < range.cols[1]; c++) {
      const { c: col, i } = shownCols[c];
      const v = cells[i];
      const selected = inSelection(sel, r, c);
      const focus = sel?.focus.row === r && sel.focus.col === c;
      const isEditing = editing?.pos.row === r && editing.pos.col === c;
      const cls = [
        "db-cell",
        v === null ? "is-null" : `k-${cellKind(col.kind, v)}`,
        col.kind === "number" ? "is-num" : "",
        selected ? "selected" : "",
        focus ? "focus" : "",
        st?.changed?.has(col.name) ? "changed" : "",
      ].join(" ");
      tr.push(
        <div
          key={c}
          className={cls}
          style={{ left: offsets[c], width: offsets[c + 1] - offsets[c] }}
          onMouseDown={(e) => onCellDown(e, { row: r, col: c })}
          onMouseEnter={() => onCellEnter({ row: r, col: c })}
          onDoubleClick={() => {
            if (!onCellDoubleClick?.(r, colAt(c))) startEdit({ row: r, col: c });
          }}
          onContextMenu={(e) => menu(e, { row: r, col: c })}
        >
          {isEditing ? (
            <CellEditor
              text={editing.text}
              onDone={(text, cancelled, setNull) => (cancelled ? (setEditing(null), scroll.current?.focus()) : commitEdit(text, setNull))}
            />
          ) : v === null ? (
            nullText
          ) : (
            cellText(v)
          )}
        </div>
      );
    }
    rows.push(
      <div
        key={r}
        className={`db-row ${st?.deleted ? "deleted" : ""} ${st?.inserted ? "inserted" : ""} ${r % 2 ? "odd" : ""}`}
        style={{ top: (r + 1) * ROW_HEIGHT, width: total + gutter }}
      >
        <div className="db-rownum" style={{ width: gutter }} onMouseDown={() => setSel({ anchor: { row: r, col: 0 }, focus: { row: r, col: shownCols.length - 1 } })}>
          {onOpenRow && (
            <button
              type="button"
              className="db-row-open"
              title={t("db.grid.openRow")}
              onMouseDown={(e) => e.stopPropagation()}
              onClick={(e) => {
                e.stopPropagation();
                onOpenRow(r);
              }}
            >
              <PanelRightOpen size={11} />
            </button>
          )}
          <span className="db-rownum-n">{st?.inserted ? "+" : rowBase + r + 1}</span>
        </div>
        <div className="db-row-cells" style={{ left: gutter }}>
          {tr}
        </div>
      </div>
    );
  }

  return (
    <div ref={scroll} className="db-grid" tabIndex={0} onKeyDown={onKeyDown} onScroll={(e) => {
      const el = e.currentTarget;
      setVp({ top: el.scrollTop, left: el.scrollLeft, width: el.clientWidth, height: el.clientHeight });
    }}>
      <div className="db-grid-canvas" style={{ height: (rowCount + 1) * ROW_HEIGHT, width: total + gutter }}>
        <div className="db-head" style={{ width: total + gutter }}>
          <div className="db-rownum db-corner" style={{ width: gutter }} onMouseDown={() => rowCount && setSel({ anchor: { row: 0, col: 0 }, focus: { row: rowCount - 1, col: shownCols.length - 1 } })} />
          <div className="db-row-cells" style={{ left: gutter }}>
            {shownCols.slice(range.cols[0], range.cols[1]).map(({ c }, k) => {
              const ci = range.cols[0] + k;
              const s = sort.findIndex(([name]) => name === c.name);
              return (
                <div
                  key={ci}
                  className="db-hcell"
                  style={{ left: offsets[ci], width: offsets[ci + 1] - offsets[ci] }}
                  title={`${c.name}${c.dbType ? ` · ${c.dbType}` : ""}`}
                  onDoubleClick={() => onHeaderDoubleClick?.(c.name)}
                  onContextMenu={(e) => openHeaderMenu(e, c.name)}
                >
                  {keyColumns.includes(c.name) && <KeyRound size={11} className="db-key-icon" />}
                  <span className="db-hname">{c.name}</span>
                  {c.dbType && <span className={`db-htype k-${c.kind}`}>{c.dbType}</span>}
                  {s >= 0 && (sort[s][1] ? <ArrowDown size={11} /> : <ArrowUp size={11} />)}
                  <span
                    className="db-hresize"
                    onClick={(e) => e.stopPropagation()}
                    onDoubleClick={(e) => e.stopPropagation()}
                    onMouseDown={(e) => {
                      e.stopPropagation();
                      resizing.current = { i: ci, x: e.clientX, w: offsets[ci + 1] - offsets[ci] };
                    }}
                  />
                </div>
              );
            })}
          </div>
        </div>
        {rows}
      </div>
      {rowCount === 0 && <div className="db-grid-empty">{emptyText ?? t("db.grid.empty")}</div>}
    </div>
  );
};

const CellEditor: React.FC<{ text: string; onDone: (text: string, cancelled: boolean, setNull?: boolean) => void }> = ({ text, onDone }) => {
  const [value, setValue] = useState(text);
  const ref = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
  }, []);
  return (
    <textarea
      ref={ref}
      className="db-cell-editor"
      value={value}
      rows={Math.min(8, value.split("\n").length)}
      onChange={(e) => setValue(e.target.value)}
      onMouseDown={(e) => e.stopPropagation()}
      onBlur={() => onDone(value, false)}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.key === "Escape") onDone(value, true);
        else if (e.key === "Enter" && !e.shiftKey && !e.altKey) {
          e.preventDefault();
          onDone(value, false);
        } else if (e.key === "Enter" && e.altKey) {
          e.preventDefault();
          setValue((v) => `${v}\n`);
        } else if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === "n") {
          e.preventDefault();
          onDone("", false, true);
        }
      }}
    />
  );
};
