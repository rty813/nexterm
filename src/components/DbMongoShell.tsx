import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Braces, CircleHelp, FolderOpen, History, Play, PlayCircle, Save, SaveAll, Square, Table2, Trash2 } from "lucide-react";
import { db } from "../services/db";
import { backend } from "../services/backend";
import { fileName, savePath } from "../utils/dbFile";
import type { DbInfo } from "../types/db";
import { DbSqlEditor, type SqlEditorHandle } from "./DbSqlEditor";
import { DbResultGrid } from "./DbResultGrid";
import { DbModal } from "./DbDialogs";
import { JsonTree } from "./JsonTree";
import { asCell } from "./DbMongoTab";
import { collapseField, docColumns, getPath, isExpandable } from "../utils/dbMongo";
import { loadMongoView, saveMongoView } from "../utils/dbRecent";
import { clearHistory, filterHistory, loadHistory, pushHistory, saveHistory, type HistoryEntry } from "../utils/dbHistory";
import { SHELL_FIND_LIMIT, ShellError, planStatement, splitShell, type ShellPlan, type StmtRange } from "../utils/mongoShell";
import { runText, type RunMode } from "../utils/dbEditorRun";
import { confirmAsk } from "../utils/confirm";

type Doc = Record<string, unknown>;

interface ShellResult {
  index: number;
  text: string;
  database: string;
  /** Documents to show as a list / grid. */
  docs?: Doc[];
  /** Anything else (a count, a command's reply, names). */
  value?: unknown;
  hasMore?: boolean;
  error?: string;
  note?: string;
  ms: number;
}

interface Props {
  paneId: string;
  tabId: string;
  sessionId: string;
  info: DbInfo;
  databases: string[];
  initialDatabase: string;
  initialText: string;
  visible: boolean;
  onToast: (msg: string) => void;
  onTextChange: (text: string) => void;
  onTitle: (title: string) => void;
  /** A statement created, dropped or renamed something (the object tree reloads). */
  onSchemaChange: () => void;
}

const isDoc = (v: unknown): v is Doc => Boolean(v) && typeof v === "object" && !Array.isArray(v);
const SCHEMA_COMMANDS = new Set(["create", "drop", "dropDatabase", "renameCollection", "insert", "createIndexes", "dropIndexes"]);

/** Runs one planned statement; `use` is handled by the caller. */
async function runPlan(paneId: string, plan: Exclude<ShellPlan, { op: "use" }>, execId: string): Promise<Omit<ShellResult, "index" | "text" | "database" | "ms">> {
  switch (plan.op) {
    case "value":
      return { value: plan.value };
    case "find": {
      const { database, collection, filter, sort, projection, skip, limit } = plan;
      const res = await db.mongoFind(paneId, { database, collection, filter, sort, projection, skip, limit }, execId);
      if (plan.one) return res.docs.length ? { docs: res.docs.slice(0, 1) as Doc[] } : { value: null };
      return { docs: res.docs as Doc[], hasMore: res.hasMore };
    }
    case "count":
      return { value: await db.mongoCount(paneId, plan.database, plan.collection, plan.filter) };
    case "aggregate": {
      const res = await db.mongoAggregate(paneId, plan.database, plan.collection, plan.pipeline, SHELL_FIND_LIMIT);
      return { docs: res.docs as Doc[], hasMore: res.hasMore };
    }
    case "command": {
      const reply = await db.mongoCommand(paneId, plan.database, plan.command);
      let v: unknown = reply;
      const batch = isDoc(reply) && isDoc(reply.cursor) ? (reply.cursor as Doc).firstBatch : undefined;
      if (Array.isArray(batch)) v = plan.names ? batch.map((d) => (isDoc(d) ? d.name : d)) : batch;
      else if (plan.pick && isDoc(reply)) v = reply[plan.pick];
      if (Array.isArray(v) && v.length && v.every(isDoc)) return { docs: v as Doc[] };
      return { value: v ?? null };
    }
  }
}

/** A mongosh-style editor: `db.users.find({…})`, `db.users.updateMany(…)`, `show collections`, `use db`. */
export const DbMongoShell: React.FC<Props> = ({ paneId, tabId, sessionId, info, databases, initialDatabase, initialText, visible, onToast, onTextChange, onTitle, onSchemaChange }) => {
  const { t } = useTranslation();
  const [text, setText] = useState(initialText);
  /** The file opened or last saved to; plain Save writes back to it without asking. */
  const [filePath, setFilePath] = useState<string | null>(null);
  const [database, setDatabase] = useState(initialDatabase || info.database || "test");
  const [collections, setCollections] = useState<string[]>([]);
  const [results, setResults] = useState<ShellResult[]>([]);
  const [active, setActive] = useState(0);
  const [running, setRunning] = useState<string | null>(null);
  const [mark, setMark] = useState<{ from: number; to: number; error?: boolean } | null>(null);
  const [summary, setSummary] = useState("");
  const [asTable, setAsTable] = useState(() => loadMongoView() === "table");
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [valueView, setValueView] = useState<{ field: string; value: unknown } | null>(null);
  const [history, setHistory] = useState<HistoryEntry[]>(() => loadHistory(sessionId));
  const [showHistory, setShowHistory] = useState(false);
  const [historyQuery, setHistoryQuery] = useState("");
  const [showHelp, setShowHelp] = useState(false);
  const [split, setSplit] = useState(0.4);
  const handle = useRef<SqlEditorHandle>({ view: null });
  const bodyRef = useRef<HTMLDivElement>(null);
  const cancelled = useRef(false);

  useEffect(() => onTextChange(text), [text, onTextChange]);
  useEffect(() => onTitle(filePath ? `${database} · ${fileName(filePath)}` : database), [database, filePath, onTitle]);

  // Collection names for completion.
  useEffect(() => {
    let alive = true;
    void db
      .tree(paneId, [database])
      .then((list) => alive && setCollections(list.map((x) => x.name)))
      .catch(() => alive && setCollections([]));
    return () => {
      alive = false;
    };
  }, [paneId, database]);
  const completion = useMemo(() => ({ collections }), [collections]);

  const errorText = (e: unknown) => (e instanceof ShellError ? t(`db.shell.err.${e.code}`, { detail: e.detail }) : String(e));

  const execute = useCallback(
    async (src: string, offset: number) => {
      if (!src.trim() || running) return;
      const ranges: StmtRange[] = splitShell(src);
      if (!ranges.length) return;
      // Read every statement first: a mistake in the third one should not leave the first two run.
      let db0 = database;
      const plans: ShellPlan[] = [];
      for (const [i, r] of ranges.entries()) {
        try {
          const plan = planStatement(src.slice(r.start, r.end), db0);
          if (plan.op === "use") db0 = plan.database;
          plans.push(plan);
        } catch (e) {
          setResults([{ index: i, text: src.slice(r.start, r.end), database: db0, error: errorText(e), ms: 0 }]);
          setActive(0);
          setMark({ from: offset + r.start, to: offset + r.end, error: true });
          setSummary("");
          return;
        }
      }
      for (const p of plans) {
        if (p.op === "command" && p.risk && !(await confirmAsk(t(`db.shell.risk.${p.risk}`, { name: p.target ?? "" })))) return;
      }

      const execId = `${tabId}-${Date.now()}`;
      cancelled.current = false;
      setRunning(execId);
      setResults([]);
      setActive(0);
      setSummary("");
      setExpanded(new Set());
      const out: ShellResult[] = [];
      const started = Date.now();
      let failed = false;
      let cur = database;
      let schema = false;
      for (const [i, plan] of plans.entries()) {
        if (cancelled.current) break;
        const r = ranges[i];
        const piece = src.slice(r.start, r.end);
        setMark({ from: offset + r.start, to: offset + r.end });
        const t0 = Date.now();
        if (plan.op === "use") {
          cur = plan.database;
          setDatabase(cur);
          out.push({ index: i, text: piece, database: cur, note: t("db.shell.switched", { database: cur }), ms: 0 });
          setResults([...out]);
          continue;
        }
        try {
          const res = await runPlan(paneId, plan, execId);
          out.push({ index: i, text: piece, database: cur, ...res, ms: Date.now() - t0 });
          if (plan.op === "command") {
            const name = Object.keys(JSON.parse(plan.command))[0];
            if (SCHEMA_COMMANDS.has(name)) schema = true;
          }
        } catch (e) {
          failed = true;
          out.push({ index: i, text: piece, database: cur, error: cancelled.current ? t("db.run.cancelled") : errorText(e), ms: Date.now() - t0 });
          setMark({ from: offset + r.start, to: offset + r.end, error: true });
        }
        setResults([...out]);
        if (failed) break;
      }
      // Show the last result with something in it.
      const shown = out.map((x, k) => (x.docs || x.value !== undefined ? k : -1)).filter((k) => k >= 0);
      setActive(shown.length ? shown[shown.length - 1] : out.length);
      setSummary(cancelled.current ? t("db.run.cancelled") : t("db.run.done", { count: out.length, ms: Date.now() - started }));
      if (!failed) setMark(null);
      setRunning(null);
      setHistory((h) => {
        const next = pushHistory(h, { sql: src, database, ms: Date.now() - started, ok: !failed, at: Date.now() });
        saveHistory(sessionId, next);
        return next;
      });
      if (schema) onSchemaChange();
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [paneId, tabId, database, running]
  );

  const run = (mode: RunMode) => {
    const view = handle.current.view;
    if (!view) return;
    const doc = view.state.doc.toString();
    const sel = view.state.selection.main;
    const ranges = mode === "statement" || mode === "toCursor" ? splitShell(doc) : [];
    if (mode === "statement" && sel.empty && !ranges.length) return;
    const { text, offset } = runText(doc, { from: sel.from, to: sel.to, head: sel.head }, ranges, mode);
    void execute(text, offset);
  };

  const stop = () => {
    if (!running) return;
    cancelled.current = true;
    db.cancel(paneId, running);
  };

  const openFile = async () => {
    const path = await backend.pickFile(t("db.shell.open"), ["js", "txt", "json"]);
    if (!path) return;
    try {
      setText(await db.readText(path));
      setFilePath(path);
    } catch (e) {
      onToast(String(e));
    }
  };
  const writeTo = async (path: string) => {
    try {
      await backend.writeTextFile(path, text);
      onToast(t("db.file.saved", { path }));
    } catch (e) {
      onToast(String(e));
    }
  };
  const saveFile = async () => {
    const path = await savePath(filePath, () => backend.pickSavePath(t("db.shell.save"), "query.js", [{ name: "JavaScript", extensions: ["js"] }]));
    if (!path) return;
    setFilePath(path);
    await writeTo(path);
  };
  const saveAsFile = async () => {
    const path = await backend.pickSavePath(t("db.file.saveAs"), filePath ?? "query.js", [{ name: "JavaScript", extensions: ["js"] }]);
    if (!path) return;
    setFilePath(path);
    await writeTo(path);
  };

  // Splitter between editor and results.
  const dragging = useRef(false);
  useEffect(() => {
    const move = (e: MouseEvent) => {
      if (!dragging.current || !bodyRef.current) return;
      const r = bodyRef.current.getBoundingClientRect();
      setSplit(Math.min(0.85, Math.max(0.15, (e.clientY - r.top) / r.height)));
    };
    const up = () => (dragging.current = false);
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
    return () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
  }, []);

  const shownTabs = results.map((r, i) => ({ r, i })).filter(({ r }) => r.docs || r.value !== undefined);
  const messagesTab = results.length;
  const picked = active < results.length ? results[active] : null;
  const shown = picked && (picked.docs || picked.value !== undefined) ? picked : null;
  const docs = shown?.docs ?? [];
  const columns = useMemo(() => docColumns(docs, expanded), [docs, expanded]);
  const historyList = filterHistory(history, historyQuery);
  const setView = (table: boolean) => {
    setAsTable(table);
    saveMongoView(table ? "table" : "docs");
  };
  const toggleExpand = (field: string) => setExpanded((e) => (e.has(field) ? collapseField(e, field) : new Set([...e, field])));

  const describe = (r: ShellResult) =>
    r.error ??
    r.note ??
    (r.docs ? t("db.shell.docs", { count: r.docs.length }) + (r.hasMore ? ` · ${t("db.shell.more", { count: r.docs.length })}` : "") : typeof r.value === "number" ? String(r.value) : t("db.result.ok"));

  return (
    <div className="db-editor-tab" style={{ display: visible ? "flex" : "none" }}>
      <div className="db-toolbar">
        <button type="button" className="btn-primary btn-xs" onClick={() => run("statement")} disabled={Boolean(running)} title={t("db.run.currentTip")}>
          <Play size={13} /> {t("db.run.current")}
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={() => run("all")} disabled={Boolean(running)} title={t("db.run.allTip")}>
          <PlayCircle size={13} /> {t("db.run.all")}
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={stop} disabled={!running} title={t("db.stop")}>
          <Square size={13} />
        </button>
        <span className="db-sep" />
        <select className="text-input db-db-select" value={database} onChange={(e) => setDatabase(e.target.value)} disabled={Boolean(running)} title={t("db.database")}>
          {!databases.includes(database) && <option value={database}>{database}</option>}
          {databases.map((d) => (
            <option key={d} value={d}>
              {d}
            </option>
          ))}
        </select>
        <button type="button" className={`btn-ghost btn-xs ${showHistory ? "active" : ""}`} onClick={() => setShowHistory((v) => !v)} title={t("db.history.title")}>
          <History size={13} />
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={() => void openFile()} title={t("db.shell.open")}>
          <FolderOpen size={13} />
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={() => void saveFile()} title={filePath ? t("db.file.saveTip", { path: filePath }) : t("db.shell.save")}>
          <Save size={13} />
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={() => void saveAsFile()} title={t("db.file.saveAs")}>
          <SaveAll size={13} />
        </button>
        <button type="button" className={`btn-ghost btn-xs ${showHelp ? "active" : ""}`} onClick={() => setShowHelp((v) => !v)} title={t("db.shell.help")}>
          <CircleHelp size={13} />
        </button>
        {info.readOnly && <span className="db-ro-badge">{t("db.readOnly")}</span>}
      </div>

      <div className="db-editor-body" ref={bodyRef}>
        <div className="db-editor-main" style={{ height: `${split * 100}%` }}>
          <div className="db-editor-wrap">
            <DbSqlEditor value={text} onChange={setText} language="mongo" schema={completion} placeholder={t("db.shell.placeholder")} onRun={run} onOpenFile={() => void openFile()} onSaveFile={() => void saveFile()} onSaveAsFile={() => void saveAsFile()} handle={handle} mark={mark} autoFocus />
          </div>
          {showHelp && (
            <div className="db-history db-shell-help">
              <div className="db-history-head">
                <strong>{t("db.shell.help")}</strong>
              </div>
              <div className="db-history-list">
                {(t("db.shell.examples", { returnObjects: true }) as string[]).map((ex) => (
                  <div key={ex} className="db-history-item" title={t("db.shell.insertTip")} onClick={() => setText((cur) => (cur.trim() ? `${cur.replace(/\s*$/, "")}\n${ex}` : ex))}>
                    <div className="db-history-sql">{ex}</div>
                  </div>
                ))}
                <div className="db-tree-muted db-shell-help-note">{t("db.shell.helpNote")}</div>
              </div>
            </div>
          )}
          {showHistory && (
            <div className="db-history">
              <div className="db-history-head">
                <input className="text-input" placeholder={t("db.history.search")} value={historyQuery} onChange={(e) => setHistoryQuery(e.target.value)} />
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  title={t("db.history.clear")}
                  onClick={() => {
                    clearHistory(sessionId);
                    setHistory([]);
                  }}
                >
                  <Trash2 size={12} />
                </button>
              </div>
              <div className="db-history-list">
                {historyList.length === 0 && <div className="db-tree-muted">{t("db.history.empty")}</div>}
                {historyList.map((h, i) => (
                  <div key={i} className={`db-history-item ${h.ok ? "" : "failed"}`} title={h.sql} onClick={() => setText(h.sql)} onDoubleClick={() => (setText(h.sql), void execute(h.sql, 0))}>
                    <div className="db-history-sql">{h.sql.length > 300 ? `${h.sql.slice(0, 300)}…` : h.sql}</div>
                    <div className="db-history-meta">
                      {new Date(h.at).toLocaleString()} {h.database ? `· ${h.database}` : ""} {h.ms !== undefined ? `· ${h.ms} ms` : ""}
                    </div>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
        <div className="db-hsplit" onMouseDown={() => (dragging.current = true)} />
        <div className="db-results">
          <div className="db-result-tabs">
            {shownTabs.map(({ r, i }, n) => (
              <button key={i} type="button" className={`db-result-tab ${i === active ? "active" : ""}`} onClick={() => (setActive(i), setExpanded(new Set()))} title={r.text}>
                {t("db.result.n", { n: n + 1 })} {r.docs && <em>{r.docs.length.toLocaleString()}{r.hasMore ? "+" : ""}</em>}
              </button>
            ))}
            <button type="button" className={`db-result-tab ${active === messagesTab ? "active" : ""}`} onClick={() => setActive(messagesTab)}>
              {t("db.result.messages")}
              {results.some((r) => r.error) && <em className="db-err-dot">!</em>}
            </button>
            <span className="db-spacer" />
            {running && <span className="db-running">{t("db.run.running")}</span>}
            {!running && summary && <span className="db-summary">{summary}</span>}
            {shown?.docs && (
              <div className="db-seg">
                <button type="button" className={`btn-ghost btn-xs ${!asTable ? "active" : ""}`} onClick={() => setView(false)}>
                  <Braces size={13} /> {t("db.mongo.docsView")}
                </button>
                <button type="button" className={`btn-ghost btn-xs ${asTable ? "active" : ""}`} onClick={() => setView(true)}>
                  <Table2 size={13} /> {t("db.mongo.gridView")}
                </button>
              </div>
            )}
          </div>
          {shown?.docs ? (
            <>
              {asTable ? (
                <DbResultGrid
                  columns={columns}
                  rowCount={docs.length}
                  rowAt={(i) => columns.map((c) => asCell(getPath(docs[i], c.name)))}
                  resetKey={active}
                  onHeaderDoubleClick={(f) => (expanded.has(f) || docs.some((d) => isExpandable(getPath(d, f)))) && toggleExpand(f)}
                  onCellDoubleClick={(r, c) => {
                    const col = columns[c];
                    if (col && (isExpandable(getPath(docs[r], col.name)) || expanded.has(col.name))) toggleExpand(col.name);
                    else if (col) setValueView({ field: col.name, value: getPath(docs[r], col.name) });
                    return true;
                  }}
                  onOpenCell={(r, c) => columns[c] && setValueView({ field: columns[c].name, value: getPath(docs[r], columns[c].name) })}
                  onOpenRow={(r) => setValueView({ field: t("db.mongo.docTitle", { id: docs[r]._id === undefined ? "" : asCell(docs[r]._id) }), value: docs[r] })}
                />
              ) : (
                <div className="db-mongo-docs" key={active}>
                  {docs.map((d, i) => (
                    <div key={i} className="db-mongo-doc">
                      <div className="db-mongo-doc-tools">
                        <span className="db-mongo-doc-n">{i + 1}</span>
                      </div>
                      <JsonTree value={d} openDepth={1} className="db-mongo-json" />
                    </div>
                  ))}
                </div>
              )}
              {shown.hasMore && <div className="db-truncated">{t("db.shell.more", { count: docs.length })}</div>}
            </>
          ) : shown ? (
            <div className="db-row-json db-shell-value">
              <JsonTree value={shown.value ?? null} openDepth={3} />
            </div>
          ) : (
            <div className="db-messages">
              {results.length === 0 && !running && <div className="db-tree-muted">{t("db.result.none")}</div>}
              {results.map((r, i) => (
                <div key={i} className={`db-message ${r.error ? "error" : ""}`}>
                  <div className="db-message-sql">{r.text.length > 500 ? `${r.text.slice(0, 500)}…` : r.text}</div>
                  <div className="db-message-text">
                    {describe(r)}
                    {` · ${r.ms} ms`}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      </div>
      {valueView && (
        <DbModal title={valueView.field} onClose={() => setValueView(null)} wide>
          <div className="db-row-json">
            <JsonTree value={valueView.value ?? null} openDepth={4} />
          </div>
        </DbModal>
      )}
    </div>
  );
};
