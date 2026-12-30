import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Braces, Copy, Download, FileCode2, KeyRound, ListFilter, PanelRightOpen, Pencil, Play, Plus, RefreshCw, Save, Table2, Trash2, Undo2, Upload } from "lucide-react";
import { db } from "../services/db";
import { backend } from "../services/backend";
import type { Cell, DbInfo, TableRef } from "../types/db";
import { confirmAsk } from "../utils/confirm";
import type { FieldOption } from "./DbFieldPicker";
import {
  activeRules,
  invalidMongoRules,
  mongoFieldPaths,
  mongoSuggestion,
  newSortRule,
  rulesMongo,
  sortMongo,
  sortOrder,
  opArity,
  quickFilterOps,
  setSortDir,
  type FilterOp,
  type FilterNode,
  type SortRule,
  type Suggestion,
} from "../utils/dbFilter";
import { collapseField, docColumns, editedValue, expandedParent, fieldPath, getPath, isExpandable, quickRule, setPath, sortPairs } from "../utils/dbMongo";
import { loadDisplayPage, loadFetchSize, pageSlice, saveDisplayPage, saveFetchSize } from "../utils/dbRows";
import { loadMongoView, saveMongoView } from "../utils/dbRecent";
import { DbFilterPanel } from "./DbFilterPanel";
import { collectionRef } from "../utils/mongoShell";
import { DbMongoIndexes } from "./DbMongoIndexes";
import { JsonTree, extScalar, type JsonPath } from "./JsonTree";
import { DbSqlEditor } from "./DbSqlEditor";
import { DbResultGrid } from "./DbResultGrid";
import { DbExportDialog, DbModal, DbSqlPreviewDialog } from "./DbDialogs";
import { DbMongoImportDialog } from "./DbMongoImport";
import { DbLoading, DbPager } from "./DbPager";
import { DbHistoryInput } from "./DbHistoryInput";
import { useContextMenu, type MenuItem } from "./ContextMenu";

type Doc = Record<string, unknown>;

interface Props {
  paneId: string;
  info: DbInfo;
  collection: TableRef;
  visible: boolean;
  /** Opens the indexes view first (the tree's "indexes" item). */
  initialView?: "data" | "structure";
  onToast: (msg: string) => void;
  /** The query as shell text, opened in the query editor. */
  onQuery: (text: string) => void;
  /** Unsaved changes in the grid (closing the tab asks). */
  onDirty?: (dirty: boolean) => void;
  /** Where the grid's column layout is remembered (the session; the collection is added here). */
  layoutBase?: string;
}

/** Most documents one find fetches (the backend's FIND_MAX). */
const MAX_FIND = 100_000;

/** A document value as a grid cell (Extended JSON scalars as their text). */
export function asCell(v: unknown): Cell {
  if (v === undefined) return null;
  if (v === null || typeof v === "string" || typeof v === "number" || typeof v === "boolean") return v;
  const s = extScalar(v);
  if (s) return s.kind === "date" ? s.text.slice(9, -2) : s.text;
  return JSON.stringify(v);
}

/** A collection: find with filter / sort / projection, or an aggregation pipeline; documents can be edited. */
export const DbMongoTab: React.FC<Props> = ({ paneId, info, collection, visible, initialView, onToast, onQuery, onDirty, layoutBase }) => {
  const { t } = useTranslation();
  const openMenu = useContextMenu();
  const [mode, setMode] = useState<"find" | "aggregate">("find");
  const [filter, setFilter] = useState("");
  const [sort, setSort] = useState("");
  const [projection, setProjection] = useState("");
  const [pipeline, setPipeline] = useState('[\n  { "$match": {} },\n  { "$limit": 100 }\n]');
  /** Documents one find fetches (0: all, up to MAX_FIND), from \`skip\`. */
  const [skip, setSkip] = useState(0);
  const [limit, setLimit] = useState(() => Math.min(loadFetchSize(), MAX_FIND));
  const [pageSize, setPageSize] = useState(loadDisplayPage);
  const [pageIdx, setPageIdx] = useState(0);
  const [docs, setDocs] = useState<Doc[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [count, setCount] = useState<number | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [asTable, setAsTable] = useState(() => loadMongoView() === "table");
  /** The collection's statistics and indexes instead of its documents. */
  const [showIndexes, setShowIndexes] = useState(initialView === "structure");
  /** Table view: sub-documents shown as columns of their fields (double-click a cell). */
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [exporting, setExporting] = useState(false);
  const [importing, setImporting] = useState(false);
  /** Unsaved grid changes: index in `docs` → field (dotted path) → new value. */
  const [changes, setChanges] = useState<Map<number, Map<string, unknown>>>(() => new Map());
  /** Documents marked for deletion in the grid (indexes in `docs`). */
  const [removals, setRemovals] = useState<Set<number>>(() => new Set());
  const [savePreview, setSavePreview] = useState<{ statements: string[]; busy: boolean; error?: string } | null>(null);
  /** One value shown whole (the cell menu's "View whole value"). */
  const [valueView, setValueView] = useState<{ field: string; value: unknown } | null>(null);
  const [editing, setEditing] = useState<{ doc: Doc | null; text: string } | null>(null);
  const [detail, setDetail] = useState<Doc | null>(null);
  const [reloadKey, setReloadKey] = useState(0);
  /** Bumped by each new query (a reload after saving a document keeps the page). */
  const [queryKey, setQueryKey] = useState(0);
  const [panelOpen, setPanelOpen] = useState(false);
  const [rules, setRules] = useState<FilterNode[]>([]);
  const [sorts, setSorts] = useState<SortRule[]>([]);
  const [appliedPanel, setAppliedPanel] = useState("");
  /** The filter typed by hand (kept when the editor adds its conditions to it). */
  const typedFilter = useRef("");
  const panelFilter = useRef("");
  const ro = info.readOnly;

  /** The find running now (its id cancels it); a newer one makes older results stale. */
  const running = useRef<{ id: string; cancelled: boolean } | null>(null);
  const load = useCallback(async () => {
    const run = { id: `find-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`, cancelled: false };
    if (running.current) {
      running.current.cancelled = true;
      db.cancel(paneId, running.current.id);
    }
    running.current = run;
    setLoading(true);
    setError("");
    try {
      const res =
        mode === "find"
          ? await db.mongoFind(paneId, { database: collection.database, collection: collection.name, filter, sort, projection, skip, limit }, run.id)
          : await db.mongoAggregate(paneId, collection.database, collection.name, pipeline, 1000);
      if (running.current !== run) return;
      setDocs(res.docs);
      setHasMore(res.hasMore);
      setChanges(new Map());
      setRemovals(new Set());
    } catch (e) {
      if (running.current !== run) return;
      // A cancelled find keeps the documents shown before it.
      if (run.cancelled) onToast(t("db.run.cancelled"));
      else setError(String(e));
    } finally {
      if (running.current === run) {
        running.current = null;
        setLoading(false);
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [paneId, collection, mode, skip, limit, reloadKey, queryKey]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    setPageIdx(0);
  }, [mode, skip, limit, queryKey]);

  const apply = () => {
    setSkip(0);
    setCount(null);
    setQueryKey((k) => k + 1);
  };
  const cancelLoad = () => {
    const run = running.current;
    if (!run) return;
    run.cancelled = true;
    db.cancel(paneId, run.id);
  };

  const saveDoc = async () => {
    if (!editing) return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(editing.text);
    } catch (e) {
      onToast(t("db.mongo.badJson", { error: String(e) }));
      return;
    }
    try {
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new Error(t("db.mongo.badJson", { error: "{ }" }));
      // Sent as text: the backend keeps the order of the fields.
      if (editing.doc) await db.mongoWrite(paneId, collection.database, collection.name, { op: "replace", id: editing.doc._id, doc: editing.text });
      else await db.mongoWrite(paneId, collection.database, collection.name, { op: "insert", doc: editing.text });
      setEditing(null);
      setDetail(null);
      onToast(t("db.mongo.saved"));
      setReloadKey((k) => k + 1);
    } catch (e) {
      onToast(String(e));
    }
  };

  const remove = async (d: Doc) => {
    if (!(await confirmAsk(t("db.mongo.confirmDelete", { id: JSON.stringify(d._id) })))) return;
    try {
      await db.mongoWrite(paneId, collection.database, collection.name, { op: "delete", id: d._id });
      setDetail(null);
      setReloadKey((k) => k + 1);
    } catch (e) {
      onToast(String(e));
    }
  };

  const columns = useMemo(() => docColumns(docs, expanded), [docs, expanded]);
  // Fields seen so far stay offered in the editor when a filter matches few documents.
  const [knownFields, setKnownFields] = useState<FieldOption[]>([]);
  useEffect(() => {
    const paths = mongoFieldPaths(docs);
    setKnownFields((cur) => [...cur, ...paths.filter((c) => !cur.some((x) => x.name === c.name))]);
  }, [docs]);

  const paged = mode === "find";
  const slice = paged ? pageSlice(pageIdx, pageSize, docs.length) : { page: 0, start: 0, count: docs.length };
  const pageDocs = docs.slice(slice.start, slice.start + slice.count);

  /** The editor writes the find filter and sort (shown in the boxes, editable) and runs it. */
  const applyPanel = (r = rules, s = sorts) => {
    // A filter typed by hand stays, joined with the editor's conditions.
    if (filter.trim() && filter !== panelFilter.current) typedFilter.current = filter;
    const f = rulesMongo(r);
    let text = Object.keys(f).length ? JSON.stringify(f) : "";
    if (typedFilter.current) {
      try {
        const typed = JSON.parse(typedFilter.current);
        text = text ? JSON.stringify({ $and: [typed, f] }) : typedFilter.current;
      } catch {
        typedFilter.current = "";
      }
    }
    panelFilter.current = text;
    const so = sortMongo(s);
    setFilter(text);
    setSort(Object.keys(so).length ? JSON.stringify(so) : "");
    setAppliedPanel(JSON.stringify({ r, s }));
    setMode("find");
    apply();
  };

  /**
   * Runs what is typed in the boxes. The editor follows: its sort becomes the sort typed, and an
   * empty filter clears its conditions (a filter typed by hand leaves them shown as not applied).
   */
  const runTyped = (f = filter, so = sort) => {
    const pairs = sortPairs(so);
    let nextSorts = sorts;
    if (!so.trim() || pairs.length) {
      if (JSON.stringify(sortOrder(sorts)) !== JSON.stringify(pairs)) nextSorts = pairs.map(([c, desc]) => newSortRule(c, desc));
      setSorts(nextSorts);
    }
    let nextRules = rules;
    if (!f.trim()) {
      nextRules = [];
      setRules([]);
      typedFilter.current = "";
      panelFilter.current = "";
    }
    setAppliedPanel(JSON.stringify({ r: f.trim() && f === panelFilter.current ? nextRules : [], s: nextSorts }));
    apply();
  };

  const editable = !ro && mode === "find";
  /** A sub-document or array: its column is followed by columns of what it holds. */
  const toggleExpand = (field: string) => setExpanded((e) => (e.has(field) ? collapseField(e, field) : new Set([...e, field])));
  const expandableField = (field: string) => expanded.has(field) || docs.some((d) => isExpandable(getPath(d, field)));

  /** Double-click: a sub-document (or an expanded column) opens / closes; a value is edited. */
  const cellDoubleClick = (r: number, c: number): boolean => {
    const col = columns[c];
    if (!col) return true;
    const v = getPath(pageDocs[r], col.name);
    if (isExpandable(v) || expanded.has(col.name)) {
      toggleExpand(col.name);
      return true;
    }
    if (!editable) return true;
    if (col.name === "_id" || col.name.startsWith("_id.") || pageDocs[r]._id === undefined) {
      onToast(t("db.mongo.idReadOnly"));
      return true;
    }
    return false;
  };

  /** A value typed over a cell: written at once with $set, keeping its type. */
  const editCell = async (r: number, c: number, cell: Cell) => {
    const col = columns[c];
    const d = pageDocs[r];
    if (!col || !d || d._id === undefined || col.name === "_id") return;
    const before = getPath(d, col.name);
    const result = cell === null ? { value: null } : editedValue(before, String(cell));
    if ("error" in result) {
      onToast(t(`db.mongo.editError.${result.error}`, { field: col.name }));
      return;
    }
    const at = slice.start + r;
    const original = getPath(docs[at], col.name);
    setChanges((all) => {
      const next = new Map(all);
      const fields = new Map(next.get(at) ?? []);
      // Typed back to what it was: no longer a change.
      if (original !== undefined && JSON.stringify(result.value) === JSON.stringify(original)) fields.delete(col.name);
      else fields.set(col.name, result.value);
      if (fields.size) next.set(at, fields);
      else next.delete(at);
      return next;
    });
  };

  const pending = [...changes.values()].reduce((n, f) => n + f.size, 0) + removals.size;
  useEffect(() => {
    onDirty?.(pending > 0);
  }, [pending, onDirty]);

  /** A document with its unsaved changes. */
  const shownDoc = (at: number): Doc => {
    const ch = changes.get(at);
    let d = docs[at];
    if (ch) for (const [f, v] of ch) d = setPath(d, f, v);
    return d;
  };

  /** The commands saving the grid's changes: one updateOne per changed document, then the deletes. */
  const savePlan = () => {
    const ref = collectionRef(collection.name);
    const updates = [...changes.entries()]
      .filter(([at]) => !removals.has(at))
      .sort(([a], [b]) => a - b)
      .map(([at, fields]) => ({ at, id: docs[at]._id, set: Object.fromEntries(fields) }));
    const deletes = [...removals].sort((a, b) => a - b).map((at) => ({ at, id: docs[at]._id }));
    const statements = [
      ...updates.map((u) => `${ref}.updateOne({ "_id": ${JSON.stringify(u.id)} }, { "$set": ${JSON.stringify(u.set)} })`),
      ...deletes.map((d) => `${ref}.deleteOne({ "_id": ${JSON.stringify(d.id)} })`),
    ];
    return { updates, deletes, statements };
  };

  const saveChanges = async () => {
    if (!savePreview) return;
    setSavePreview({ ...savePreview, busy: true, error: undefined });
    const { updates, deletes } = savePlan();
    let saved = 0;
    for (const u of updates) {
      try {
        await db.mongoWrite(paneId, collection.database, collection.name, { op: "update", id: u.id, set: JSON.stringify(u.set) });
        saved++;
      } catch (e) {
        // What was written stays shown as saved; the rest stays pending.
        const doneAt = new Set(updates.slice(0, saved).map((x) => x.at));
        setDocs((all) => all.map((d, i) => (doneAt.has(i) ? shownDoc(i) : d)));
        setChanges((all) => new Map([...all].filter(([at]) => !doneAt.has(at))));
        setSavePreview((p) => p && { statements: savePlan().statements.slice(saved), busy: false, error: String(e) });
        return;
      }
    }
    for (const d of deletes) {
      try {
        await db.mongoWrite(paneId, collection.database, collection.name, { op: "delete", id: d.id });
        saved++;
      } catch (e) {
        setSavePreview(null);
        onToast(t("db.mongo.saveFailed", { count: saved, error: String(e) }));
        setReloadKey((k) => k + 1);
        return;
      }
    }
    setSavePreview(null);
    onToast(t("db.mongo.savedDocs", { count: saved }));
    setReloadKey((k) => k + 1);
  };

  const columnMenu = (field: string, value?: unknown): MenuItem[] => {
    const items: MenuItem[] = [];
    if (expanded.has(field)) items.push({ label: t("db.mongo.collapseField", { field }), onClick: () => toggleExpand(field) });
    else if (value === undefined ? expandableField(field) : isExpandable(value)) items.push({ label: t("db.mongo.expandField", { field }), onClick: () => toggleExpand(field) });
    const parent = expandedParent(field, expanded);
    if (parent) items.push({ label: t("db.mongo.collapseField", { field: parent }), onClick: () => toggleExpand(parent) });
    if (expanded.size) items.push({ label: t("db.mongo.collapseAll"), onClick: () => setExpanded(new Set()) });
    return items.length ? [...items, { type: "separator" }] : [];
  };

  /** The header menu sorts by the field at once (and shows in the editor). */
  const sortBy = (field: string, dir: "asc" | "desc" | null, add: boolean) => {
    const current = sortPairs(sort).map(([c, desc]) => newSortRule(c, desc));
    const next = setSortDir(current, field, dir, add);
    setSorts(next);
    applyPanel(rules, next);
  };

  /** "Filter by this value": a condition added to the editor and run. */
  const filterBy = (field: string, value: unknown, op: FilterOp) => {
    const next: FilterNode[] = [...rules, quickRule(field, value, op)];
    setRules(next);
    applyPanel(next, sorts);
  };

  const fieldMenu = (field: string, value: unknown): MenuItem[] => {
    const shown = value === undefined ? "" : (asCell(value) ?? "null").toString();
    const short = shown.length > 40 ? `${shown.slice(0, 40)}…` : shown;
    // A sub-document or array is only checked for being there.
    const ops = quickFilterOps(isExpandable(value) ? null : value, typeof value === "string");
    return [
      {
        label: t("db.filter.by"),
        children: ops.map((op) => ({
          label: opArity(op) === 0 ? `${field} ${t(`db.filter.ops.${op}`)}` : `${field} ${t(`db.filter.ops.${op}`)} ${short}`,
          onClick: () => filterBy(field, value, op),
        })),
      },
      { label: t("db.mongo.sortAsc", { field }), onClick: () => sortBy(field, "asc", false) },
      { label: t("db.mongo.sortDesc", { field }), onClick: () => sortBy(field, "desc", false) },
      { type: "separator" },
      { label: t("db.mongo.copyValue"), onClick: () => void backend.writeClipboard(typeof value === "string" ? value : JSON.stringify(value, null, 2)) },
      { label: t("db.mongo.copyPath"), onClick: () => void backend.writeClipboard(field) },
    ];
  };
  const treeMenu = (e: React.MouseEvent, path: JsonPath, value: unknown) => {
    if (mode !== "find") return;
    openMenu(e, fieldMenu(fieldPath(path), value));
  };

  const suggest = useCallback(
    async (field: string, search: string): Promise<Suggestion[]> => {
      const values = await db.mongoDistinct(paneId, collection.database, collection.name, field, search);
      return values.map(mongoSuggestion).filter((x): x is Suggestion => x !== null);
    },
    [paneId, collection]
  );
  /** Marks documents of the grid for deletion (or takes the mark back). */
  const deleteMenu = (rows: number[]): MenuItem[] => {
    const picked = rows.map((r) => slice.start + r).filter((at) => docs[at]?._id !== undefined);
    if (!editable || !picked.length) return [];
    const undo = picked.every((at) => removals.has(at));
    return [
      {
        label: undo ? t("db.mongo.undeleteDocs", { count: picked.length }) : t("db.mongo.deleteDocs", { count: picked.length }),
        danger: !undo,
        onClick: () =>
          setRemovals((cur) => {
            const next = new Set(cur);
            for (const at of picked) undo ? next.delete(at) : next.add(at);
            return next;
          }),
      },
    ];
  };
  const setView = (table: boolean) => {
    setShowIndexes(false);
    setAsTable(table);
    saveMongoView(table ? "table" : "docs");
  };
  const chooseFetch = (n: number) => {
    saveFetchSize(n);
    setLimit(n);
    setSkip(0);
  };
  /** What the tab shows, as a statement for the query editor. */
  const shellText = () => {
    const ref = collectionRef(collection.name);
    if (mode === "aggregate") return `${ref}.aggregate(${pipeline})`;
    const f = filter.trim() || "{}";
    const pr = projection.trim() ? `, ${projection.trim()}` : "";
    const so = sort.trim() ? `.sort(${sort.trim()})` : "";
    return `${ref}.find(${f}${pr})${so}`;
  };
  const docTools = (d: Doc) => (
    <>
      <button type="button" className="btn-ghost btn-xs" title={t("db.grid.copy")} onClick={() => void backend.writeClipboard(JSON.stringify(d, null, 2))}>
        <Copy size={12} />
      </button>
      {!ro && mode === "find" && d._id !== undefined && (
        <>
          <button type="button" className="btn-ghost btn-xs" title={t("db.mongo.edit")} onClick={() => setEditing({ doc: d, text: JSON.stringify(d, null, 2) })}>
            <Pencil size={12} />
          </button>
          <button type="button" className="btn-ghost btn-xs" title={t("db.mongo.delete")} onClick={() => void remove(d)}>
            <Trash2 size={12} />
          </button>
        </>
      )}
    </>
  );

  return (
    <div className="db-mongo-tab" style={{ display: visible ? "flex" : "none" }}>
      <div className="db-toolbar">
        <div className="db-seg" title={t("db.mongo.tableView")}>
          <button type="button" className={`btn-ghost btn-xs ${!asTable && !showIndexes ? "active" : ""}`} onClick={() => setView(false)}>
            <Braces size={13} /> {t("db.mongo.docsView")}
          </button>
          <button type="button" className={`btn-ghost btn-xs ${asTable && !showIndexes ? "active" : ""}`} onClick={() => setView(true)}>
            <Table2 size={13} /> {t("db.mongo.gridView")}
          </button>
          <button type="button" className={`btn-ghost btn-xs ${showIndexes ? "active" : ""}`} title={t("db.mongo.ix.tip")} onClick={() => setShowIndexes(true)}>
            <KeyRound size={13} /> {t("db.mongo.ix.view")}
          </button>
        </div>
        {!showIndexes && (
          <button type="button" className="btn-ghost btn-xs" title={t("db.refresh")} onClick={() => setReloadKey((k) => k + 1)} disabled={loading}>
            <RefreshCw size={13} className={loading ? "spin" : ""} />
          </button>
        )}
        {!ro && !showIndexes && (
          <>
            <span className="db-sep" />
            <button type="button" className="btn-ghost btn-xs" title={t("db.mongo.insert")} onClick={() => setEditing({ doc: null, text: "{\n  \n}" })}>
              <Plus size={13} /> {t("db.edit.addShort")}
            </button>
            {asTable && mode === "find" && (
              <>
                <button type="button" className="btn-ghost btn-xs" title={t("db.edit.discard")} disabled={!pending} onClick={() => (setChanges(new Map()), setRemovals(new Set()))}>
                  <Undo2 size={13} />
                </button>
                <button
                  type="button"
                  className={`btn-xs ${pending ? "btn-primary" : "btn-ghost"}`}
                  disabled={!pending}
                  title={t("db.mongo.saveTip")}
                  onClick={() => setSavePreview({ statements: savePlan().statements, busy: false })}
                >
                  <Save size={13} /> {pending ? t("db.edit.save", { count: pending }) : t("db.edit.saveNone")}
                </button>
              </>
            )}
          </>
        )}
        <span className="db-spacer" />
        {!ro && !showIndexes && (
          <button type="button" className="btn-ghost btn-xs" title={t("db.mongo.importTip")} onClick={() => setImporting(true)}>
            <Upload size={13} /> {t("db.import.short")}
          </button>
        )}
        {mode === "find" && !showIndexes && (
          <button type="button" className="btn-ghost btn-xs" title={t("db.export.tip")} onClick={() => setExporting(true)}>
            <Download size={13} /> {t("db.export.short")}
          </button>
        )}
        <button type="button" className="btn-ghost btn-xs" title={t("db.toQueryTip")} onClick={() => onQuery(shellText())}>
          <FileCode2 size={13} /> {t("db.toQuery")}
        </button>
      </div>
      {!showIndexes && (
        <div className="db-querybar">
          <button type="button" className={`btn-ghost btn-xs db-fp-toggle ${panelOpen ? "active" : ""}`} onClick={() => setPanelOpen((v) => !v)} title={t("db.filter.toggleTip")}>
            <ListFilter size={13} /> {t("db.filter.toggle")}
            {activeRules(rules).length + sortPairs(sort).length > 0 && <em className="db-fp-count">{activeRules(rules).length + sortPairs(sort).length}</em>}
          </button>
          <div className="db-seg">
            <button type="button" className={`btn-ghost btn-xs ${mode === "find" ? "active" : ""}`} onClick={() => setMode("find")}>
              find
            </button>
            <button type="button" className={`btn-ghost btn-xs ${mode === "aggregate" ? "active" : ""}`} onClick={() => setMode("aggregate")}>
              aggregate
            </button>
          </div>
          {mode === "find" ? (
            <>
              <div className="db-qfield db-qfield-main">
                <span className="db-qkw">filter</span>
                <DbHistoryInput
                  historyKey="mongoFilter"
                  placeholder={t("db.mongo.filter")}
                  value={filter}
                  onChange={setFilter}
                  onSubmit={(v) => {
                    setFilter(v);
                    runTyped(v, sort);
                  }}
                />
              </div>
              <div className="db-qfield">
                <span className="db-qkw">sort</span>
                <DbHistoryInput
                  historyKey="mongoSort"
                  placeholder={t("db.mongo.sort")}
                  value={sort}
                  onChange={setSort}
                  onSubmit={(v) => {
                    setSort(v);
                    runTyped(filter, v);
                  }}
                />
              </div>
              <div className="db-qfield">
                <span className="db-qkw">projection</span>
                <DbHistoryInput
                  historyKey="mongoProjection"
                  placeholder={t("db.mongo.projection")}
                  value={projection}
                  onChange={setProjection}
                  onSubmit={(v) => {
                    setProjection(v);
                    runTyped();
                  }}
                />
              </div>
            </>
          ) : (
            <span className="db-querybar-note">{t("db.mongo.pipelineHint")}</span>
          )}
          <button type="button" className="btn-primary btn-xs" onClick={() => runTyped()} disabled={loading} title={t("db.filter.runTip")}>
            <Play size={12} /> {t("db.mongo.run")}
          </button>
        </div>
      )}
      {panelOpen && (
        <DbFilterPanel
          columns={knownFields}
          mongo
          rules={rules}
          sorts={sorts}
          onRules={setRules}
          onSorts={setSorts}
          onApply={() => applyPanel()}
          onClear={() => {
            typedFilter.current = "";
            setRules([]);
            setSorts([]);
            applyPanel([], []);
          }}
          suggest={suggest}
          invalid={invalidMongoRules(rules)}
          preview={[filter, sort].filter(Boolean).join("  ")}
          dirty={appliedPanel !== JSON.stringify({ r: rules, s: sorts }) && (rules.length > 0 || sorts.length > 0)}
        />
      )}
      {mode === "aggregate" && (
        <div className="db-mongo-pipeline">
          <DbSqlEditor value={pipeline} onChange={setPipeline} language="json" onRun={() => apply()} />
        </div>
      )}
      {showIndexes && (
        <DbMongoIndexes paneId={paneId} database={collection.database} collection={collection.name} readOnly={ro} visible={visible && showIndexes} onToast={onToast} />
      )}
      <div className="db-grid-wrap" style={{ display: showIndexes ? "none" : undefined }}>
        {error ? (
          <div className="db-tab-error">{error}</div>
        ) : asTable ? (
          <DbResultGrid
            columns={columns}
            rowCount={pageDocs.length}
            rowAt={(i) => {
              const d = shownDoc(slice.start + i);
              return columns.map((c) => asCell(getPath(d, c.name)));
            }}
            rowState={(i) => {
              const at = slice.start + i;
              const ch = changes.get(at);
              return removals.has(at) || ch ? { deleted: removals.has(at), changed: ch ? new Set(ch.keys()) : undefined } : undefined;
            }}
            rowBase={skip + slice.start}
            resetKey={`${skip}:${slice.page}`}
            layoutKey={layoutBase ? `${layoutBase}|${collection.database}|${collection.name}` : undefined}
            searchSource={{
              rowCount: docs.length,
              rowAt: (i) => {
                const d = shownDoc(i);
                return columns.map((c) => asCell(getPath(d, c.name)));
              },
              base: slice.start,
              show: (r) => {
                if (!paged || pageSize <= 0) return r;
                const p = Math.floor(r / pageSize);
                if (p !== slice.page) setPageIdx(p);
                return r - p * pageSize;
              },
            }}
            sort={mode === "find" ? sortPairs(sort) : []}
            onSortSet={mode === "find" ? sortBy : undefined}
            onHeaderDoubleClick={(field) => expandableField(field) && toggleExpand(field)}
            headerMenu={(field) => columnMenu(field)}
            onCellDoubleClick={cellDoubleClick}
            onEdit={editable ? (r, c, v) => void editCell(r, c, v) : undefined}
            rawEdit
            onOpenRow={(r) => setDetail(pageDocs[r])}
            onOpenCell={(r, c) => columns[c] && setValueView({ field: columns[c].name, value: getPath(pageDocs[r], columns[c].name) })}
            extraMenu={(r, c, rows) => {
              const col = columns[c];
              if (!col) return [];
              const v = getPath(shownDoc(slice.start + r), col.name);
              const items = [...columnMenu(col.name, v), ...(mode === "find" ? fieldMenu(col.name, v) : [])];
              const del = deleteMenu(rows.length ? rows : [r]);
              return del.length ? [...items, { type: "separator" }, ...del] : items;
            }}
            rowMenu={deleteMenu}
            emptyText={loading ? t("db.loading") : t("db.mongo.noDocs")}
          />
        ) : (
          <div className="db-mongo-docs" key={`${skip}:${slice.page}`}>
            {pageDocs.length === 0 && <div className="db-tree-muted">{loading ? t("db.loading") : t("db.mongo.noDocs")}</div>}
            {pageDocs.map((d, i) => (
              <div key={i} className="db-mongo-doc">
                <div className="db-mongo-doc-tools">
                  <span className="db-mongo-doc-n">{skip + slice.start + i + 1}</span>
                  <button type="button" className="btn-ghost btn-xs" title={t("db.grid.openRow")} onClick={() => setDetail(d)}>
                    <PanelRightOpen size={12} />
                  </button>
                  {docTools(d)}
                </div>
                <JsonTree value={d} openDepth={1} onMenu={treeMenu} className="db-mongo-json" />
              </div>
            ))}
          </div>
        )}
        <DbLoading loading={loading} onCancel={mode === "find" ? cancelLoad : undefined} />
      </div>
      {mode === "find" && (
        <div className="db-statusbar" style={{ display: showIndexes ? "none" : undefined }}>
          <span>{asTable ? t("db.mongo.gridHint") : t("db.mongo.ejsonHint")}</span>
          <span className="db-spacer" />
          <DbPager
            total={docs.length}
            fetchOffset={skip}
            fetchLimit={limit}
            maxFetch={MAX_FIND}
            onFetchLimit={chooseFetch}
            hasMore={hasMore && limit > 0}
            cut={limit === 0 && hasMore}
            onBatch={setSkip}
            page={slice.page}
            pageSize={pageSize}
            onPage={setPageIdx}
            onPageSize={(n) => {
              saveDisplayPage(n);
              setPageSize(n);
              setPageIdx(Math.floor(slice.start / n));
            }}
            count={count}
            onCount={() => void db.mongoCount(paneId, collection.database, collection.name, filter).then(setCount, (e) => onToast(String(e)))}
            loading={loading}
          />
        </div>
      )}
      {detail && (
        <DbModal
          title={t("db.mongo.docTitle", { id: detail._id === undefined ? "" : asCell(detail._id) })}
          onClose={() => setDetail(null)}
          wide
          footer={
            <>
              {docTools(detail)}
              <span className="db-spacer" />
              <button type="button" className="btn-ghost" onClick={() => setDetail(null)}>
                {t("db.cancel")}
              </button>
            </>
          }
        >
          <div className="db-row-json">
            <JsonTree value={detail} openDepth={4} onMenu={(e, path, value) => (setDetail(null), treeMenu(e, path, value))} />
          </div>
        </DbModal>
      )}
      {savePreview && (
        <DbSqlPreviewDialog
          statements={savePreview.statements}
          busy={savePreview.busy}
          error={savePreview.error}
          hint={t("db.mongo.saveHint")}
          onConfirm={() => void saveChanges()}
          onClose={() => !savePreview.busy && setSavePreview(null)}
        />
      )}
      {importing && (
        <DbMongoImportDialog
          paneId={paneId}
          database={collection.database}
          collection={collection.name}
          onClose={() => setImporting(false)}
          onDone={(msg) => {
            onToast(msg);
            setReloadKey((k) => k + 1);
          }}
        />
      )}
      {exporting && (
        <DbExportDialog
          paneId={paneId}
          name={collection.name}
          source={{ kind: "mongo", request: { database: collection.database, collection: collection.name, filter, sort, projection, skip: 0, limit: 0 } }}
          unfiltered={filter.trim() ? { kind: "mongo", request: { database: collection.database, collection: collection.name, filter: "", sort, projection, skip: 0, limit: 0 } } : undefined}
          filterText={filter}
          onClose={() => setExporting(false)}
          onDone={onToast}
        />
      )}
      {valueView && (
        <DbModal title={valueView.field} onClose={() => setValueView(null)} wide>
          <div className="db-row-json">
            <JsonTree value={valueView.value ?? null} openDepth={4} />
          </div>
        </DbModal>
      )}
      {editing && (
        <DbModal
          title={editing.doc ? t("db.mongo.edit") : t("db.mongo.insert")}
          onClose={() => setEditing(null)}
          wide
          footer={
            <>
              <button type="button" className="btn-ghost" onClick={() => setEditing(null)}>
                {t("db.cancel")}
              </button>
              <button type="button" className="btn-primary" onClick={() => void saveDoc()}>
                {t("db.mongo.saveDoc")}
              </button>
            </>
          }
        >
          <div className="db-cell-view">
            <DbSqlEditor value={editing.text} onChange={(text) => setEditing((e) => (e ? { ...e, text } : e))} language="json" autoFocus />
          </div>
        </DbModal>
      )}
    </div>
  );
};
