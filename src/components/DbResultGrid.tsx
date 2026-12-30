import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { ArrowDown, ArrowUp, Check, ChevronDown, ChevronUp, Columns3, Copy, KeyRound, PanelRightOpen, Search, X } from "lucide-react";
import type { Cell, DbColumn, HeaderColumnInfo } from "../types/db";
import { cellKind, cellText, editText, isCut, parseEditInput } from "../utils/dbCell";
import { confirmAsk } from "../utils/confirm";
import {
  ROW_HEIGHT,
  autoWidths,
  columnOffsets,
  dropIndex,
  frozenFirst,
  gridClipboard,
  headHeight,
  inSelection,
  loadGridLayout,
  mergeOrder,
  moveFocus,
  nearestMatch,
  noteLine,
  planGridEdit,
  reorderShown,
  rowsJson,
  saveGridLayout,
  searchCells,
  selectRows,
  selectionBounds,
  selectionTsv,
  visibleRange,
  MIN_COL_SHRINK,
  type CellPos,
  type GridBatch,
  type GridInput,
  type GridLayout,
  type Selection,
} from "../utils/dbGrid";
import { backend } from "../services/backend";
import { readGridClipboard, withCopiedCell, writeGridClipboard } from "../services/dbClipboard";
import { useContextMenu, type MenuItem } from "./ContextMenu";

export interface GridRowState {
  /** Marked for deletion. */
  deleted?: boolean;
  /** A new row (not saved yet). */
  inserted?: boolean;
  /** Columns with unsaved changes. */
  changed?: Set<string>;
}

/**
 * The rows a search covers when the grid shows one page of them. Rows are numbered in the source;
 * `base` is the source row of the grid's first row, and `show` brings a source row's page up and
 * returns its row in the grid.
 */
export interface GridSearchSource {
  rowCount: number;
  rowAt: (i: number) => Cell[];
  base: number;
  show: (row: number) => number;
}

/** The event that opens a grid's search bar (dispatched on `.db-grid-box` by the pane's Find command). */
export const GRID_FIND_EVENT = "db-grid-find";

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
  /** SQL tables opt into selection fills and paste. Other grids keep their own edit semantics. */
  onEditBatch?: (batch: GridBatch) => void;
  /** SQL result sets and tables have typed NULLs and may contain partial values. */
  sqlClipboard?: boolean;
  onToast?: (message: string) => void;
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
  /** Whole-row commands for the row number's menu (the selected rows). */
  rowMenu?: (rows: number[]) => MenuItem[];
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
  /** Present: the column order, hidden columns and widths the user sets are remembered under this key. */
  layoutKey?: string;
  /** Present: the search covers these rows (all pages) instead of the grid's rows. */
  searchSource?: GridSearchSource;
  /** Present: hovering a header shows the column's type, comment and indexes (a table's grid). */
  columnInfo?: Map<string, HeaderColumnInfo>;
  /** Headers show the column comment on a second line (needs `columnInfo`). */
  showNotes?: boolean;
  /** Present: the header menu can turn the comments on and off. */
  onShowNotes?: (on: boolean) => void;
}

const EMPTY_LAYOUT: Required<GridLayout> = { order: [], hidden: [], widths: {}, frozen: [] };

function fullLayout(l: GridLayout): Required<GridLayout> {
  return { order: l.order ?? [], hidden: l.hidden ?? [], widths: l.widths ?? {}, frozen: l.frozen ?? [] };
}

type EditEnd = "commit" | "cancel" | "null" | "blur";

/** Keep the active textarea mounted even if the user scrolls it out of the window. */
function renderIndexes([start, end]: [number, number], count: number, active?: number) {
  const indexes = Array.from({ length: end - start }, (_, i) => start + i);
  if (active !== undefined && active >= 0 && active < count && (active < start || active >= end)) indexes.push(active);
  return indexes;
}

/** A virtualized grid of query results: only the visible rows and columns are rendered. */
export const DbResultGrid: React.FC<DbResultGridProps> = ({
  columns, rowCount, rowAt, rowState, keyColumns = [], hidden, onEdit, onEditBatch, sqlClipboard, onToast, sort = [], onSortSet, onHeaderDoubleClick, headerMenu, onCellDoubleClick, rawEdit, onOpenCell, extraMenu, rowMenu, rowBase = 0, nullText = "NULL", emptyText, onOpenRow, resetKey, reveal, layoutKey, searchSource, columnInfo, showNotes = false, onShowNotes,
}) => {
  const { t } = useTranslation();
  const openMenu = useContextMenu();
  const box = useRef<HTMLDivElement>(null);
  const scroll = useRef<HTMLDivElement>(null);
  const [vp, setVp] = useState({ top: 0, left: 0, width: 800, height: 400 });
  const vpRef = useRef(vp);
  vpRef.current = vp;
  const viewportFrame = useRef<number | null>(null);

  // ---- Column layout: order, hidden and widths, by column name (survives reloads and new columns).
  const names = useMemo(() => columns.map((c) => c.name), [columns]);
  const nameKey = names.join("\u0001");
  const [layout, setLayout] = useState<Required<GridLayout>>(() => (layoutKey ? fullLayout(loadGridLayout(layoutKey)) : EMPTY_LAYOUT));
  const layoutRef = useRef(layout);
  layoutRef.current = layout;
  const loadedKey = useRef(layoutKey);
  useEffect(() => {
    if (loadedKey.current === layoutKey) return;
    loadedKey.current = layoutKey;
    setLayout(layoutKey ? fullLayout(loadGridLayout(layoutKey)) : EMPTY_LAYOUT);
  }, [layoutKey]);
  // Not remembered (query results): another result starts from the defaults.
  const firstNames = useRef(nameKey);
  useEffect(() => {
    if (firstNames.current === nameKey) return;
    firstNames.current = nameKey;
    if (!layoutKey) changeLayout(() => EMPTY_LAYOUT, false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nameKey]);
  const order = useMemo(() => mergeOrder(layout.order, names), [layout.order, nameKey]); // eslint-disable-line react-hooks/exhaustive-deps
  /** Saves what differs from the defaults (the order only once the user moved a column). */
  const persist = (l: Required<GridLayout>) => {
    if (!layoutKey) return;
    saveGridLayout(layoutKey, { order: l.order.length ? l.order : undefined, hidden: l.hidden, widths: l.widths, frozen: l.frozen.length ? l.frozen : undefined });
  };
  const changeLayout = (fn: (l: Required<GridLayout>) => Required<GridLayout>, save = true) => {
    const next = fn(layoutRef.current);
    layoutRef.current = next;
    setLayout(next);
    if (save) persist(next);
  };

  const colIndex = useMemo(() => new Map(names.map((n, i) => [n, i])), [names]);
  const userHidden = useMemo(() => new Set(layout.hidden), [layout.hidden]);
  const frozenSet = useMemo(() => new Set(layout.frozen), [layout.frozen]);
  /** Columns shown, frozen ones first: they stay at the left while the rest scrolls sideways. */
  const shownCols = useMemo(
    () =>
      frozenFirst(
        order
          .map((n) => colIndex.get(n))
          .filter((i): i is number => i !== undefined && !hidden?.has(columns[i].name) && !userHidden.has(columns[i].name))
          .map((i) => ({ c: columns[i], i })),
        (x) => x.c.name,
        frozenSet
      ),
    [order, colIndex, columns, hidden, userHidden, frozenSet]
  );
  /** How many leading shown columns are frozen. */
  const frozenCount = useMemo(() => {
    let n = 0;
    while (n < shownCols.length && frozenSet.has(shownCols[n].c.name)) n++;
    return n;
  }, [shownCols, frozenSet]);
  /** Columns the user can show or hide (not the ones the caller hides). */
  const choosable = useMemo(() => order.filter((n) => colIndex.has(n) && !hidden?.has(n)), [order, colIndex, hidden]);
  const notesOn = Boolean(columnInfo) && showNotes;
  /** Header height: a second line when comments are shown and a shown column has one. */
  const head = headHeight(notesOn, shownCols.map(({ c }) => columnInfo?.get(c.name)?.comment));

  // Starting widths are measured once per column set, from the first rows.
  const auto = useMemo(() => {
    const sample: Cell[][] = [];
    for (let i = 0; i < Math.min(rowCount, 200); i++) sample.push(rowAt(i));
    const ws = autoWidths(columns, sample);
    return Object.fromEntries(names.map((n, i) => [n, ws[i]]));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nameKey]);
  const widthOf = (name: string) => layout.widths[name] ?? auto[name] ?? 120;
  const offsets = useMemo(() => columnOffsets(shownCols.map(({ c }) => widthOf(c.name))), [shownCols, layout.widths, auto]); // eslint-disable-line react-hooks/exhaustive-deps
  /** Width of the frozen block at the left; the columns after it scroll. */
  const frozenWidth = offsets[frozenCount] ?? 0;
  /** Offsets of the scrolling columns, starting at 0 after the frozen block. */
  const scrollOffsets = useMemo(() => offsets.slice(frozenCount).map((x) => x - frozenWidth), [offsets, frozenCount, frozenWidth]);
  /** Width that fits the header and the first rows shown. */
  const fitWidth = (i: number) => {
    const sample: Cell[][] = [];
    for (let r = 0; r < Math.min(rowCount, 200); r++) sample.push([rowAt(r)[i]]);
    return autoWidths([columns[i]], sample)[0];
  };
  const setWidths = (entries: [string, number | null][]) =>
    changeLayout((l) => {
      const widths = { ...l.widths };
      for (const [n, w] of entries) {
        if (w === null) delete widths[n];
        else widths[n] = w;
      }
      return { ...l, widths };
    });

  const gutter = Math.max(44, String(rowBase + rowCount).length * 8 + 18) + (onOpenRow ? 20 : 0);
  const [sel, setSel] = useState<Selection | null>(null);
  const [editing, setEditing] = useState<{ pos: CellPos; text: string; fill?: Selection } | null>(null);
  /** The row kept at the top below the header (null: none). */
  const [pinnedRow, setPinnedRow] = useState<number | null>(null);
  const pinned = pinnedRow !== null && pinnedRow < rowCount ? pinnedRow : null;
  // The menu, clipboard read and native confirmation can outlive the target page.
  const target = useRef({ sel, editing, onEditBatch, rowCount });
  target.current = { sel, editing, onEditBatch, rowCount };

  useEffect(() => {
    setSel(null);
    setEditing(null);
    setPinnedRow(null);
  }, [columns]);

  useEffect(() => {
    setSel(null);
    setEditing(null);
    setPinnedRow(null);
    if (scroll.current) scroll.current.scrollTop = 0;
  }, [resetKey]);

  // New rows can be removed: a selection reaching past the last row is dropped.
  useEffect(() => {
    setSel((s) => (s && selectionBounds(s).r1 >= rowCount ? null : s));
  }, [rowCount]);

  const range = visibleRange(vp.top, vp.height - head, rowCount, vp.left, Math.max(0, vp.width - gutter - frozenWidth), scrollOffsets);
  const total = offsets[offsets.length - 1];
  const renderedRange = useRef(range);
  renderedRange.current = range;
  const metrics = useRef({ head, rowCount, gutter, offsets, scrollOffsets, frozenWidth });
  metrics.current = { head, rowCount, gutter, offsets, scrollOffsets, frozenWidth };
  const updateViewport = (el: HTMLDivElement) => {
    const next = { top: el.scrollTop, left: el.scrollLeft, width: el.clientWidth, height: el.clientHeight };
    const previous = vpRef.current;
    const m = metrics.current;
    const nextRange = visibleRange(next.top, next.height - m.head, m.rowCount, next.left, Math.max(0, next.width - m.gutter - m.frozenWidth), m.scrollOffsets);
    const previousRange = renderedRange.current;
    const rangeChanged = nextRange.rows[0] !== previousRange.rows[0] || nextRange.rows[1] !== previousRange.rows[1] || nextRange.cols[0] !== previousRange.cols[0] || nextRange.cols[1] !== previousRange.cols[1];
    const sizeChanged = next.width !== previous.width || next.height !== previous.height;
    if (!rangeChanged && !sizeChanged) return;
    vpRef.current = next;
    setVp(next);
  };

  useEffect(() => {
    const el = scroll.current;
    if (!el) return;
    const schedule = () => {
      if (viewportFrame.current !== null) return;
      viewportFrame.current = requestAnimationFrame(() => {
        viewportFrame.current = null;
        updateViewport(el);
      });
    };
    updateViewport(el);
    const ro = new ResizeObserver(schedule);
    ro.observe(el);
    return () => {
      ro.disconnect();
      if (viewportFrame.current !== null) cancelAnimationFrame(viewportFrame.current);
      viewportFrame.current = null;
    };
  }, []);

  // Freezing columns or changing the header height shifts the ranges without a scroll event.
  useEffect(() => {
    if (scroll.current) updateViewport(scroll.current);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [frozenWidth, head]);

  const scrollIntoView = (p: CellPos) => {
    const el = scroll.current;
    if (!el) return;
    const top = p.row * ROW_HEIGHT;
    if (p.row !== pinned) {
      // A frozen row sits under the header, so the body starts one row lower.
      const pinOffset = pinned !== null ? ROW_HEIGHT : 0;
      if (top - pinOffset < el.scrollTop) el.scrollTop = Math.max(0, top - pinOffset);
      else if (top + head + ROW_HEIGHT > el.scrollTop + el.clientHeight) el.scrollTop = top + head + ROW_HEIGHT - el.clientHeight;
    }
    // Frozen columns are always visible; only scroll to the others.
    if (p.col >= frozenCount) {
      const x0 = offsets[p.col] - frozenWidth;
      const x1 = offsets[p.col + 1] - frozenWidth;
      const viewW = Math.max(0, el.clientWidth - gutter - frozenWidth);
      if (x0 < el.scrollLeft) el.scrollLeft = x0;
      else if (x1 > el.scrollLeft + viewW) el.scrollLeft = Math.min(x0, x1 - viewW);
    }
  };

  /** Selects a cell and scrolls to it once the grid has its row (it can come a render or two later). */
  const [jump, setJump] = useState<{ pos: CellPos; focus: boolean; key: number } | null>(null);
  useEffect(() => {
    if (!jump || jump.pos.row >= rowCount) return;
    const p = jump.pos;
    setJump(null);
    setEditing(null);
    setSel({ anchor: p, focus: p });
    if (jump.focus) scroll.current?.focus({ preventScroll: true });
    const go = (tries: number) => {
      const el = scroll.current;
      if (!el) return;
      if (el.scrollHeight < head + (p.row + 1) * ROW_HEIGHT && tries < 10) requestAnimationFrame(() => go(tries + 1));
      else scrollIntoView(p);
    };
    go(0);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [jump, rowCount, resetKey]);

  const revealed = useRef(0);
  useEffect(() => {
    if (!reveal || revealed.current === reveal.key) return;
    revealed.current = reveal.key;
    setJump({ pos: { row: reveal.row, col: 0 }, focus: true, key: reveal.key });
  }, [reveal?.key, reveal?.row]); // eslint-disable-line react-hooks/exhaustive-deps

  /** Column index in `columns` of a shown column position. */
  const colAt = (shown: number) => shownCols[shown]?.i ?? 0;

  const copy = useCallback(
    (header: boolean) => {
      if (!sel || !rowCount) return;
      const b = selectionBounds(sel);
      const cols = shownCols.slice(b.c0, b.c1 + 1);
      if (!cols.length || b.r1 >= rowCount) return;
      const project = (r: number) => {
        const row = rowAt(r);
        return cols.map(({ i }) => row[i]);
      };
      const selected = cols.map((x) => x.c);
      if (!sqlClipboard) {
        const s = { anchor: { row: b.r0, col: 0 }, focus: { row: b.r1, col: cols.length - 1 } };
        void backend.writeClipboard(selectionTsv(s, selected, project, header, nullText));
        return;
      }
      const data = gridClipboard(selected, Array.from({ length: b.r1 - b.r0 + 1 }, (_, i) => project(b.r0 + i)), header);
      if (!data) return onToast?.(t("db.grid.copyCut"));
      void writeGridClipboard(data).catch(() => onToast?.(t("db.grid.copyFailed")));
    },
    [sel, rowCount, shownCols, rowAt, nullText, sqlClipboard, onToast, t]
  );

  const selectedRows = (): number[] => {
    if (!sel) return [];
    const b = selectionBounds(sel);
    const out: number[] = [];
    for (let r = b.r0; r <= b.r1; r++) out.push(r);
    return out;
  };

  const applyBatch = async (selection: Selection, input: GridInput) => {
    if (!onEditBatch) return;
    const plan = planGridEdit(selection, input, rowCount, shownCols);
    if ("error" in plan) {
      onToast?.(t(`db.grid.${plan.error}`));
      return;
    }
    const { batch } = plan;
    const skipped = rowState ? batch.values.reduce((n, _, i) => n + Number(!!rowState(batch.row + i)?.deleted), 0) : 0;
    if (skipped === batch.values.length) {
      onToast?.(t("db.grid.deletedRow"));
      return;
    }
    if (batch.values.length > 1) {
      const keys = batch.columns.map((i) => columns[i].name).filter((name) =>
        keyColumns.includes(name) || columnInfo?.get(name)?.indexes.some((ix) => ix.role !== "index")
      );
      if (keys.length && !(await confirmAsk(t("db.grid.fillKeys", { columns: keys.join(", ") })))) return;
    }
    if (!scroll.current || target.current.onEditBatch !== onEditBatch || target.current.rowCount !== rowCount) return;
    onEditBatch(batch);
    if (plan.selection !== selection && target.current.sel === selection) {
      setSel(plan.selection);
      onToast?.(t("db.grid.pastedBlock", { rows: batch.values.length - skipped, cols: batch.columns.length }));
    }
  };

  const pasteFromMenu = async () => {
    const data = await readGridClipboard().catch(() => null);
    if (!sel || target.current.sel !== sel || target.current.editing || target.current.onEditBatch !== onEditBatch) return;
    if (!data) return onToast?.(t("db.grid.pasteShortcut"));
    void applyBatch(sel, data);
  };

  const startEdit = (p: CellPos, initial?: string) => {
    if (!shownCols[p.col] || p.row < 0 || p.row >= rowCount) return;
    if (!onEdit) {
      onOpenCell?.(p.row, colAt(p.col));
      return;
    }
    // Snapshot only for overtyping. Enter, F2 and double-click always edit one cell.
    const fill = initial !== undefined && onEditBatch && sel ? sel : undefined;
    if (onEditBatch && rowState?.(p.row)?.deleted && (!fill || fill.anchor.row === fill.focus.row)) {
      onToast?.(t("db.grid.deletedRow"));
      return;
    }
    if (onEditBatch && initial === undefined && isCut(rowAt(p.row)[colAt(p.col)])) {
      onToast?.(t("db.cell.cut"));
      return;
    }
    scrollIntoView(p);
    setEditing({ pos: p, text: initial ?? editText(rowAt(p.row)[colAt(p.col)]), fill });
  };

  const finishEdit = (text: string, reason: EditEnd) => {
    setEditing(null);
    if (reason !== "blur") scroll.current?.focus({ preventScroll: true });
    if (!editing || !onEdit || reason === "cancel") return;
    const setNull = reason === "null";
    if (editing.fill) {
      void applyBatch(editing.fill, { fill: setNull ? null : text });
    } else {
      const col = colAt(editing.pos.col);
      onEdit(editing.pos.row, col, setNull ? null : rawEdit ? text : parseEditInput(text, columns[col].kind));
    }
  };

  // ---- Search: every cell of the source (or the grid) whose text contains the query.
  const [search, setSearch] = useState<{ open: boolean; query: string; caseSensitive: boolean; wholeCell: boolean }>({ open: false, query: "", caseSensitive: false, wholeCell: false });
  const [activeQuery, setActiveQuery] = useState("");
  useEffect(() => {
    const id = window.setTimeout(() => setActiveQuery(search.open ? search.query : ""), 150);
    return () => window.clearTimeout(id);
  }, [search.query, search.open]);
  const searchInput = useRef<HTMLInputElement>(null);
  const source: GridSearchSource = searchSource ?? { rowCount, rowAt, base: 0, show: (r) => r };
  const sourceRef = useRef(source);
  sourceRef.current = source;
  const shownKey = shownCols.map((x) => x.i).join(",");
  const found = useMemo(
    () =>
      searchCells(sourceRef.current.rowCount, sourceRef.current.rowAt, shownCols.map((x) => x.i), activeQuery, {
        caseSensitive: search.caseSensitive,
        wholeCell: search.wholeCell,
      }),
    // The rows are read through the ref: a reload (new columns), new rows or another page recompute.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [activeQuery, search.caseSensitive, search.wholeCell, shownKey, columns, source.rowCount]
  );
  const [current, setCurrent] = useState(-1);
  const hits = useMemo(() => new Set(found.matches.map((m) => `${m.row}:${m.col}`)), [found]);
  const currentMatch = current >= 0 ? found.matches[current] : undefined;

  const openSearch = () => {
    setSearch((s) => ({ ...s, open: true }));
    requestAnimationFrame(() => {
      searchInput.current?.focus();
      searchInput.current?.select();
    });
  };
  const closeSearch = () => {
    setSearch((s) => ({ ...s, open: false }));
    scroll.current?.focus({ preventScroll: true });
  };
  const goMatch = (i: number) => {
    const m = found.matches[i];
    if (!m) return;
    setCurrent(i);
    const local = sourceRef.current.show(m.row);
    setJump({ pos: { row: local, col: m.col }, focus: false, key: Date.now() });
  };
  /** The match nearest the selected cell (in source rows), else the first. */
  const fromSelection = (forward: boolean) => {
    const n = found.matches.length;
    const from = sel ? { row: source.base + sel.focus.row, col: sel.focus.col } : null;
    let i = nearestMatch(found.matches, from);
    if (!forward && from) {
      const m = found.matches[i];
      if (m.row > from.row || (m.row === from.row && m.col >= from.col)) i = (i - 1 + n) % n;
    }
    return i;
  };
  const step = (forward: boolean) => {
    const n = found.matches.length;
    if (!n) return;
    goMatch(current < 0 ? fromSelection(forward) : (current + (forward ? 1 : -1) + n) % n);
  };
  // New matches: the one at (or after) the selected cell shows as the query is typed.
  useEffect(() => {
    if (search.open && activeQuery && found.matches.length) goMatch(fromSelection(true));
    else setCurrent(-1);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [found]);

  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const open = () => openSearch();
    el.addEventListener(GRID_FIND_EVENT, open);
    return () => el.removeEventListener(GRID_FIND_EVENT, open);
  });

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (editing || e.nativeEvent.isComposing || e.keyCode === 229) return;
    const ctrl = e.ctrlKey || e.metaKey;
    if (ctrl && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "f") {
      e.preventDefault();
      e.stopPropagation();
      openSearch();
      return;
    }
    if (e.key === "F3") {
      e.preventDefault();
      if (search.query) step(!e.shiftKey);
      else openSearch();
      return;
    }
    if (e.key === "Escape" && search.open) {
      e.preventDefault();
      closeSearch();
      return;
    }
    if (ctrl && e.key.toLowerCase() === "c") {
      e.preventDefault();
      copy(e.shiftKey);
      return;
    }
    if (ctrl && e.key.toLowerCase() === "a") {
      e.preventDefault();
      if (rowCount && shownCols.length) setSel({ anchor: { row: 0, col: 0 }, focus: { row: rowCount - 1, col: shownCols.length - 1 } });
      return;
    }
    if (!sel || !shownCols.length || !rowCount) return;
    if (onEditBatch && ctrl && e.shiftKey && e.key.toLowerCase() === "n") {
      e.preventDefault();
      void applyBatch(sel, { fill: null });
      return;
    }
    if (e.key === "Enter" || e.key === "F2") {
      e.preventDefault();
      startEdit(sel.focus);
      return;
    }
    if (onEdit && (e.key === "Delete" || e.key === "Backspace") && !ctrl) {
      e.preventDefault();
      if (onEditBatch) {
        void applyBatch(sel, e.shiftKey ? { fill: null } : { clear: true });
        return;
      }
      const b = selectionBounds(sel);
      for (let r = b.r0; r <= b.r1; r++) for (let c = b.c0; c <= b.c1; c++) onEdit(r, colAt(c), e.shiftKey ? null : "");
      return;
    }
    const page = Math.max(1, Math.floor((vp.height - head) / ROW_HEIGHT));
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
    // Moving focus blurs the current editor, which owns its value and commits once.
    scroll.current?.focus({ preventScroll: true });
    if (e.button !== 0) {
      if (!inSelection(sel, p.row, p.col)) setSel({ anchor: p, focus: p });
      return;
    }
    down.current = p;
    setSel(e.shiftKey && sel ? { anchor: sel.anchor, focus: p } : { anchor: p, focus: p });
  };
  /** The drag started on a row number: it selects whole rows. */
  const rowDrag = useRef(false);
  const onRowDown = (e: React.MouseEvent, r: number) => {
    if (!shownCols.length) return;
    scroll.current?.focus({ preventScroll: true });
    if (e.button === 0) rowDrag.current = true;
    setSel(selectRows(sel, r, shownCols.length - 1, e.button !== 0 ? "menu" : e.shiftKey ? "extend" : "click"));
  };
  const onRowEnter = (r: number) => {
    if (rowDrag.current) setSel((s) => selectRows(s, r, shownCols.length - 1, "extend"));
  };
  const onCellEnter = (p: CellPos) => {
    if (rowDrag.current) onRowEnter(p.row);
    else if (down.current) setSel((s) => (s ? { anchor: s.anchor, focus: p } : s));
  };

  const copyRowsJson = (rows: number[]) => void backend.writeClipboard(rowsJson(columns, rows.map((r) => rowAt(r))));
  const menu = (e: React.MouseEvent, p: CellPos) => {
    e.preventDefault();
    const col = colAt(p.col);
    const items: MenuItem[] = [
      { label: t("db.grid.copy"), onClick: () => copy(false) },
      { label: t("db.grid.copyWithHeader"), onClick: () => copy(true) },
      { label: t("db.grid.copyJson"), onClick: () => copyRowsJson(selectedRows()) },
      { label: t("db.grid.viewCell"), onClick: () => onOpenCell?.(p.row, col) },
      { label: pinned === p.row ? t("db.grid.unfreezeRow") : t("db.grid.freezeRow"), onClick: () => togglePinnedRow(p.row) },
      { label: t("db.grid.find"), shortcut: "Ctrl+F", onClick: openSearch },
    ];
    if (onEditBatch && sel) {
      items.push(
        { type: "separator" },
        { label: t("db.menu.paste"), shortcut: "Ctrl+V", onClick: () => void pasteFromMenu() },
        { label: t("db.grid.setNull"), shortcut: "Shift+Delete", onClick: () => void applyBatch(sel, { fill: null }) }
      );
    } else if (onEdit) {
      items.push({ type: "separator" }, { label: t("db.grid.setNull"), onClick: () => onEdit(p.row, col, null) });
    }
    const extra = extraMenu?.(p.row, col, selectedRows()) ?? [];
    if (extra.length) items.push({ type: "separator" }, ...extra);
    openMenu(e, items);
  };

  // ---- Column commands (header menu, chooser).
  /** Keeps a row at the top below the header (or releases it). */
  const togglePinnedRow = (r: number) => setPinnedRow((cur) => (cur === r ? null : r));
  const openRowMenu = (e: React.MouseEvent, r: number) => {
    e.preventDefault();
    const rows = selectedRows();
    const extra = rowMenu?.(rows) ?? [];
    openMenu(e, [
      { label: t("db.grid.copyRows", { count: rows.length }), shortcut: "Ctrl+C", onClick: () => copy(false) },
      { label: t("db.grid.copyWithHeader"), onClick: () => copy(true) },
      { label: t("db.grid.copyJson"), onClick: () => copyRowsJson(rows) },
      ...(extra.length ? [{ type: "separator" } as MenuItem, ...extra] : []),
      { type: "separator" },
      { label: pinned === r ? t("db.grid.unfreezeRow") : t("db.grid.freezeRow"), onClick: () => togglePinnedRow(r) },
    ]);
  };
  const setHidden = (name: string, hide: boolean) => {
    changeLayout((l) => {
      const set = new Set(l.hidden);
      if (hide) set.add(name);
      else set.delete(name);
      return { ...l, hidden: [...set] };
    });
    setSel(null);
    setEditing(null);
  };
  /** Freezes a column at the left (or releases it). */
  const setFrozen = (name: string, on: boolean) => {
    changeLayout((l) => {
      const set = new Set(l.frozen);
      if (on) set.add(name);
      else set.delete(name);
      return { ...l, frozen: [...set] };
    });
    setSel(null);
    setEditing(null);
  };
  const [chooser, setChooser] = useState(false);

  /** The header menu: sort, the caller's items, and the column's visibility and width. */
  const openHeaderMenu = (e: React.MouseEvent, name: string) => {
    e.preventDefault();
    hideCard(0);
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
    const i = colIndex.get(name);
    if (items.length) items.push({ type: "separator" });
    items.push(
      { label: t("db.grid.hideColumn"), disabled: shownCols.length <= 1, onClick: () => setHidden(name, true) },
      { label: t("db.grid.columnsMenu"), onClick: () => setChooser(true) }
    );
    if (layout.hidden.some((n) => colIndex.has(n))) items.push({ label: t("db.grid.showAll"), onClick: () => changeLayout((l) => ({ ...l, hidden: [] })) });
    items.push({
      label: t("db.grid.width"),
      children: [
        { label: t("db.grid.fitColumn"), onClick: () => i !== undefined && setWidths([[name, fitWidth(i)]]) },
        { label: t("db.grid.shrinkColumn"), onClick: () => setWidths([[name, MIN_COL_SHRINK]]) },
        { type: "separator" },
        { label: t("db.grid.fitAll"), onClick: () => setWidths(shownCols.map(({ c, i: k }) => [c.name, fitWidth(k)])) },
        { label: t("db.grid.shrinkAll"), onClick: () => setWidths(shownCols.map(({ c }) => [c.name, MIN_COL_SHRINK])) },
        { label: t("db.grid.resetWidths"), disabled: !Object.keys(layout.widths).length, onClick: () => changeLayout((l) => ({ ...l, widths: {} })) },
      ],
    });
    items.push({ label: frozenSet.has(name) ? t("db.grid.unfreezeColumn") : t("db.grid.freezeColumn"), onClick: () => setFrozen(name, !frozenSet.has(name)) });
    if (layout.order.length || layout.hidden.length || Object.keys(layout.widths).length || layout.frozen.length) {
      items.push({ label: t("db.grid.resetLayout"), onClick: () => changeLayout(() => EMPTY_LAYOUT) });
    }
    if (columnInfo && onShowNotes) items.push({ type: "separator" }, { label: t("db.grid.showComments"), checked: showNotes, onClick: () => onShowNotes(!showNotes) });
    openMenu(e, items);
  };

  // ---- Column resize and drag (window listeners, read through refs).
  const resizing = useRef<{ name: string; x: number; w: number } | null>(null);
  const dragging = useRef<{ from: number; x: number; active: boolean; to: number } | null>(null);

  // ---- Hover card of a header (name, type, comment, indexes): shown after a pause, kept while the pointer is on it.
  const [card, setCard] = useState<{ name: string; x: number; y: number; above: number } | null>(null);
  const cardTimer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(cardTimer.current), []);
  const showCard = (name: string, el: HTMLElement) => {
    window.clearTimeout(cardTimer.current);
    if (resizing.current || dragging.current) return;
    const open = () => {
      if (resizing.current || dragging.current) return;
      const r = el.getBoundingClientRect();
      setCard({ name, x: r.left, y: r.bottom + 4, above: r.top - 4 });
    };
    // Moving from one header to the next switches the card at once.
    if (card) open();
    else cardTimer.current = window.setTimeout(open, 450);
  };
  const hideCard = (delay = 150) => {
    window.clearTimeout(cardTimer.current);
    if (delay) cardTimer.current = window.setTimeout(() => setCard(null), delay);
    else setCard(null);
  };
  const [dragView, setDragView] = useState<{ from: number; to: number } | null>(null);
  const geom = useRef({ offsets, gutter, shownCols, order, frozenCount });
  geom.current = { offsets, gutter, shownCols, order, frozenCount };
  useEffect(() => {
    const move = (e: MouseEvent) => {
      const r = resizing.current;
      if (r) {
        const w = Math.max(MIN_COL_SHRINK, r.w + e.clientX - r.x);
        changeLayout((l) => ({ ...l, widths: { ...l.widths, [r.name]: w } }), false);
        return;
      }
      const d = dragging.current;
      const el = scroll.current;
      if (!d || !el) return;
      if (!d.active && Math.abs(e.clientX - d.x) < 5) return;
      d.active = true;
      const rect = el.getBoundingClientRect();
      const g = geom.current;
      const fromFrozen = d.from < g.frozenCount;
      // Scrolls along near the edges (frozen columns don't scroll).
      if (!fromFrozen) {
        if (e.clientX < rect.left + g.gutter + 24) el.scrollLeft -= 20;
        else if (e.clientX > rect.right - 24) el.scrollLeft += 20;
      }
      // Frozen cells sit still on the left; the others moved by scrollLeft.
      const colX = e.clientX - rect.left - g.gutter + (fromFrozen ? 0 : el.scrollLeft);
      let to = dropIndex(g.offsets, colX);
      // Frozen columns move only among themselves, scrolling ones stay after them.
      to = fromFrozen ? Math.max(0, Math.min(g.frozenCount, to)) : Math.max(g.frozenCount, Math.min(g.shownCols.length, to));
      d.to = to;
      setDragView({ from: d.from, to: d.to });
    };
    const up = () => {
      if (resizing.current) {
        resizing.current = null;
        persist(layoutRef.current);
      }
      const d = dragging.current;
      dragging.current = null;
      if (d?.active) {
        setDragView(null);
        const g = geom.current;
        if (d.to !== d.from && d.to !== d.from + 1 && g.shownCols[d.from]) {
          const visible = g.shownCols.map((x) => x.c.name);
          const next = reorderShown(g.order, visible, d.from, d.to);
          if (next !== g.order) {
            changeLayout((l) => ({ ...l, order: next }));
            setSel(null);
            setEditing(null);
          }
        }
      }
      down.current = null;
      rowDrag.current = false;
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
    return () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [layoutKey]);

  const rowClass = (r: number, st: GridRowState | undefined) => `db-row ${st?.deleted ? "deleted" : ""} ${st?.inserted ? "inserted" : ""} ${r % 2 ? "odd" : ""}`;

  const rownum = (r: number, st: GridRowState | undefined) => (
    <div
      className="db-rownum"
      style={{ width: gutter }}
      onMouseDown={(e) => onRowDown(e, r)}
      onMouseEnter={() => onRowEnter(r)}
      onContextMenu={(e) => openRowMenu(e, r)}
    >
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
  );

  /** A body cell at display column `c`; `dx` shifts it where the container doesn't start at the gutter. */
  const renderCell = (r: number, c: number, cells: Cell[], st: GridRowState | undefined, srcRow: number, dx = 0) => {
    const { c: col, i } = shownCols[c];
    const v = cells[i];
    const selected = inSelection(sel, r, c);
    const focus = sel?.focus.row === r && sel.focus.col === c;
    const isEditing = editing?.pos.row === r && editing.pos.col === c;
    const hit = hits.size > 0 && hits.has(`${srcRow}:${c}`);
    const cls = [
      "db-cell",
      v === null ? "is-null" : `k-${cellKind(col.kind, v)}`,
      col.kind === "number" ? "is-num" : "",
      selected ? "selected" : "",
      focus ? "focus" : "",
      st?.changed?.has(col.name) ? "changed" : "",
      hit ? (currentMatch && currentMatch.row === srcRow && currentMatch.col === c ? "search-current" : "search-hit") : "",
    ].join(" ");
    return (
      <div
        key={c}
        className={cls}
        style={{ left: dx + offsets[c], width: offsets[c + 1] - offsets[c] }}
        onMouseDown={(e) => onCellDown(e, { row: r, col: c })}
        onMouseEnter={() => onCellEnter({ row: r, col: c })}
        onDoubleClick={() => {
          if (!onCellDoubleClick?.(r, colAt(c))) startEdit({ row: r, col: c });
        }}
        onContextMenu={(e) => menu(e, { row: r, col: c })}
      >
        {isEditing ? <CellEditor text={editing.text} onDone={finishEdit} /> : v === null ? nullText : cellText(v)}
      </div>
    );
  };

  const renderHeaderCell = ({ c }: { c: DbColumn }, ci: number) => {
    const s = sort.findIndex(([name]) => name === c.name);
    const note = notesOn ? noteLine(columnInfo?.get(c.name)?.comment ?? "") : "";
    return (
      <div
        key={c.name}
        className={`db-hcell ${dragView?.from === ci ? "dragging" : ""}`}
        style={{ left: offsets[ci], width: offsets[ci + 1] - offsets[ci], height: head }}
        title={columnInfo ? undefined : `${c.name}${c.dbType ? ` · ${c.dbType}` : ""}`}
        onMouseEnter={columnInfo ? (e) => showCard(c.name, e.currentTarget) : undefined}
        onMouseLeave={columnInfo ? () => hideCard() : undefined}
        onMouseDown={(e) => {
          hideCard(0);
          if (e.button !== 0) return;
          e.preventDefault();
          scroll.current?.focus({ preventScroll: true });
          dragging.current = { from: ci, x: e.clientX, active: false, to: ci };
        }}
        onDoubleClick={() => onHeaderDoubleClick?.(c.name)}
        onContextMenu={(e) => openHeaderMenu(e, c.name)}
      >
        <span className="db-hline">
          {keyColumns.includes(c.name) && <KeyRound size={11} className="db-key-icon" />}
          <span className="db-hname">{c.name}</span>
          {c.dbType && <span className={`db-htype k-${c.kind}`}>{c.dbType}</span>}
          {s >= 0 && (sort[s][1] ? <ArrowDown size={11} /> : <ArrowUp size={11} />)}
        </span>
        {note && <span className="db-hnote">{note}</span>}
        <span
          className="db-hresize"
          title={t("db.grid.resizeTip")}
          onClick={(e) => e.stopPropagation()}
          onDoubleClick={(e) => {
            e.stopPropagation();
            // Double-click fits the content; a column already that wide collapses.
            const i = colIndex.get(c.name);
            if (i === undefined) return;
            const fit = fitWidth(i);
            setWidths([[c.name, Math.abs(widthOf(c.name) - fit) <= 1 ? MIN_COL_SHRINK : fit]]);
          }}
          onMouseDown={(e) => {
            e.stopPropagation();
            e.preventDefault();
            hideCard(0);
            resizing.current = { name: c.name, x: e.clientX, w: offsets[ci + 1] - offsets[ci] };
          }}
        />
      </div>
    );
  };

  const frozenCols = shownCols.slice(0, frozenCount);
  const scrollCols = shownCols.slice(frozenCount);
  const rowIndexes = renderIndexes(range.rows, rowCount, editing?.pos.row);
  const renderedScroll = renderIndexes(range.cols, scrollCols.length, editing && editing.pos.col >= frozenCount ? editing.pos.col - frozenCount : undefined);

  const rows: React.ReactNode[] = [];
  const frozenRows: React.ReactNode[] = [];
  for (const r of rowIndexes) {
    const cells = rowAt(r);
    const st = rowState?.(r);
    const srcRow = source.base + r;
    rows.push(
      <div key={r} className={rowClass(r, st)} style={{ top: head + r * ROW_HEIGHT, width: total + gutter }}>
        {rownum(r, st)}
        <div className="db-row-cells" style={{ left: gutter }}>
          {renderedScroll.map((k) => renderCell(r, frozenCount + k, cells, st, srcRow))}
        </div>
      </div>
    );
    if (frozenCount > 0) {
      // Frozen columns sit over the scrolling ones (sticky at the left), one row per visible row.
      frozenRows.push(
        <div key={r} className={rowClass(r, st)} style={{ top: r * ROW_HEIGHT, width: frozenWidth }}>
          {frozenCols.map((_, c) => renderCell(r, c, cells, st, srcRow))}
        </div>
      );
    }
  }

  /** The row kept below the header: the pinned columns stick to the left inside it too. */
  let pinnedNode: React.ReactNode = null;
  if (pinned !== null) {
    const r = pinned;
    const cells = rowAt(r);
    const st = rowState?.(r);
    const srcRow = source.base + r;
    const pinnedActive = editing?.pos.row === r && editing.pos.col >= frozenCount ? editing.pos.col - frozenCount : undefined;
    pinnedNode = (
      <div
        className={`db-pinned-row ${st?.deleted ? "deleted" : ""} ${st?.inserted ? "inserted" : ""} ${r % 2 ? "odd" : ""}`}
        style={{ top: head, height: ROW_HEIGHT, width: total + gutter }}
      >
        {rownum(r, st)}
        {frozenCount > 0 && (
          <div className="db-pinned-cols" style={{ left: gutter, width: frozenWidth, height: ROW_HEIGHT }}>
            {frozenCols.map((_, c) => renderCell(r, c, cells, st, srcRow))}
          </div>
        )}
        {renderIndexes(range.cols, scrollCols.length, pinnedActive).map((k) => renderCell(r, frozenCount + k, cells, st, srcRow, gutter))}
      </div>
    );
  }

  const count = found.matches.length;
  const counter = !activeQuery ? "" : count === 0 ? t("search.noResults") : `${current >= 0 ? current + 1 : "?"}/${count}${found.capped ? "+" : ""}`;
  const hiddenCount = choosable.filter((n) => userHidden.has(n)).length;

  return (
    <div ref={box} className="db-grid-box" style={{ "--db-head-h": `${head}px`, "--db-pin-h": `${pinned !== null ? ROW_HEIGHT : 0}px` } as React.CSSProperties}>
      <div ref={scroll} className={`db-grid ${dragView ? "is-dragging" : ""}`} tabIndex={0} onKeyDown={onKeyDown} onPaste={(e) => {
        if (!onEditBatch || editing || !sel || e.target !== e.currentTarget) return;
        e.preventDefault();
        const paste = e.clipboardData.getData("text/plain");
        const html = !paste || paste.includes("NULL") ? e.clipboardData.getData("text/html") : undefined;
        void applyBatch(sel, withCopiedCell({ paste, html }));
      }} onScroll={(e) => {
        const el = e.currentTarget;
        if (card) hideCard(0);
        if (viewportFrame.current !== null) return;
        viewportFrame.current = requestAnimationFrame(() => {
          viewportFrame.current = null;
          updateViewport(el);
        });
      }}>
        <div className="db-grid-canvas" style={{ height: head + rowCount * ROW_HEIGHT, width: total + gutter }}>
          <div className="db-head" style={{ width: total + gutter, height: head }}>
            <div
              className="db-rownum db-corner"
              style={{ width: gutter, height: head }}
              onMouseDown={() => rowCount && shownCols.length && setSel({ anchor: { row: 0, col: 0 }, focus: { row: rowCount - 1, col: shownCols.length - 1 } })}
            >
              {choosable.length > 0 && (
                <button
                  type="button"
                  className={`db-corner-btn ${hiddenCount ? "active" : ""}`}
                  title={hiddenCount ? t("db.grid.columnsHidden", { count: hiddenCount }) : t("db.grid.columnsMenu")}
                  onMouseDown={(e) => e.stopPropagation()}
                  onClick={() => setChooser((v) => !v)}
                >
                  <Columns3 size={12} />
                </button>
              )}
            </div>
            {frozenCount > 0 && (
              <div className="db-frozen-head" style={{ left: gutter, width: frozenWidth, height: head }}>
                {frozenCols.map((x, c) => renderHeaderCell(x, c))}
                {dragView && dragView.to <= frozenCount && (
                  <div className="db-drop-mark" style={{ left: (offsets[dragView.to] ?? frozenWidth) - 1, height: head }} />
                )}
              </div>
            )}
            <div className="db-row-cells" style={{ left: gutter }}>
              {scrollCols.slice(range.cols[0], range.cols[1]).map((x, k) => renderHeaderCell(x, frozenCount + range.cols[0] + k))}
              {dragView && (frozenCount === 0 || dragView.to > frozenCount) && (
                <div className="db-drop-mark" style={{ left: (offsets[dragView.to] ?? total) - 1, height: Math.min(head + rowCount * ROW_HEIGHT, vp.height) }} />
              )}
            </div>
          </div>
          {frozenCount > 0 && (
            <div className="db-frozen-body" style={{ left: gutter, width: frozenWidth }}>
              {frozenRows}
            </div>
          )}
          {pinnedNode}
          {rows}
        </div>
        {rowCount === 0 && <div className="db-grid-empty">{emptyText ?? t("db.grid.empty")}</div>}
        {shownCols.length === 0 && columns.length > 0 && <div className="db-grid-empty">{t("db.grid.allHidden")}</div>}
      </div>

      {card && columnInfo && (
        <HeaderCard
          name={card.name}
          info={columnInfo.get(card.name)}
          fallbackType={columns[colIndex.get(card.name) ?? -1]?.dbType ?? ""}
          at={card}
          onEnter={() => window.clearTimeout(cardTimer.current)}
          onLeave={() => hideCard()}
        />
      )}

      {search.open && (
        <div className="db-grid-search terminal-search-bar" onMouseDown={(e) => e.stopPropagation()}>
          <Search size={13} className="muted-icon" />
          <input
            ref={searchInput}
            type="text"
            placeholder={t("db.grid.findPlaceholder")}
            value={search.query}
            onChange={(e) => setSearch((s) => ({ ...s, query: e.target.value }))}
            onKeyDown={(e) => {
              e.stopPropagation();
              const ctrl = e.ctrlKey || e.metaKey;
              if (e.key === "Enter" || e.key === "F3") step(!e.shiftKey);
              else if (e.key === "Escape") closeSearch();
              else if (ctrl && e.key.toLowerCase() === "f") e.currentTarget.select();
              else if (e.altKey && e.key.toLowerCase() === "c") setSearch((s) => ({ ...s, caseSensitive: !s.caseSensitive }));
              else if (e.altKey && e.key.toLowerCase() === "w") setSearch((s) => ({ ...s, wholeCell: !s.wholeCell }));
              else return;
              e.preventDefault();
            }}
          />
          <button type="button" className={`search-opt ${search.caseSensitive ? "on" : ""}`} title={t("search.caseSensitive")} onClick={() => setSearch((s) => ({ ...s, caseSensitive: !s.caseSensitive }))}>
            Aa
          </button>
          <button type="button" className={`search-opt ${search.wholeCell ? "on" : ""}`} title={t("db.grid.wholeCell")} onClick={() => setSearch((s) => ({ ...s, wholeCell: !s.wholeCell }))}>
            [ ]
          </button>
          <span className={`search-count ${activeQuery && count === 0 ? "none" : ""}`} title={searchSource ? t("db.grid.findScope") : undefined}>
            {counter}
          </span>
          <button type="button" className="icon-btn-xs" onClick={() => step(false)} disabled={!count} title={`${t("pane.prev")} (Shift+Enter)`}>
            <ChevronUp size={14} />
          </button>
          <button type="button" className="icon-btn-xs" onClick={() => step(true)} disabled={!count} title={`${t("pane.next")} (Enter)`}>
            <ChevronDown size={14} />
          </button>
          <button type="button" className="icon-btn-xs" onClick={closeSearch} title={t("db.grid.findClose")}>
            <X size={14} />
          </button>
        </div>
      )}

      {chooser && (
        <ColumnChooser
          names={choosable}
          hidden={userHidden}
          onToggle={(n, show) => setHidden(n, !show)}
          onSetAll={(show) => changeLayout((l) => ({ ...l, hidden: show ? l.hidden.filter((n) => !choosable.includes(n)) : [...new Set([...l.hidden, ...choosable.slice(1)])] }))}
          onReset={() => changeLayout(() => EMPTY_LAYOUT)}
          onReveal={(n) => {
            const k = shownCols.findIndex((x) => x.c.name === n);
            if (k >= 0) setJump({ pos: { row: Math.min(sel?.focus.row ?? 0, Math.max(0, rowCount - 1)), col: k }, focus: true, key: Date.now() });
          }}
          onClose={() => setChooser(false)}
        />
      )}
    </div>
  );
};

/** The column list: show / hide each column, all at once, or go back to the defaults. */
const ColumnChooser: React.FC<{
  names: string[];
  hidden: Set<string>;
  onToggle: (name: string, show: boolean) => void;
  onSetAll: (show: boolean) => void;
  onReset: () => void;
  onReveal: (name: string) => void;
  onClose: () => void;
}> = ({ names, hidden, onToggle, onSetAll, onReset, onReveal, onClose }) => {
  const { t } = useTranslation();
  const [filter, setFilter] = useState("");
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const down = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node) && !(e.target as Element).closest?.(".db-corner-btn")) onClose();
    };
    window.addEventListener("mousedown", down);
    return () => window.removeEventListener("mousedown", down);
  }, [onClose]);
  const q = filter.trim().toLowerCase();
  const list = q ? names.filter((n) => n.toLowerCase().includes(q)) : names;
  const shown = names.filter((n) => !hidden.has(n)).length;
  return (
    <div
      ref={ref}
      className="db-col-chooser"
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.stopPropagation();
          onClose();
        }
      }}
    >
      <div className="db-col-chooser-head">
        <input autoFocus type="text" placeholder={t("db.grid.columnFilter")} value={filter} onChange={(e) => setFilter(e.target.value)} />
        <span className="db-col-chooser-count">
          {shown}/{names.length}
        </span>
      </div>
      <div className="db-col-chooser-list">
        {list.map((n) => {
          const on = !hidden.has(n);
          return (
            <label key={n} className="db-col-chooser-item" onDoubleClick={() => on && onReveal(n)} title={on ? t("db.grid.columnRevealTip") : undefined}>
              <input type="checkbox" checked={on} disabled={on && shown <= 1} onChange={(e) => onToggle(n, e.target.checked)} />
              <span>{n}</span>
            </label>
          );
        })}
        {list.length === 0 && <div className="db-tree-muted">{t("db.grid.columnNoMatch")}</div>}
      </div>
      <div className="db-col-chooser-foot">
        <button type="button" className="btn-ghost btn-xs" onClick={() => onSetAll(true)}>
          {t("db.grid.showAll")}
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={() => onSetAll(false)}>
          {t("db.grid.hideAll")}
        </button>
        <span className="db-spacer" />
        <button type="button" className="btn-ghost btn-xs" onClick={onReset} title={t("db.grid.resetLayoutTip")}>
          {t("db.grid.resetLayout")}
        </button>
      </div>
    </div>
  );
};

/** A header's hover card: the column's name, type, comment and indexes, with copy buttons (it stays while pointed at). */
const HeaderCard: React.FC<{
  name: string;
  info?: HeaderColumnInfo;
  fallbackType: string;
  at: { x: number; y: number; above: number };
  onEnter: () => void;
  onLeave: () => void;
}> = ({ name, info, fallbackType, at, onEnter, onLeave }) => {
  const { t } = useTranslation();
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ left: at.x, top: at.y, ready: false });
  const [copied, setCopied] = useState<string | null>(null);
  // Kept inside the window: shifted left at the right edge, above the header when there is no room below.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const w = el.offsetWidth;
    const h = el.offsetHeight;
    const left = Math.max(8, Math.min(at.x, window.innerWidth - w - 8));
    const top = at.y + h > window.innerHeight - 8 ? Math.max(8, at.above - h) : at.y;
    setPos({ left, top, ready: true });
  }, [at.x, at.y, at.above, name]);
  const copy = (key: string, text: string) => {
    void backend.writeClipboard(text);
    setCopied(key);
    window.setTimeout(() => setCopied((k) => (k === key ? null : k)), 1200);
  };
  const type = info?.type || fallbackType;
  const comment = info?.comment?.trim();
  const copyBtn = (key: string, text: string) => (
    <button type="button" className="db-hcard-copy" title={t("db.grid.copy")} onClick={() => copy(key, text)}>
      {copied === key ? <Check size={12} /> : <Copy size={12} />}
    </button>
  );
  return createPortal(
    <div
      ref={ref}
      className="db-hcard"
      style={{ left: pos.left, top: pos.top, visibility: pos.ready ? "visible" : "hidden" }}
      onMouseEnter={onEnter}
      onMouseLeave={onLeave}
    >
      <span className="db-hcard-k">{t("db.grid.cardName")}</span>
      <span className="db-hcard-v mono">{name}</span>
      {copyBtn("name", name)}
      {type && (
        <>
          <span className="db-hcard-k">{t("db.grid.cardType")}</span>
          <span className="db-hcard-v mono db-hcard-type">{type}</span>
          <span />
        </>
      )}
      {comment && (
        <>
          <span className="db-hcard-k">{t("db.grid.cardComment")}</span>
          <span className="db-hcard-v db-hcard-comment">{comment}</span>
          {copyBtn("comment", comment)}
        </>
      )}
      {info && info.indexes.length > 0 && (
        <>
          <span className="db-hcard-k">{t("db.grid.cardIndex")}</span>
          <span className="db-hcard-v db-hcard-indexes">
            {info.indexes.map((ix) => (
              <span key={ix.name} className={`db-hcard-index is-${ix.role}`} title={ix.name}>
                {ix.role === "primary" ? <KeyRound size={11} /> : <span className="db-hcard-hash">#</span>}
                {t(`db.grid.index_${ix.role}`)}
                {ix.columns.length > 1 && <span className="db-hcard-cols mono">({ix.columns.join(", ")})</span>}
              </span>
            ))}
          </span>
          <span />
        </>
      )}
    </div>,
    document.body
  );
};

const CellEditor: React.FC<{ text: string; onDone: (text: string, reason: EditEnd) => void }> = ({ text, onDone }) => {
  const [value, setValue] = useState(text);
  const ref = useRef<HTMLTextAreaElement>(null);
  const finished = useRef(false);
  const finish = (reason: EditEnd) => {
    if (finished.current) return;
    finished.current = true;
    onDone(ref.current?.value ?? value, reason);
  };
  useLayoutEffect(() => {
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
      onDoubleClick={(e) => e.stopPropagation()}
      onContextMenu={(e) => e.stopPropagation()}
      onBlur={() => finish("blur")}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.nativeEvent.isComposing || e.keyCode === 229) return;
        if (e.key === "Escape") finish("cancel");
        else if (e.key === "Enter" && !e.shiftKey && !e.altKey) {
          e.preventDefault();
          finish("commit");
        } else if (e.key === "Enter" && e.altKey) {
          e.preventDefault();
          setValue((v) => `${v}\n`);
        } else if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === "n") {
          e.preventDefault();
          finish("null");
        }
      }}
    />
  );
};
