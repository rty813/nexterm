import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { AlertTriangle, ChevronDown, ChevronRight, Copy, FileCode2, FileDown } from "lucide-react";
import type { Pair, SchemaComparison } from "../../types/dbTools";
import { safeChanges, schemaScript, toggle } from "../../utils/dbTools";
import { Notice } from "./Controls";

interface Props {
  tables: SchemaComparison[];
  pairs: Pair[];
  engine: string;
  onRename: (pairs: Pair[]) => void;
  onOpen: (sql: string) => void;
  onCopy: (sql: string) => void;
  onSave: (ext: string, content: string) => void;
}

function Rename({ table, pair, update }: { table: SchemaComparison; pair: Pair; update: (renames: [string, string][]) => void }) {
  const { t } = useTranslation();
  const [source, setSource] = useState("");
  const [target, setTarget] = useState("");
  const prev = pair.renames ?? [];
  const missing = table.sourceColumns.filter((c) => !table.targetColumns.includes(c) && !prev.some(([n]) => n === c));
  const extra = table.targetColumns.filter((c) => !table.sourceColumns.includes(c) && !prev.some(([, n]) => n === c));
  if (!prev.length && (!missing.length || !extra.length)) return null;
  return (
    <div className="dbt-line dbt-rename">
      {!!missing.length && !!extra.length && (
        <>
          <select className="text-input" aria-label={t("dbTools.targetColumn")} value={target} onChange={(e) => setTarget(e.target.value)}>
            <option value="">{t("dbTools.targetColumn")}</option>
            {extra.map((n) => (
              <option key={n}>{n}</option>
            ))}
          </select>
          <span>→</span>
          <select className="text-input" aria-label={t("dbTools.sourceColumn")} value={source} onChange={(e) => setSource(e.target.value)}>
            <option value="">{t("dbTools.sourceColumn")}</option>
            {missing.map((n) => (
              <option key={n}>{n}</option>
            ))}
          </select>
          <button className="btn-ghost btn-xs" disabled={!source || !target} onClick={() => update([...prev, [source, target]])}>
            {t("dbTools.mapRename")}
          </button>
        </>
      )}
      {!!prev.length && (
        <button className="btn-ghost btn-xs" onClick={() => update([])}>
          {t("dbTools.resetRename")}
        </button>
      )}
    </div>
  );
}

export function SchemaReview({ tables, pairs, engine, onRename, onOpen, onCopy, onSave }: Props) {
  const { t } = useTranslation();
  const [selected, setSelected] = useState(() => safeChanges(tables));
  const [closed, setClosed] = useState(() => {
    let expanded = 0;
    return new Set(tables.flatMap((table, i) => (table.changes.length && ++expanded > 10 ? [i] : [])));
  });
  const [showAll, setShowAll] = useState(false);
  const [preview, setPreview] = useState(true);
  const script = useMemo(() => schemaScript(tables, selected, engine), [tables, selected, engine]);
  const count = tables.reduce((n, item) => n + item.changes.length, 0);
  return (
    <>
      <div className="dbt-controls">
        <strong>{t("dbTools.summary", { tables: tables.length, count })}</strong>
        <label>
          <input type="checkbox" checked={showAll} onChange={(e) => setShowAll(e.target.checked)} />
          {t("dbTools.showEqual")}
        </label>
        <span className="dbt-spacer" />
        <button className="btn-ghost btn-xs" onClick={() => setSelected(safeChanges(tables))}>
          {t("dbTools.safe")}
        </button>
        <button className="btn-ghost btn-xs" onClick={() => setSelected(new Set())}>
          {t("dbTools.none")}
        </button>
      </div>
      <div className="dbt-scroll">
        {!count && <div className="dbt-empty">{t("dbTools.identical")}</div>}
        {tables.map((table, i) => {
          const open = !closed.has(i);
          const title = table.name === table.target ? table.name : `${table.name} → ${table.target}`;
          return !table.changes.length && !showAll ? null : (
            <section className="dbt-section" key={i}>
              <button className="dbt-heading" onClick={() => setClosed(toggle(closed, i))} aria-expanded={open}>
                {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                <strong>{title}</strong>
                <span className="dbt-badge">{table.changes.length || t("dbTools.equal")}</span>
              </button>
              {open && table.changes.length > 0 && (
                <>
                  {engine !== "sqlserver" && (
                    <Rename table={table} pair={pairs[i]} update={(renames) => onRename(pairs.map((p, k) => (i === k ? { ...p, renames } : p)))} />
                  )}
                  <table className="dbt-grid">
                    <thead>
                      <tr>
                        <th>{t("dbTools.op")}</th>
                        <th>{t("dbTools.source")}</th>
                        <th>{t("dbTools.target")}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {table.changes.map((c, j) => {
                        const id = `${i}.${j}`;
                        return (
                          <tr key={id} className={c.target === null ? "dbt-insert" : c.source === null ? "dbt-delete" : "dbt-update"}>
                            <td>
                              <label className="dbt-choice">
                                <input
                                  type="checkbox"
                                  disabled={!c.sql.length}
                                  checked={selected.has(id)}
                                  onChange={() => setSelected(toggle(selected, id))}
                                />
                                <span className="dbt-mark">{c.target === null ? "+" : c.source === null ? "−" : "Δ"}</span>
                                <span>
                                  <small>{t(`dbTools.${c.kind}`)}</small> {c.name}
                                </span>
                                {c.risk && (
                                  <span title={t("dbTools.danger")} className="dbt-risk">
                                    <AlertTriangle size={13} />
                                  </span>
                                )}
                              </label>
                              {!c.sql.length && <small className="dbt-risk">{t("dbTools.manual")}</small>}
                            </td>
                            <td>
                              {c.kind === "table" && c.source === null ? (
                                <small className="dbt-risk">{t("dbTools.sourceMissing")}</small>
                              ) : (
                                (c.source ?? "—")
                              )}
                            </td>
                            <td>{c.target ?? "—"}</td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </>
              )}
            </section>
          );
        })}
      </div>
      <Notice warning>{t("dbTools.riskHint")}</Notice>
      {preview && script && <pre className="dbt-sql">{script}</pre>}
      <div className="dbt-controls dbt-actions">
        <button className="btn-ghost btn-xs" onClick={() => setPreview(!preview)} disabled={!script}>
          {t(preview ? "dbTools.hideSql" : "dbTools.showSql")}
        </button>
        <button className="btn-ghost btn-xs" onClick={() => onSave("json", JSON.stringify(tables, null, 2))}>
          <FileDown size={13} />
          {t("dbTools.saveDiff")}
        </button>
        <button className="btn-ghost btn-xs" disabled={!script} onClick={() => onCopy(script)}>
          <Copy size={13} />
          {t("dbTools.copySql")}
        </button>
        <button className="btn-ghost btn-xs" disabled={!script} onClick={() => onSave("sql", script)}>
          {t("dbTools.saveSql")}
        </button>
        <span className="dbt-spacer" />
        <span>{t("dbTools.selected", { number: selected.size })}</span>
        <button className="btn-primary btn-sm" disabled={!script} onClick={() => onOpen(script)}>
          <FileCode2 size={14} />
          {t("dbTools.openEditor")}
        </button>
      </div>
    </>
  );
}
