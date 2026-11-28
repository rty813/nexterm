import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronLeft, ChevronRight, ChevronsLeft, ChevronsRight, Hash, Square } from "lucide-react";
import { FETCH_SIZES, PAGE_SIZES, pageCount, parseRowLimit } from "../utils/dbRows";

interface Props {
  /** Rows fetched by the last query (new rows not saved yet included). */
  total: number;
  /** Position of the fetched rows in the whole result. */
  fetchOffset: number;
  /** Rows one query fetches; 0 for all. */
  fetchLimit: number;
  /** Most rows "all" and a custom size may ask for. */
  maxFetch: number;
  onFetchLimit: (n: number) => void;
  /** The server has rows after the fetched ones. */
  hasMore: boolean;
  /** "All rows" stopped at `maxFetch`. */
  cut?: boolean;
  onBatch: (offset: number) => void;
  page: number;
  pageSize: number;
  onPage: (page: number) => void;
  onPageSize: (n: number) => void;
  /** Rows the whole result has, once counted. */
  count: number | null;
  onCount: () => void;
  loading: boolean;
}

/**
 * The status bar's row controls: how many rows a query fetches (and the batches before / after
 * them), and the pages the fetched rows are shown in.
 */
export const DbPager: React.FC<Props> = (p) => {
  const { t } = useTranslation();
  const [custom, setCustom] = useState<string | null>(null);
  const pages = pageCount(p.total, p.pageSize);
  const from = p.total ? p.page * p.pageSize + 1 : 0;
  const to = Math.min(p.total, (p.page + 1) * p.pageSize);
  const batch = p.fetchLimit || p.total;
  const fetchSizes = FETCH_SIZES.includes(p.fetchLimit) || p.fetchLimit === 0 ? FETCH_SIZES : [...FETCH_SIZES, p.fetchLimit].sort((a, b) => a - b);
  const pageSizes = PAGE_SIZES.includes(p.pageSize) ? PAGE_SIZES : [...PAGE_SIZES, p.pageSize].sort((a, b) => a - b);
  const applyCustom = () => {
    const n = custom === null ? null : parseRowLimit(custom, p.maxFetch);
    setCustom(null);
    if (n !== null) p.onFetchLimit(n);
  };

  return (
    <div className="db-pager">
      {p.cut && <span className="db-page-cut">{t("db.pager.cut", { max: p.maxFetch.toLocaleString() })}</span>}
      <span className="db-pager-rows" title={t("db.pager.rowsTip")}>
        {p.total ? `${(p.fetchOffset + from).toLocaleString()}–${(p.fetchOffset + to).toLocaleString()}` : "0"}
        {p.count !== null && ` / ${p.count.toLocaleString()}`}
      </span>
      <button type="button" className="btn-ghost btn-xs" title={t("db.table.count")} onClick={p.onCount} disabled={p.loading}>
        <Hash size={13} />
      </button>
      <span className="db-sep" />
      <button type="button" className="btn-ghost btn-xs" title={t("db.pager.prev")} disabled={p.page === 0} onClick={() => p.onPage(p.page - 1)}>
        <ChevronLeft size={13} />
      </button>
      <span className="db-pager-page">{t("db.pager.page", { page: p.page + 1, pages })}</span>
      <button type="button" className="btn-ghost btn-xs" title={t("db.pager.next")} disabled={p.page >= pages - 1} onClick={() => p.onPage(p.page + 1)}>
        <ChevronRight size={13} />
      </button>
      <select className="text-input db-page-size" value={String(p.pageSize)} title={t("db.pager.pageSizeTip")} onChange={(e) => p.onPageSize(Number(e.target.value))}>
        {pageSizes.map((n) => (
          <option key={n} value={n}>
            {t("db.table.perPage", { count: n })}
          </option>
        ))}
      </select>
      <span className="db-sep" />
      <span className="db-pager-label">{t("db.pager.fetch")}</span>
      {custom !== null ? (
        <input
          className={`text-input db-page-custom ${parseRowLimit(custom, p.maxFetch) === null ? "invalid" : ""}`}
          autoFocus
          inputMode="numeric"
          value={custom}
          title={t("db.table.customTip", { max: p.maxFetch.toLocaleString() })}
          onChange={(e) => setCustom(e.target.value)}
          onBlur={applyCustom}
          onKeyDown={(e) => {
            if (e.key === "Enter") applyCustom();
            else if (e.key === "Escape") setCustom(null);
          }}
        />
      ) : (
        <select
          className="text-input db-page-size"
          value={String(p.fetchLimit)}
          title={t("db.pager.fetchTip")}
          onChange={(e) => (e.target.value === "custom" ? setCustom(String(p.fetchLimit || 10000)) : p.onFetchLimit(Number(e.target.value)))}
        >
          {fetchSizes.map((n) => (
            <option key={n} value={n}>
              {t("db.pager.rows", { count: n, rows: n.toLocaleString() })}
            </option>
          ))}
          <option value="0">{t("db.table.allRows")}</option>
          <option value="custom">{t("db.table.customPage")}</option>
        </select>
      )}
      {(p.fetchOffset > 0 || p.hasMore) && (
        <>
          <button type="button" className="btn-ghost btn-xs" title={t("db.pager.prevBatch", { count: batch })} disabled={p.fetchOffset === 0 || p.loading} onClick={() => p.onBatch(Math.max(0, p.fetchOffset - batch))}>
            <ChevronsLeft size={13} />
          </button>
          <button type="button" className="btn-ghost btn-xs" title={t("db.pager.nextBatch", { count: batch })} disabled={!p.hasMore || p.loading} onClick={() => p.onBatch(p.fetchOffset + batch)}>
            <ChevronsRight size={13} />
          </button>
        </>
      )}
    </div>
  );
};

/** A bar and a box over a grid while its query runs: time taken, and a button that stops it. */
export const DbLoading: React.FC<{ loading: boolean; onCancel?: () => void }> = ({ loading, onCancel }) => {
  const { t } = useTranslation();
  const [secs, setSecs] = useState(0);
  useEffect(() => {
    if (!loading) return;
    setSecs(0);
    const start = Date.now();
    const timer = window.setInterval(() => setSecs(Math.floor((Date.now() - start) / 1000)), 500);
    return () => window.clearInterval(timer);
  }, [loading]);
  if (!loading) return null;
  return (
    <div className="db-loading">
      <div className="db-loading-bar" />
      <div className="db-loading-box">
        <span className="db-spinner" />
        <div className="db-loading-text">
          <strong>{t("db.pager.querying")}</strong>
          <span>{t("db.pager.elapsed", { count: secs })}</span>
        </div>
        {onCancel && (
          <button type="button" className="btn-ghost db-loading-cancel" onClick={onCancel}>
            <Square size={12} /> {t("db.pager.cancelQuery")}
          </button>
        )}
      </div>
    </div>
  );
};
