import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronDown, ChevronRight, Info, Loader2 } from "lucide-react";
import { db } from "../services/db";
import { formatBytes } from "../utils/dbCell";
import { numberOf } from "../utils/dbMongo";

/** What is selected in the object tree. */
export interface InfoTarget {
  path: string[];
  kind: string;
  name: string;
}

type Item = { key: string; value: unknown };

const SIZE_KEYS = new Set(["total_size", "data_size", "index_size", "free_size", "storage_size", "avg_size"]);
const COUNT_KEYS = new Set(["rows", "rows_estimate", "documents", "tables", "views", "indexes", "collections", "columns", "auto_increment"]);

/** A panel value as text: sizes in KB / MB / GB, counts with separators, dates in local time. */
export function infoText(key: string, value: unknown): string {
  if (value === null || value === undefined) return "";
  if (typeof value === "boolean") return value ? "✓" : "✗";
  const n = typeof value === "number" ? value : typeof value === "string" && /^-?\d+(\.\d+)?$/.test(value) ? Number(value) : typeof value === "object" ? numberOf(value) : NaN;
  if (SIZE_KEYS.has(key) && Number.isFinite(n)) return formatBytes(Math.round(n));
  if (COUNT_KEYS.has(key) && Number.isFinite(n)) return Math.round(n).toLocaleString();
  if ((key === "created" || key === "updated") && typeof value === "string") {
    const ms = Date.parse(value.replace(" ", "T"));
    if (!Number.isNaN(ms)) return new Date(ms).toLocaleString();
  }
  return typeof value === "string" ? value : JSON.stringify(value);
}

const OPEN_KEY = "nexterm.db.infoOpen";

/** The panel under the object tree: size, counts and settings of the selected database / table / collection. */
export const DbObjectInfo: React.FC<{ paneId: string; target: InfoTarget | null; reloadKey?: number }> = ({ paneId, target, reloadKey = 0 }) => {
  const { t } = useTranslation();
  const [open, setOpen] = useState(() => localStorage.getItem(OPEN_KEY) !== "0");
  const [items, setItems] = useState<Item[] | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    if (!open || !target) return;
    let alive = true;
    setLoading(true);
    setError("");
    // A quick run of clicks asks once, for the last one.
    const timer = window.setTimeout(() => {
      db.objectInfo(paneId, target.path, target.kind).then(
        (list) => alive && (setItems(list), setLoading(false)),
        (e) => alive && (setItems(null), setError(String(e)), setLoading(false))
      );
    }, 150);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [paneId, target, open, reloadKey]);

  const toggle = () => {
    setOpen((v) => {
      localStorage.setItem(OPEN_KEY, v ? "0" : "1");
      return !v;
    });
  };

  return (
    <div className={`db-info ${open ? "open" : ""}`}>
      <button type="button" className="db-info-head" onClick={toggle}>
        {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
        <Info size={12} />
        <span>{t("db.info.title")}</span>
        {target && <span className="db-info-name">{target.name}</span>}
        {loading && <Loader2 size={11} className="spin" />}
      </button>
      {open && (
        <div className="db-info-body">
          {!target ? (
            <div className="db-info-empty">{t("db.info.pick")}</div>
          ) : error ? (
            <div className="db-info-empty db-info-error" title={error}>
              {error}
            </div>
          ) : items && items.length === 0 && !loading ? (
            <div className="db-info-empty">{t("db.info.none")}</div>
          ) : (
            <dl className="db-info-list">
              <dt>{t("db.info.kind")}</dt>
              <dd>{t(`db.info.kinds.${target.kind}`, { defaultValue: target.kind })}</dd>
              {(items ?? []).map((x) => {
                const text = infoText(x.key, x.value);
                return (
                  <React.Fragment key={x.key}>
                    <dt>{t(`db.info.keys.${x.key}`, { defaultValue: x.key })}</dt>
                    <dd title={text}>{text}</dd>
                  </React.Fragment>
                );
              })}
            </dl>
          )}
        </div>
      )}
    </div>
  );
};
