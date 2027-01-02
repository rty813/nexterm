import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { AlertTriangle, ChevronLeft, ChevronRight, Loader2, Plus, X } from "lucide-react";
import { db } from "../../services/db";
import { useToolPaneStates, type ToolPane } from "../../services/dbTools";
import type { Endpoint, Filter } from "../../types/dbTools";
import type { SessionConfig } from "../../types/domain";
import { connectionLabel, type savedConnections } from "../../utils/dbTools";

export const labelOf = (p: ToolPane) => connectionLabel(p.label, p.summary);
const SAVED = "saved:";

export function endpointText(pane: ToolPane | undefined, end: Endpoint, table?: string): string {
  return [pane && labelOf(pane), end.database, end.schema, table].filter(Boolean).join(" / ");
}

export function EndpointPicker({
  end,
  set,
  panes,
  side,
  reload,
  saved,
  onOpen,
  onShowPane,
}: {
  end: Endpoint;
  set: (end: Endpoint) => void;
  panes: ToolPane[];
  /** Saved sessions without a connected pane; picking one connects it in a background tab. */
  saved: ReturnType<typeof savedConnections>;
  onOpen: (session: SessionConfig) => string;
  onShowPane: (paneId: string) => void;
  side: "source" | "target";
  reload: number;
}) {
  const { t } = useTranslation();
  const pane = panes.find((p) => p.id === end.paneId);
  const states = useToolPaneStates();
  const opening = pane ? undefined : states.get(end.paneId);
  const [databases, setDatabases] = useState<string[]>([]);
  const [schemas, setSchemas] = useState<string[]>([]);
  const [error, setError] = useState("");
  useEffect(() => {
    let alive = true;
    setDatabases([]);
    setSchemas([]);
    setError("");
    if (!pane) return;
    void (async () => {
      const dbs = (await db.tree(pane.id, [])).map((n) => n.name);
      if (!alive) return;
      setDatabases(dbs);
      const database = dbs.includes(end.database)
        ? end.database
        : dbs.includes(pane.info.database)
          ? pane.info.database
          : dbs.length === 1
            ? dbs[0]
            : "";
      const list = pane.info.schemas && database ? (await db.tree(pane.id, [database])).map((n) => n.name) : [];
      if (!alive) return;
      setSchemas(list);
      const schema = list.includes(end.schema) ? end.schema : (list.find((n) => n === "public" || n === "dbo") ?? list[0] ?? "");
      if (end.database !== database || end.schema !== schema) set({ ...end, database, schema });
    })().catch((e) => {
      if (alive) setError(String(e));
    });
    return () => {
      alive = false;
    };
  }, [pane, end, set, reload]);
  const label = (key: string) => t(`dbTools.${side}`) + " · " + t(`dbTools.${key}`);
  return (
    <div className={`dbt-end dbt-${side}`}>
      <div className="dbt-label">
        {t(`dbTools.${side}`)} {pane?.info.readOnly && <span className="db-ro-badge">{t("dbTools.readonly")}</span>}
      </div>
      <select
        className="text-input"
        aria-label={label("pane")}
        value={end.paneId}
        title={pane && labelOf(pane)}
        onChange={(e) => {
          const pick = e.target.value;
          const found = pick.startsWith(SAVED) && saved.find((s) => s.session.id === pick.slice(SAVED.length));
          set({ paneId: found ? onOpen(found.session) : pick, database: "", schema: "" });
        }}
      >
        {!pane && <option value={end.paneId}>{opening?.label ?? t("dbTools.choose")}</option>}
        <optgroup label={t("dbTools.openConnections")}>
          {panes.map((p, i) => (
            <option key={p.id} value={p.id}>
              {i + 1} · {labelOf(p)}
            </option>
          ))}
        </optgroup>
        {saved.length > 0 && (
          <optgroup label={t("dbTools.savedConnections")}>
            {saved.map(({ session, label }) => (
              <option key={session.id} value={SAVED + session.id}>
                {label}
              </option>
            ))}
          </optgroup>
        )}
      </select>
      {opening && (
        <div className="dbt-opening" role="status">
          {opening.status === "connecting" || opening.status === "connected" ? <Loader2 size={13} className="spin" /> : <AlertTriangle size={13} />}
          <span>{t(opening.status === "connecting" || opening.status === "connected" ? "dbTools.connecting" : "dbTools.connectFailed")}</span>
          <button type="button" className="btn-ghost btn-xs" onClick={() => onShowPane(end.paneId)}>
            {t("dbTools.showPane")}
          </button>
        </div>
      )}
      <div className="dbt-line">
        <select
          className="text-input"
          aria-label={label("database")}
          value={end.database}
          onChange={(e) => set({ ...end, database: e.target.value, schema: "" })}
        >
          {!end.database && <option value="">{t("dbTools.choose")}</option>}
          {databases.map((n) => (
            <option key={n} value={n}>
              {n}
            </option>
          ))}
        </select>
        {pane?.info.schemas && (
          <select className="text-input" aria-label={label("namespace")} value={end.schema} onChange={(e) => set({ ...end, schema: e.target.value })}>
            {!schemas.length && <option>{t("dbTools.choose")}</option>}
            {schemas.map((n) => (
              <option key={n} value={n}>
                {n}
              </option>
            ))}
          </select>
        )}
      </div>
      {error && <div className="dbt-error">{error}</div>}
    </div>
  );
}

export function useTables(pane: ToolPane | undefined, end: Endpoint, reload: number) {
  const [list, setList] = useState<{ names: string[]; loading: boolean; error: string }>({ names: [], loading: false, error: "" });
  useEffect(() => {
    let alive = true;
    if (!pane || !end.database || (pane.info.schemas && !end.schema)) {
      setList({ names: [], loading: false, error: "" });
      return;
    }
    setList({ names: [], loading: true, error: "" });
    void db.tree(pane.id, [end.database, end.schema].filter(Boolean)).then(
      (nodes) => {
        if (alive) setList({ names: nodes.filter((n) => n.kind === "table").map((n) => n.name), loading: false, error: "" });
      },
      (e) => {
        if (alive) setList({ names: [], loading: false, error: String(e) });
      }
    );
    return () => {
      alive = false;
    };
  }, [pane, end, reload]);
  return list;
}

export function Filters({ columns, value, set, both }: { columns: string[]; value: Filter[]; set: (v: Filter[]) => void; both: boolean }) {
  const { t } = useTranslation();
  const change = (index: number, patch: Partial<Filter>) => set(value.map((f, i) => (i === index ? { ...f, ...patch } : f)));
  return (
    <div className="dbt-filters">
      <div className="dbt-line">
        <strong>{t("dbTools.filter")}</strong>
        <button
          type="button"
          className="btn-ghost btn-xs"
          disabled={!columns.length}
          onClick={() => set([...value, { column: columns[0], op: "=", value: "" }])}
        >
          <Plus size={13} />
          {t("dbTools.addFilter")}
        </button>
      </div>
      {value.map((f, i) => (
        <div key={i} className="dbt-line">
          <select className="text-input" aria-label={t("dbTools.column")} value={f.column} onChange={(e) => change(i, { column: e.target.value })}>
            {columns.map((c) => (
              <option key={c}>{c}</option>
            ))}
          </select>
          <select
            className="text-input dbt-op"
            aria-label={t("dbTools.op")}
            value={f.op}
            onChange={(e) => change(i, { op: e.target.value as Filter["op"] })}
          >
            {["=", "<>", "<", "<=", ">", ">=", "LIKE", "isNull", "notNull"].map((op) => (
              <option key={op} value={op}>
                {op === "isNull" ? "IS NULL" : op === "notNull" ? "IS NOT NULL" : op}
              </option>
            ))}
          </select>
          {f.op !== "isNull" && f.op !== "notNull" && (
            <input
              className="text-input"
              aria-label={t("dbTools.value")}
              placeholder={t("dbTools.value")}
              value={f.value}
              onChange={(e) => change(i, { value: e.target.value })}
            />
          )}
          <button type="button" className="btn-ghost btn-xs" title={t("dbTools.remove")} onClick={() => set(value.filter((_, j) => j !== i))}>
            <X size={13} />
          </button>
        </div>
      ))}
      {both && !!value.length && <p className="dbt-note">{t("dbTools.filterBoth")}</p>}
    </div>
  );
}

export function Pager({ page, set, pages }: { page: number; set: (page: number) => void; pages: number }) {
  const { t } = useTranslation();
  return pages <= 1 ? null : (
    <span className="dbt-pager">
      <button className="btn-ghost btn-xs" aria-label={t("dbTools.prev")} disabled={!page} onClick={() => set(page - 1)}>
        <ChevronLeft size={13} />
      </button>
      {t("dbTools.rowsPage", { page: page + 1, pages })}
      <button className="btn-ghost btn-xs" aria-label={t("dbTools.next")} disabled={page + 1 >= pages} onClick={() => set(page + 1)}>
        <ChevronRight size={13} />
      </button>
    </span>
  );
}

export const Notice: React.FC<React.PropsWithChildren<{ warning?: boolean }>> = ({ children, warning }) => (
  <div className={`dbt-note${warning ? " dbt-warning" : ""}`}>{children}</div>
);
