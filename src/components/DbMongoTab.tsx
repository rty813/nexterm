import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Braces, Copy, Download, ListFilter, PanelRightOpen, Pencil, Plus, RefreshCw, Table2, Trash2 } from "lucide-react";
import { db } from "../services/db";
import { backend } from "../services/backend";
import type { Cell, DbInfo, TableRef } from "../types/db";
import { confirmAsk } from "../utils/confirm";
import type { FieldOption } from "./DbFieldPicker";
import {
  invalidMongoRules,
  mongoFieldPaths,
  mongoSuggestion,
  newSortRule,
  rulesMongo,
  sortMongo,
  sortOrder,
  toggleSort,
  type FilterNode,
  type SortRule,
  type Suggestion,
} from "../utils/dbFilter";
import { collapseField, docColumns, expandedParent, fieldPath, getPath, isSubDocument, quickRule, sortPairs } from "../utils/dbMongo";
import { loadDisplayPage, loadFetchSize, pageSlice, saveDisplayPage, saveFetchSize } from "../utils/dbRows";
import { loadMongoView, saveMongoView } from "../utils/dbRecent";
import { DbFilterPanel } from "./DbFilterPanel";
import { JsonTree, extScalar, type JsonPath } from "./JsonTree";
import { DbSqlEditor } from "./DbSqlEditor";
import { DbResultGrid } from "./DbResultGrid";
import { DbExportDialog, DbModal } from "./DbDialogs";
import { DbLoading, DbPager } from "./DbPager";
import { DbHistoryInput } from "./DbHistoryInput";
import { useContextMenu, type MenuItem } from "./ContextMenu";

type Doc = Record<string, unknown>;

interface Props {
  paneId: string;
  info: DbInfo;
  collection: TableRef;
  visible: boolean;
  onToast: (msg: string) => void;
}

/** Most documents one find fetches (the backend's FIND_MAX). */
const MAX_FIND = 100_000;

function asCell(v: unknown): Cell {
  if (v === undefined) return null;
  if (v === null || typeof v === "string" || typeof v === "number" || typeof v === "boolean") return v;
  const s = extScalar(v);
  if (s) return s.kind === "date" ? s.text.slice(9, -2) : s.text;
  return JSON.stringify(v);
}

/** A collection: find with filter / sort / projection, or an aggregation pipeline; documents can be edited. */
export const DbMongoTab: React.FC<Props> = ({ paneId, info, collection, visible, onToast }) => {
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
  /** Table view: sub-documents shown as columns of their fields (double-click a cell). */
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [exporting, setExporting] = useState(false);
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

  /** Double-click: a sub-document becomes columns of its fields; other values open the document. */
  const openCell = (r: number, c: number) => {
    const col = columns[c];
    const d = pageDocs[r];
    if (col && isSubDocument(getPath(d, col.name))) setExpanded((e) => new Set([...e, col.name]));
    else setDetail(d);
  };
  const columnMenu = (field: string, value: unknown): MenuItem[] => {
    const items: MenuItem[] = [];
    if (isSubDocument(value)) items.push({ label: t("db.mongo.expandField", { field }), onClick: () => setExpanded((e) => new Set([...e, field])) });
    const parent = expandedParent(field, expanded);
    if (parent) items.push({ label: t("db.mongo.collapseField", { field: parent }), onClick: () => setExpanded((e) => collapseField(e, parent)) });
    if (expanded.size) items.push({ label: t("db.mongo.collapseAll"), onClick: () => setExpanded(new Set()) });
    return items.length ? [...items, { type: "separator" }] : [];
  };

  /** A header click sorts by the field (ascending, descending, off; Shift keeps the others). */
  const sortBy = (field: string, add: boolean) => {
    const current = sortPairs(sort).map(([c, desc]) => newSortRule(c, desc));
    const next = toggleSort(current, field, add);
    setSorts(next);
    applyPanel(rules, next);
  };

  /** "Filter by this value": a condition added to the editor and run. */
  const filterBy = (field: string, value: unknown, not: boolean) => {
    const next: FilterNode[] = [...rules, quickRule(field, value, not)];
    setRules(next);
    applyPanel(next, sorts);
  };

  const fieldMenu = (field: string, value: unknown): MenuItem[] => {
    const shown = value === undefined ? "" : (asCell(value) ?? "null").toString();
    const short = shown.length > 40 ? `${shown.slice(0, 40)}…` : shown;
    return [
      { label: t("db.mongo.filterEq", { field, value: short }), onClick: () => filterBy(field, value, false) },
      { label: t("db.mongo.filterNe", { field, value: short }), onClick: () => filterBy(field, value, true) },
      { type: "separator" },
      { label: t("db.mongo.sortAsc", { field }), onClick: () => (setSorts([newSortRule(field)]), applyPanel(rules, [newSortRule(field)])) },
      { label: t("db.mongo.sortDesc", { field }), onClick: () => (setSorts([newSortRule(field, true)]), applyPanel(rules, [newSortRule(field, true)])) },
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
  const setView = (table: boolean) => {
    setAsTable(table);
    saveMongoView(table ? "table" : "docs");
  };
  const chooseFetch = (n: number) => {
    saveFetchSize(n);
    setLimit(n);
    setSkip(0);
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
        <div className="db-seg">
          <button type="button" className={`btn-ghost btn-xs ${mode === "find" ? "active" : ""}`} onClick={() => setMode("find")}>
            find
          </button>
          <button type="button" className={`btn-ghost btn-xs ${mode === "aggregate" ? "active" : ""}`} onClick={() => setMode("aggregate")}>
            aggregate
          </button>
        </div>
        {mode === "find" && (
          <>
            <DbHistoryInput
              historyKey="mongoFilter"
              className="db-mongo-q"
              placeholder={t("db.mongo.filter")}
              value={filter}
              onChange={setFilter}
              onSubmit={(v) => {
                setFilter(v);
                runTyped(v, sort);
              }}
            />
            <DbHistoryInput
              historyKey="mongoSort"
              className="db-mongo-q-sm"
              placeholder={t("db.mongo.sort")}
              value={sort}
              onChange={setSort}
              onSubmit={(v) => {
                setSort(v);
                runTyped(filter, v);
              }}
            />
            <DbHistoryInput
              historyKey="mongoProjection"
              className="db-mongo-q-sm"
              placeholder={t("db.mongo.projection")}
              value={projection}
              onChange={setProjection}
              onSubmit={(v) => {
                setProjection(v);
                runTyped();
              }}
            />
          </>
        )}
        <button type="button" className="btn-primary btn-xs" onClick={() => runTyped()} disabled={loading}>
          <RefreshCw size={12} className={loading ? "spin" : ""} /> {t("db.mongo.run")}
        </button>
        <button type="button" className={`btn-ghost btn-xs db-fp-toggle ${panelOpen ? "active" : ""}`} onClick={() => setPanelOpen((v) => !v)} title={t("db.filter.toggleTip")}>
          <ListFilter size={13} /> {t("db.filter.toggle")}
        </button>
        <span className="db-spacer" />
        <div className="db-seg" title={t("db.mongo.tableView")}>
          <button type="button" className={`btn-ghost btn-xs ${!asTable ? "active" : ""}`} onClick={() => setView(false)}>
            <Braces size={13} /> {t("db.mongo.docsView")}
          </button>
          <button type="button" className={`btn-ghost btn-xs ${asTable ? "active" : ""}`} onClick={() => setView(true)}>
            <Table2 size={13} /> {t("db.mongo.gridView")}
          </button>
        </div>
        {mode === "find" && (
          <button type="button" className="btn-ghost btn-xs" title={t("db.export.tip")} onClick={() => setExporting(true)}>
            <Download size={13} /> {t("db.export.short")}
          </button>
        )}
        {!ro && (
          <button type="button" className="btn-ghost btn-xs" title={t("db.mongo.insert")} onClick={() => setEditing({ doc: null, text: "{\n  \n}" })}>
            <Plus size={13} />
          </button>
        )}
      </div>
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
      <div className="db-grid-wrap">
        {error ? (
          <div className="db-tab-error">{error}</div>
        ) : asTable ? (
          <DbResultGrid
            columns={columns}
            rowCount={pageDocs.length}
            rowAt={(i) => columns.map((c) => asCell(getPath(pageDocs[i], c.name)))}
            rowBase={skip + slice.start}
            resetKey={`${skip}:${slice.page}`}
            sort={mode === "find" ? sortPairs(sort) : []}
            onSort={mode === "find" ? sortBy : undefined}
            onOpenRow={(r) => setDetail(pageDocs[r])}
            onOpenCell={openCell}
            extraMenu={(r, c) => {
              const col = columns[c];
              if (!col) return [];
              const v = getPath(pageDocs[r], col.name);
              return [...columnMenu(col.name, v), ...(mode === "find" ? fieldMenu(col.name, v) : [])];
            }}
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
        <div className="db-statusbar">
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

/** `db.runCommand` console for a database. */
export const DbMongoConsole: React.FC<{ paneId: string; database: string; visible: boolean }> = ({ paneId, database, visible }) => {
  const { t } = useTranslation();
  const [cmd, setCmd] = useState('{ "dbStats": 1 }');
  const [out, setOut] = useState("");
  const [busy, setBusy] = useState(false);
  const run = async () => {
    setBusy(true);
    try {
      setOut(JSON.stringify(await db.mongoCommand(paneId, database, cmd), null, 2));
    } catch (e) {
      setOut(String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="db-editor-tab" style={{ display: visible ? "flex" : "none" }}>
      <div className="db-toolbar">
        <button type="button" className="btn-primary btn-xs" onClick={() => void run()} disabled={busy}>
          {t("db.mongo.runCommand")}
        </button>
        <span className="db-db-label">{database}</span>
      </div>
      <div className="db-mongo-console">
        <div className="db-mongo-pipeline">
          <DbSqlEditor value={cmd} onChange={setCmd} language="json" onRun={() => void run()} autoFocus />
        </div>
        <pre className="db-mongo-json db-mongo-out">{out}</pre>
      </div>
    </div>
  );
};
