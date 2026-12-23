import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { CheckCheck, FileDown } from "lucide-react";
import type { DataComparison, DataDiff } from "../../types/dbTools";
import { rowKey, selectedOps, selectRows, toggle } from "../../utils/dbTools";
import { Notice, Pager } from "./Controls";

interface Props {
  data: DataComparison;
  writable: boolean;
  onSave: () => void;
  onApply: (selected: Set<number>, allowDelete: boolean) => void;
}

const ops = ["insert", "update", "delete"] as const;
const PAGE = 75;

export function DataReview({ data, writable, onSave, onApply }: Props) {
  const { t } = useTranslation();
  const [allowDelete, setAllowDelete] = useState(false);
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [mode, setMode] = useState<DataDiff["op"] | "allRows">("allRows");
  const [page, setPage] = useState(0);
  const [focus, setFocus] = useState(0);
  const [preview, setPreview] = useState(false);
  const counts = useMemo(() => selectedOps(data, new Set(data.rows.keys())), [data]);
  const selectedCounts = useMemo(() => selectedOps(data, selected), [selected, data]);
  const indices = useMemo(() => data.rows.flatMap((r, i) => (mode === "allRows" || mode === r.op ? [i] : [])), [data, mode]);
  const visible = indices.slice(page * PAGE, (page + 1) * PAGE);
  const active = visible.includes(focus) ? focus : visible[0];
  const row = data.rows[active];
  const eligible = indices.filter((i) => allowDelete || data.rows[i].op !== "delete");
  const pages = Math.ceil(indices.length / PAGE);
  const abbreviated = useMemo(() => data.rows.some((r) => r.abbreviated), [data]);
  return (
    <>
      <div className="dbt-controls">
        <strong>{t("dbTools.columnSummary", { count: data.rows.length, equal: data.equal })}</strong>
        <span className="dbt-spacer" />
        <span>
          {t("dbTools.keys")} · {data.key.join(", ")}
        </span>
        <button className="btn-ghost btn-xs" onClick={onSave}>
          <FileDown size={13} />
          {t("dbTools.saveDiff")}
        </button>
      </div>
      {!!data.skipped.length && (
        <Notice>
          {t("dbTools.skipped")} · {data.skipped.join(", ")}
        </Notice>
      )}
      {abbreviated && <Notice warning>{t("dbTools.partial")}</Notice>}
      {!data.rows.length ? (
        <div className="dbt-empty">{t("dbTools.identical")}</div>
      ) : (
        <>
          <div className="dbt-controls dbt-modes">
            {(["allRows", ...ops] as const).map((op) => (
              <button
                key={op}
                aria-pressed={mode === op}
                className={`btn-ghost btn-xs dbt-${op}`}
                onClick={() => {
                  setMode(op);
                  setPage(0);
                  setFocus(-1);
                }}
              >
                {t(`dbTools.${op}`)} {op === "allRows" ? data.rows.length : counts[op]}
              </button>
            ))}
            <span className="dbt-spacer" />
            <Pager
              page={page}
              pages={pages}
              set={(p) => {
                setPage(p);
                setFocus(-1);
              }}
            />
          </div>
          <div className="dbt-scroll dbt-changes" key={`${mode}.${page}`}>
            <table className="dbt-grid">
              <thead>
                <tr>
                  <th>
                    <label>
                      <input
                        type="checkbox"
                        title={t("dbTools.selectAllDiff")}
                        disabled={!writable || !eligible.length}
                        checked={!!eligible.length && eligible.every((i) => selected.has(i))}
                        onChange={(e) => setSelected(selectRows(data, selected, indices, e.target.checked, allowDelete))}
                      />
                      {t("dbTools.op")}
                    </label>
                  </th>
                  <th>{t("dbTools.keys")}</th>
                  <th>{t("dbTools.changed")}</th>
                </tr>
              </thead>
              <tbody>
                {visible.map((i) => {
                  const item = data.rows[i];
                  return (
                    <tr
                      key={i}
                      className={`dbt-${item.op}${active === i ? " active" : ""}`}
                      onClick={() => {
                        setFocus(i);
                        setPreview(false);
                      }}
                    >
                      <td>
                        <label>
                          <input
                            type="checkbox"
                            checked={selected.has(i)}
                            disabled={!writable || (item.op === "delete" && !allowDelete)}
                            onChange={() => setSelected(toggle(selected, i))}
                          />
                          <span className="dbt-mark">{t(`dbTools.${item.op}`)}</span>
                        </label>
                      </td>
                      <td>
                        <button className="dbt-link" onClick={() => setFocus(i)}>
                          {rowKey(data, i)}
                        </button>
                      </td>
                      <td>
                        {item.changed.map((j) => data.columns[j]).join(", ") || t(item.op === "insert" ? "dbTools.sourceOnly" : "dbTools.targetOnly")}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
          <div className="dbt-controls dbt-detail-head">
            <strong>{t(preview ? "dbTools.sql" : "dbTools.rowDetail")}</strong>
            <span className="dbt-spacer" />
            <button className="btn-ghost btn-xs" onClick={() => setPreview(!preview)}>
              {t(preview ? "dbTools.rowDetail" : "dbTools.sql")}
            </button>
          </div>
          {preview ? (
            <pre className="dbt-sql dbt-detail">
              {(selected.size ? [...selected].sort((a, b) => a - b) : row ? [active] : []).map((i) => data.rows[i].sql + ";").join("\n")}
            </pre>
          ) : (
            row && (
              <div className="dbt-scroll dbt-detail">
                <table className="dbt-grid">
                  <thead>
                    <tr>
                      <th>{t("dbTools.column")}</th>
                      <th>{t("dbTools.source")}</th>
                      <th>{t("dbTools.target")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.columns.map((name, i) => (
                      <tr key={i} className={row.changed.includes(i) ? "dbt-modified" : ""}>
                        <td>{name}</td>
                        <td>{row.source?.[i] ?? "—"}</td>
                        <td>{row.target?.[i] ?? "—"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )
          )}
          {writable && !!counts.delete && (
            <div className="dbt-note dbt-warning">
              <label>
                <input
                  type="checkbox"
                  checked={allowDelete}
                  onChange={(e) => {
                    setAllowDelete(e.target.checked);
                    if (!e.target.checked) setSelected(new Set([...selected].filter((i) => data.rows[i].op !== "delete")));
                  }}
                />
                {t("dbTools.allowDelete")}
              </label>
              {allowDelete && <div>{t("dbTools.deleteHint")}</div>}
            </div>
          )}
          <div className="dbt-controls dbt-actions">
            {ops.map((op) => (
              <span className={`dbt-${op} dbt-mark`} key={op}>
                {t(`dbTools.${op}`)} {selectedCounts[op]}
              </span>
            ))}
            <span className="dbt-spacer" />
            {!writable && <span>{t("dbTools.error.readOnly")}</span>}
            <button className="btn-ghost btn-xs" onClick={() => setSelected(new Set())} disabled={!selected.size}>
              {t("dbTools.none")}
            </button>
            <button className="btn-primary btn-sm" disabled={!writable || !selected.size} onClick={() => onApply(selected, allowDelete)}>
              <CheckCheck size={14} />
              {t("dbTools.apply")} ({selected.size})
            </button>
          </div>
        </>
      )}
    </>
  );
}
