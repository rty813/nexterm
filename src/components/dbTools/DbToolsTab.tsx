import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowLeft, ArrowRight, ArrowRightLeft, CheckCircle2, Database, FileDown, Loader2, Play, RefreshCw } from "lucide-react";
import { backend } from "../../services/backend";
import { db } from "../../services/db";
import { dbPaneDirty } from "../../services/dbPanes";
import { runDbTool, useToolPanes, useToolPaneStates, type DbHost } from "../../services/dbTools";
import type { DbInfo } from "../../types/db";
import type { SessionConfig } from "../../types/domain";
import type {
  Columns,
  CopyOptions,
  CopyPlan,
  DataComparison,
  DataOptions,
  DataSummary,
  Endpoint,
  FileFormat,
  Filter,
  Pair,
  Results,
  SchemaComparison,
  ToolProgress,
  ToolRequest,
  ToolStart,
} from "../../types/dbTools";
import { availableTables, dependencyOrder, diffReport, outputName, savedConnections, selectedOps, tablePairs, toggle } from "../../utils/dbTools";
import { confirmAsk } from "../../utils/confirm";
import { EndpointPicker, endpointText, Filters, Notice, useTables } from "./Controls";
import { SchemaReview } from "./SchemaReview";
import { DataReview } from "./DataReview";
import { TableSelection } from "./TableSelection";
import "../../styles/dbTools.css";

interface Props {
  ownerId: string;
  info: DbInfo;
  start: ToolStart;
  visible: boolean;
  host?: DbHost;
  onShowPane: (paneId: string) => void;
  onDirty: (busy: boolean) => void;
  onToast: (s: string) => void;
}

/** What happens in a target database: new tables only, the targets recreated, or rows added. */
type CopyMode = "create" | "replace" | "append";

type Stage =
  | { kind: "schema"; tables: SchemaComparison[]; pairs: Pair[] }
  | { kind: "overview"; summaries: DataSummary[]; pairs: Pair[] }
  | { kind: "data"; data: DataComparison; pair: Pair; options: DataOptions }
  | { kind: "copy"; plans: { pair: Pair; plan: CopyPlan }[]; options: CopyOptions }
  | { kind: "done"; message: string };

function valid(end: Endpoint, info: DbInfo) {
  return !!end.database && (!info.schemas || !!end.schema);
}

export default function DbToolsTab({ ownerId, info, start, visible, host, onShowPane, onDirty, onToast }: Props) {
  const { t, i18n } = useTranslation();
  const { tool } = start;
  const all = useToolPanes();
  const panes = useMemo(() => all.filter((p) => p.info.engine === info.engine), [all, info.engine]);
  const saved = useMemo(
    () =>
      savedConnections(
        host?.sessions ?? [],
        info.engine,
        panes.map((p) => p.sessionId)
      ),
    [host?.sessions, info.engine, panes]
  );
  const states = useToolPaneStates();
  const [source, setSource] = useState<Endpoint>({ paneId: ownerId, database: start.database, schema: start.schema });
  const [target, setTarget] = useState<Endpoint>(() => {
    const other = panes.find((p) => p.id !== ownerId);
    return { paneId: other?.id ?? ownerId, database: other?.info.database ?? start.database, schema: start.schema };
  });
  const [reload, setReload] = useState(0);
  const [file, setFile] = useState(() => tool === "dictionary" || (tool === "transfer" && panes.length < 2 && !saved.length));
  const [format, setFormat] = useState<FileFormat>(tool === "dictionary" ? "markdown" : "sql");
  const [structure, setStructure] = useState(true);
  const [withData, setWithData] = useState(true);
  const [mode, setMode] = useState<CopyMode>("create");
  const create = mode !== "append";
  const replace = mode === "replace";
  const [selection, setSelection] = useState<Set<string> | null>(() => (start.table ? new Set([start.table]) : null));
  const [mapping, setMapping] = useState<Map<string, string>>(new Map());
  const [columns, setColumns] = useState<Columns | null>(null);
  const [columnError, setColumnError] = useState("");
  const [filters, setFilters] = useState<Filter[]>([]);
  const [keyIndex, setKeyIndex] = useState(0);
  const [exclude, setExclude] = useState(new Set<string>());
  const [stage, setStage] = useState<Stage | null>(null);
  const [overview, setOverview] = useState<Extract<Stage, { kind: "overview" }> | null>(null);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [error, setError] = useState("");
  const [progress, setProgress] = useState<ToolProgress | null>(null);
  const [committed, setCommitted] = useState(0);
  const running = useRef<{ id: string; paneId: string; cancelled: boolean } | null>(null);
  const scopeVersion = useRef(0);
  const mounted = useRef(true);
  const src = panes.find((p) => p.id === source.paneId);
  const dst = file ? undefined : panes.find((p) => p.id === target.paneId);
  const a = useTables(src, source, reload);
  const b = useTables(dst, target, reload);
  const targetNames = useMemo(() => new Set(b.names), [b.names]);
  const names = useMemo(() => availableTables(tool, a.names, b.names), [a.names, b.names, tool]);
  const picked = useMemo(
    () => (selection === null ? new Set(tool === "data" ? [] : names) : new Set(names.filter((n) => selection.has(n)))),
    [selection, tool, names]
  );
  const pairs = useMemo(() => tablePairs([...picked], mapping, a.names), [picked, mapping, a.names]);
  const single = stage?.kind === "data" ? stage.pair : pairs.length === 1 ? pairs[0] : undefined;
  const targetName = single?.target;
  const sourceName = single?.name;
  const data = tool === "data";
  const transfer = tool === "transfer";
  const schema = tool === "schema";
  const needsTarget = !file;
  const missing = !src || (needsTarget && !dst);
  const invalidScope = !valid(source, info) || (needsTarget && !valid(target, info));
  const pending = a.loading || (needsTarget && b.loading);
  const needsColumns = !!sourceName && ((data && !overview) || (transfer && withData));
  const key = columns?.keys[keyIndex];
  const atSource = endpointText(src, source, sourceName);
  const atTarget = endpointText(dst, target, targetName);
  const message = useCallback((e: unknown) => String(e).replace(/tools:([a-zA-Z]+)/g, (_, key) => t(`dbTools.error.${key}`)), [t]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (running.current) {
        running.current.cancelled = true;
        db.cancel(running.current.paneId, running.current.id);
      }
      onDirty(false);
    };
  }, [onDirty]);

  // Changing the scope or reconnecting must invalidate previews and choices.
  useEffect(() => {
    scopeVersion.current++;
    if (running.current) {
      running.current.cancelled = true;
      db.cancel(running.current.paneId, running.current.id);
    }
    setStage(null);
    setOverview(null);
    setCommitted(0);
    setError("");
  }, [source, target, src, dst, reload]);

  useEffect(() => setMapping(new Map()), [source, target, src, dst]);

  useEffect(() => {
    setColumns(null);
    setColumnError("");
    setFilters([]);
    setExclude(new Set());
    setKeyIndex(0);
    if (!src || !sourceName || !needsColumns || invalidScope || (data && (!dst || !targetName || !targetNames.has(targetName)))) return;
    const id = crypto.randomUUID();
    let alive = true;
    const task = data
      ? runDbTool({ action: "columns", source, target, pair: { name: sourceName, target: targetName! } }, id, () => {})
      : db
          .tableInfo(source.paneId, { database: source.database, schema: source.schema, name: sourceName, kind: "table" })
          .then((meta) => ({ keys: [], skipped: [], columns: meta.columns.map((c) => c.name) }));
    void task.then(
      (c) => {
        if (alive) setColumns(c);
      },
      (e) => {
        if (alive) setColumnError(message(e));
      }
    );
    return () => {
      alive = false;
      if (data) db.cancel(source.paneId, id);
    };
  }, [source, target, src, dst, sourceName, targetName, data, needsColumns, invalidScope, targetNames, message, reload]);

  const validate = () => {
    if (missing) {
      const state = states.get((src ? target : source).paneId)?.status;
      return !state ? "missingPane" : state === "error" || state === "disconnected" ? "connectFailed" : "connecting";
    }
    if (pending) return "loading";
    if (invalidScope) return "error.scope";
    if (!pairs.length) return "noTableSelected";
    if (!file && new Set(pairs.map((p) => p.target)).size !== pairs.length) return "duplicate";
    if (!file && pairs.some((p) => !p.target.trim())) return "error.table";
    if (
      !file &&
      source.paneId === target.paneId &&
      source.database === target.database &&
      source.schema === target.schema &&
      pairs.some((p) => p.name === p.target)
    )
      return "sameTable";
    if ((data && single) || (transfer && !file && !create)) {
      if (pairs.some((p) => !targetNames.has(p.target))) return "noTarget";
    }
    if (transfer && !file && mode === "create" && pairs.some((p) => targetNames.has(p.target))) return "error.exists";
    if (transfer && !file && !dst?.info.editable) return "error.readOnly";
    if (transfer && !withData && (file ? !structure : !create)) return "error.content";
    if (data && single && !key) return columns ? "error.noKey" : "loading";
    return "";
  };
  const invalid = validate();
  const cancel = () => {
    if (running.current) {
      running.current.cancelled = true;
      db.cancel(running.current.paneId, running.current.id);
      setCancelling(true);
    }
  };
  type Task = <R extends ToolRequest>(req: R) => Promise<Results[R["action"]]>;
  const work = async (fn: (task: Task) => Promise<void>) => {
    if (running.current || !mounted.current) return;
    const run = { id: crypto.randomUUID(), paneId: source.paneId, cancelled: false };
    running.current = run;
    const version = scopeVersion.current;
    const task: Task = async (req) => {
      if (run.cancelled) return Promise.reject("tools:cancelled");
      run.id = crypto.randomUUID();
      const result = await runDbTool(req, run.id, (p) => {
        if (running.current === run) setProgress(p);
      });
      if (version !== scopeVersion.current && req.action !== "copy" && req.action !== "apply" && req.action !== "export") {
        throw new Error(t("dbTools.missingPane"));
      }
      return result;
    };
    setBusy(true);
    onDirty(true);
    setCancelling(false);
    setProgress(null);
    setError("");
    try {
      await fn(task);
    } catch (e) {
      if (mounted.current) setError(message(e));
    } finally {
      running.current = null;
      if (mounted.current) {
        setBusy(false);
        onDirty(false);
      }
    }
  };

  const save = (ext: string, content: string) =>
    void work(async () => {
      const path = await backend.pickSavePath(t(ext === "sql" ? "dbTools.saveSql" : "dbTools.saveDiff"), outputName(source.database, tool, ext), [
        { name: ext.toUpperCase(), extensions: [ext] },
      ]);
      if (path) {
        await backend.writeTextFile(path, content);
        onToast(t("dbTools.exported", { path }));
      }
    });

  const compareSchema = (list: Pair[]) =>
    void work(async (task) => {
      const tables = await task({ action: "schema", source, target, pairs: list });
      setStage({ kind: "schema", tables, pairs: list });
    });
  const review = (pair: Pair, options: DataOptions) =>
    void work(async (task) => {
      const result = await task({ action: "compare", source, target, pair, options });
      setStage({ kind: "data", pair, data: result, options });
    });
  const checkTarget = () => {
    if (dst && (dst.id === ownerId ? dst.hasEdits() : dbPaneDirty(dst.id))) throw new Error(t("dbTools.pendingEdits"));
  };
  const run = () => {
    if (invalid) return;
    if (schema) return compareSchema(pairs);
    if (data && single) return review(single, { key, exclude: [...exclude], filters });
    void work(async (task) => {
      if (file) {
        const ext = format === "markdown" ? "md" : format;
        const path = await backend.pickSavePath(t("dbTools.export"), outputName(source.database, tool, format), [
          { name: format.toUpperCase(), extensions: [ext] },
        ]);
        if (!path) return;
        await task({
          action: "export",
          source,
          names: [...picked],
          path,
          options: {
            format,
            structure,
            data: withData,
            english: i18n.language.startsWith("en"),
            filters: single && withData ? filters : [],
          },
        });
        setStage({ kind: "done", message: t("dbTools.exported", { path }) });
      } else if (data) {
        const summaries = await task({ action: "overview", source, target, pairs });
        const current = { kind: "overview" as const, pairs, summaries };
        setOverview(current);
        setStage(current);
      } else if (transfer) {
        const options: CopyOptions = { create, replace, data: withData, filters: single && withData ? filters : [] };
        const previews = await task({ action: "copyPlan", source, target, pairs, options });
        const plans = previews.map((plan, i) => ({ pair: pairs[i], plan, target: pairs[i].target, parents: plan.parents }));
        if (create) {
          const renamed = new Set(pairs.filter((p) => p.name !== p.target).map((p) => p.name));
          if (plans.some((p) => p.parents.some((parent) => renamed.has(parent)))) throw new Error(t("dbTools.error.parentRename"));
        }
        const sorted = dependencyOrder(plans);
        if (!sorted.order) throw new Error(t("dbTools.error.cycle") + " " + sorted.cycle?.join(", "));
        setCommitted(0);
        setStage({ kind: "copy", plans: sorted.order, options });
      }
    });
  };

  const apply = (selected: Set<number>, allowDelete: boolean) => {
    if (stage?.kind !== "data" || !dst?.info.editable) return;
    void work(async (task) => {
      const counts = selectedOps(stage.data, selected);
      checkTarget();
      if (!(await confirmAsk(t("dbTools.applyConfirm", { source: atSource, target: atTarget, ...counts })))) return;
      checkTarget();
      const result = await task({
        action: "apply",
        source,
        target,
        pair: stage.pair,
        options: stage.options,
        stamp: stage.data.stamp,
        selected: [...selected],
        allowDelete,
      });
      dst.refresh(target.database, target.schema, stage.pair.target);
      setOverview(null);
      setStage({ kind: "done", message: t("dbTools.applied", { count: result.rows }) });
    });
  };
  const transmit = () => {
    if (stage?.kind !== "copy" || !dst?.info.editable || committed) return;
    void work(async (task) => {
      const rows = stage.plans.reduce((n, it) => n + it.plan.rows, 0);
      checkTarget();
      if (stage.options.replace) {
        const dropped = stage.plans.filter((it) => it.plan.drop);
        const counts = { tables: stage.plans.length, rows, dropped: dropped.length, discarded: dropped.reduce((n, it) => n + it.plan.discarded, 0) };
        const names = dropped.slice(0, 10).map((it) => it.pair.target).join(", ") + (dropped.length > 10 ? " …" : "");
        const question = t(dropped.length ? "dbTools.replaceConfirm" : "dbTools.copyConfirm", { source: atSource, target: atTarget, names, ...counts });
        if (!(await confirmAsk(question))) return;
        checkTarget();
        try {
          const result = await task({
            action: "replace",
            source,
            target,
            pairs: stage.plans.map((it) => it.pair),
            options: stage.options,
            stamps: stage.plans.map((it) => it.plan.stamp),
          });
          setStage({ kind: "done", message: t("dbTools.copyDone", { tables: counts.tables, rows: result.rows }) });
        } finally {
          // A MySQL run can fail after the new tables are in place.
          for (const { pair } of stage.plans) dst.refresh(target.database, target.schema, pair.target);
        }
        return;
      }
      if (!(await confirmAsk(t("dbTools.copyConfirm", { source: atSource, target: atTarget, tables: stage.plans.length, rows })))) return;
      let total = 0;
      let count = 0;
      for (const { pair, plan } of stage.plans) {
        checkTarget();
        setProgress({ side: "copy", table: pair.target, rows: 0 });
        const result = await task({ action: "copy", source, target, pair, options: stage.options, stamp: plan.stamp });
        total += result.rows;
        setCommitted(++count);
        dst.refresh(target.database, target.schema, pair.target);
      }
      setStage({ kind: "done", message: t("dbTools.copyDone", { tables: count, rows: total }) });
    });
  };

  const back = () => {
    setOverview(null);
    if (stage?.kind === "done" || committed > 0 || (error && stage?.kind === "copy")) {
      setReload((n) => n + 1);
      if (committed > 0 && stage?.kind === "copy") setSelection(new Set(stage.plans.slice(committed).map((p) => p.pair.name)));
    }
    setError("");
    setStage(null);
  };
  const exchange = () => {
    setSource(target);
    setTarget(source);
    if (single) {
      setSelection(new Set([single.target]));
    } else setSelection(null);
  };
  const errorText = error || (!stage && (a.error || b.error || columnError));
  const hint = schema ? "schemaScope" : data ? "dataScope" : !transfer ? "dictionaryHint" : file ? "exportHint" : replace ? "replaceHint" : "copyHint";
  const picker = { panes, saved, reload, onShowPane, onOpen: (session: SessionConfig) => host?.openInBackground(session) ?? "" };
  return (
    <div className="dbt" style={{ display: visible ? "flex" : "none" }}>
      <div className="dbt-controls dbt-head">
        <Database size={15} />
        <strong>{t(`dbTools.${tool}`)}</strong>
        <span className="dbt-spacer" />
        {stage?.kind === "data" && overview && (
          <button
            className="btn-ghost btn-xs"
            disabled={busy}
            onClick={() => {
              setError("");
              setStage(overview);
            }}
          >
            {t("dbTools.overviewBack")}
          </button>
        )}
        {stage ? (
          <button className="btn-ghost btn-xs" disabled={busy} onClick={back}>
            <ArrowLeft size={13} />
            {t("dbTools.back")}
          </button>
        ) : (
          <button className="btn-ghost btn-xs" disabled={busy} title={t("dbTools.refresh")} onClick={() => setReload((v) => v + 1)}>
            <RefreshCw size={13} />
            {t("dbTools.refresh")}
          </button>
        )}
      </div>
      {errorText && (
        <div className="dbt-error" role="alert">
          {errorText}
        </div>
      )}
      {error && committed > 0 && <Notice warning>{t("dbTools.partialCopy", { count: committed })}</Notice>}
      {busy && (
        <div className="dbt-controls dbt-running" role="status">
          <Loader2 size={15} className="spin" />
          {progress
            ? t(progress.side === "schema" ? "dbTools.progressSchema" : "dbTools.progress", {
                table: progress.table,
                rows: progress.rows.toLocaleString(),
              })
            : t("dbTools.working")}
          <span className="dbt-spacer" />
          <button className="btn-ghost btn-xs" disabled={cancelling} onClick={cancel}>
            {t(cancelling ? "dbTools.cancelPending" : "dbTools.cancel")}
          </button>
        </div>
      )}
      <fieldset className="dbt-work" disabled={busy}>
        {!!stage && (
          <div className="dbt-direction">
            <strong title={atSource}>{atSource}</strong>
            {!file && (
              <>
                <ArrowRight size={15} />
                <strong title={atTarget}>{atTarget}</strong>
              </>
            )}
          </div>
        )}
        {!stage && (
          <>
            <div className="dbt-setup">
              {transfer && (
                <div className="dbt-controls dbt-modes">
                  <strong>{t("dbTools.destination")}</strong>
                  <button aria-pressed={!file} className="btn-ghost btn-xs" onClick={() => setFile(false)}>
                    {t("dbTools.db")}
                  </button>
                  <button aria-pressed={file} className="btn-ghost btn-xs" onClick={() => setFile(true)}>
                    {t("dbTools.file")}
                  </button>
                </div>
              )}
              <div className="dbt-ends">
                <EndpointPicker end={source} set={setSource} side="source" {...picker} />
                {needsTarget && (
                  <>
                    <button className="btn-ghost btn-xs dbt-swap" onClick={exchange} title={t("dbTools.swap")}>
                      <ArrowRightLeft size={16} />
                    </button>
                    <EndpointPicker end={target} set={setTarget} side="target" {...picker} />
                  </>
                )}
              </div>
              {needsTarget && panes.length === 1 && !saved.length && <Notice>{t("dbTools.openOther")}</Notice>}
              {transfer && (
                <div className="dbt-controls">
                  {!file && (
                    <>
                      {(["create", "replace", "append"] as const).map((m) => (
                        <label key={m}>
                          <input
                            type="radio"
                            checked={mode === m}
                            onChange={() => {
                              setMode(m);
                              if (m !== "create") setWithData(true);
                            }}
                          />
                          {t(`dbTools.${m}`)}
                        </label>
                      ))}
                    </>
                  )}
                  {file && (
                    <label>
                      <input type="checkbox" checked={structure} onChange={(e) => setStructure(e.target.checked)} />
                      {t("dbTools.structure")}
                    </label>
                  )}
                  <label>
                    <input type="checkbox" checked={withData} disabled={!file && !create} onChange={(e) => setWithData(e.target.checked)} />
                    {t("dbTools.withData")}
                  </label>
                </div>
              )}
              {tool === "dictionary" && (
                <div className="dbt-controls">
                  <strong>{t("dbTools.format")}</strong>
                  {(["markdown", "html", "xlsx"] as const).map((f, i) => (
                    <label key={f}>
                      <input type="radio" checked={format === f} onChange={() => setFormat(f)} />
                      {["Markdown", "HTML", "Excel"][i]}
                    </label>
                  ))}
                </div>
              )}
              <Notice warning={hint === "replaceHint"}>{t(`dbTools.${hint}`)}</Notice>
              {data && !single && <Notice>{t("dbTools.overviewHint")}</Notice>}
              {pending ? (
                <div className="dbt-empty">{t("dbTools.loading")}</div>
              ) : (
                <TableSelection
                  tool={tool}
                  names={names}
                  source={a.names}
                  target={b.names}
                  showTarget={needsTarget}
                  create={transfer && create}
                  replace={transfer && !file && replace}
                  picked={picked}
                  setPicked={setSelection}
                  map={mapping}
                  setMap={setMapping}
                />
              )}
              {data && columns && !!key && (
                <div className="dbt-config">
                  <div className="dbt-line">
                    <strong>{t("dbTools.keys")}</strong>
                    <select
                      className="text-input"
                      aria-label={t("dbTools.keys")}
                      value={keyIndex}
                      onChange={(e) => {
                        const next = Number(e.target.value);
                        setKeyIndex(next);
                        setExclude(new Set([...exclude].filter((n) => !columns.keys[next].includes(n))));
                      }}
                    >
                      {columns.keys.map((cols, i) => (
                        <option key={i} value={i}>
                          {cols.join(" + ")}
                        </option>
                      ))}
                    </select>
                  </div>
                  <details>
                    <summary>
                      {t("dbTools.excluded")} ({exclude.size})
                    </summary>
                    <div className="dbt-controls">
                      {columns.columns
                        .filter((n) => !key.includes(n))
                        .map((n) => (
                          <label key={n}>
                            <input type="checkbox" checked={exclude.has(n)} onChange={() => setExclude(toggle(exclude, n))} />
                            {n}
                          </label>
                        ))}
                    </div>
                  </details>
                  {columns.skipped.length > 0 && (
                    <Notice warning>
                      {t("dbTools.skipped")} · {columns.skipped.join(", ")}
                      <br />
                      {t("dbTools.skippedHint")}
                    </Notice>
                  )}
                </div>
              )}
              {needsColumns && columns && <Filters columns={columns.columns} value={filters} set={setFilters} both={data} />}
              {transfer && withData && !single && <Notice>{t("dbTools.filterOne")}</Notice>}
            </div>
            <div className="dbt-controls dbt-actions">
              {invalid && !errorText && <span className="dbt-muted">{t(`dbTools.${invalid}`)}</span>}
              <span className="dbt-spacer" />
              <button className="btn-primary btn-sm" disabled={!!invalid || !!(a.error || b.error || columnError)} onClick={run}>
                {file ? <FileDown size={14} /> : <Play size={13} />}
                {t(file ? "dbTools.export" : transfer ? "dbTools.previewCopy" : "dbTools.compare")}
              </button>
            </div>
          </>
        )}
        {stage?.kind === "schema" && (
          <SchemaReview
            key={JSON.stringify(stage.pairs)}
            tables={stage.tables}
            pairs={stage.pairs}
            engine={info.engine}
            onRename={compareSchema}
            onOpen={(sql) => dst?.query(target.database, target.schema, sql)}
            onSave={save}
            onCopy={(sql) => void backend.writeClipboard(sql).then(() => onToast(t("dbTools.copied")))}
          />
        )}
        {stage?.kind === "overview" && (
          <>
            <div className="dbt-controls">
              <strong>{t("dbTools.tableCount", { tables: stage.pairs.length })}</strong>
              <span className="dbt-spacer" />
              <button className="btn-ghost btn-xs" onClick={run}>
                {t("dbTools.recheck")}
              </button>
              <button
                className="btn-ghost btn-xs"
                onClick={() =>
                  save(
                    "json",
                    JSON.stringify(
                      stage.pairs.map((pair, i) => ({ ...pair, ...stage.summaries[i] })),
                      null,
                      2
                    )
                  )
                }
              >
                {t("dbTools.saveDiff")}
              </button>
            </div>
            <Notice>{t("dbTools.overviewScope")}</Notice>
            <div className="dbt-scroll">
              <table className="dbt-grid dbt-overview">
                <thead>
                  <tr>
                    {["table", "insert", "update", "delete", "equal", "keys"].map((k) => (
                      <th key={k}>{t(`dbTools.${k}`)}</th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {stage.summaries.map((s, i) => {
                    const pair = stage.pairs[i];
                    return (
                      <tr key={i}>
                        <td>
                          <button className="dbt-link" disabled={!!s.error} onClick={() => review(pair, { key: s.key })}>
                            {pair.name}
                            {pair.target !== pair.name && ` → ${pair.target}`}
                          </button>
                          <button
                            className="btn-ghost btn-xs"
                            onClick={() => {
                              setSelection(new Set([pair.name]));
                              back();
                            }}
                          >
                            {t("dbTools.configureTable")}
                          </button>
                        </td>
                        {s.error ? (
                          <td colSpan={5} className="dbt-risk">
                            {message(s.error)}
                          </td>
                        ) : (
                          <>
                            <td className="dbt-mark dbt-insert">{s.insert}</td>
                            <td className="dbt-mark dbt-update">{s.update}</td>
                            <td className="dbt-mark dbt-delete">{s.delete}</td>
                            <td>{s.equal}</td>
                            <td>
                              {s.key.join(", ")}
                              {!!s.skipped.length && (
                                <div className="dbt-muted">
                                  {t("dbTools.skipped")} · {s.skipped.join(", ")}
                                </div>
                              )}
                            </td>
                          </>
                        )}
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </>
        )}
        {stage?.kind === "data" && (
          <>
            {info.engine === "postgres" && <Notice>{t("dbTools.postgresHint")}</Notice>}
            <DataReview
              data={stage.data}
              writable={!!dst?.info.editable}
              onApply={apply}
              onSave={() => save("json", diffReport(stage.pair, stage.data, atSource, atTarget))}
            />
          </>
        )}
        {stage?.kind === "copy" && (
          <>
            <div className="dbt-controls">
              <strong>{t("dbTools.total", { tables: stage.plans.length, rows: stage.plans.reduce((sum, p) => sum + p.plan.rows, 0) })}</strong>
              <span className="dbt-badge">{t(`dbTools.${mode}`)}</span>
            </div>
            <div className="dbt-scroll">
              {stage.plans.map(({ pair, plan }, i) => (
                <details key={i} open={i === 0} className="dbt-section">
                  <summary>
                    <strong>
                      {pair.name} → {pair.target}
                    </strong>{" "}
                    · {t("dbTools.tableRows", { rows: plan.rows })} · {t(i < committed ? "dbTools.committed" : "dbTools.pending")}
                  </summary>
                  {plan.drop && <Notice warning>{t("dbTools.dropNotice", { table: pair.target, rows: plan.discarded.toLocaleString() })}</Notice>}
                  {withData && <p>{plan.columns.join(", ")}</p>}
                  <pre className="dbt-sql">
                    {[plan.drop, ...plan.ddl, plan.query]
                      .filter(Boolean)
                      .map((s) => s + ";")
                      .join("\n")}
                  </pre>
                </details>
              ))}
            </div>
            {create && <Notice>{t("dbTools.ddlHint")}</Notice>}
            {replace && <Notice>{t(info.engine === "mysql" ? "dbTools.replaceMysql" : "dbTools.replaceAtomic")}</Notice>}
            {info.engine === "mysql" && mode === "create" && <Notice warning>{t("dbTools.mysqlHint")}</Notice>}
            {info.engine === "postgres" && !create && <Notice warning>{t("dbTools.postgresHint")}</Notice>}
            <div className="dbt-controls dbt-actions">
              <span>{t("dbTools.confirmDirection")}</span>
              <span className="dbt-spacer" />
              <button className="btn-primary btn-sm" disabled={!dst?.info.editable || !!committed} onClick={transmit}>
                <Play size={13} />
                {t("dbTools.copyNow")}
              </button>
            </div>
          </>
        )}
        {stage?.kind === "done" && (
          <div className="dbt-empty dbt-done">
            <CheckCircle2 size={26} />
            <strong>{stage.message}</strong>
            <button className="btn-ghost btn-sm" onClick={back}>
              {t("dbTools.back")}
            </button>
          </div>
        )}
      </fieldset>
    </div>
  );
}
