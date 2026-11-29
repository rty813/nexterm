import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { FolderOpen } from "lucide-react";
import { db } from "../services/db";
import { backend } from "../services/backend";
import type { MongoImportOptions, MongoImportPreview } from "../types/db";
import { DbModal } from "./DbDialogs";
import { JsonTree } from "./JsonTree";

/**
 * Import a JSON or CSV file into a collection. JSON: an array of documents, or documents one
 * after another (mongoexport). CSV: each column becomes a field (renamed or skipped here);
 * `a.b` names make sub-documents.
 */
export const DbMongoImportDialog: React.FC<{
  paneId: string;
  database: string;
  collection: string;
  onClose: () => void;
  onDone: (msg: string) => void;
}> = ({ paneId, database, collection, onClose, onDone }) => {
  const { t } = useTranslation();
  const [path, setPath] = useState("");
  const [format, setFormat] = useState("");
  const [delimiter, setDelimiter] = useState("");
  const [header, setHeader] = useState(true);
  const [infer, setInfer] = useState(true);
  const [empty, setEmpty] = useState<MongoImportOptions["empty"]>("skip");
  const [fields, setFields] = useState<(string | null)[]>([]);
  const [preview, setPreview] = useState<MongoImportPreview | null>(null);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(0);
  const [error, setError] = useState("");

  const options = (): MongoImportOptions => ({ format, delimiter, header, fields: preview?.format === "csv" ? fields : [], infer, empty });

  useEffect(() => {
    if (!path) return;
    let alive = true;
    setError("");
    void db
      .mongoImportPreview(path, { format, delimiter, header, fields: [], infer, empty })
      .then((p) => {
        if (!alive) return;
        setPreview(p);
        if (p.format === "csv") {
          if (!delimiter) setDelimiter(p.delimiter);
          setFields(p.headers.map((h) => h.trim() || null));
        }
      })
      .catch((e) => alive && (setPreview(null), setError(String(e))));
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path, format, delimiter, header]);

  const pick = async () => {
    const p = await backend.pickFile(t("db.mongo.import.title", { name: collection }), ["json", "jsonl", "ndjson", "csv", "tsv", "txt"]);
    if (p) {
      setDelimiter("");
      setFormat("");
      setPath(p);
    }
  };

  const start = async () => {
    if (!preview) return;
    setBusy(true);
    setError("");
    try {
      const n = await db.mongoImport(paneId, database, collection, path, options(), (p) => p.type === "rows" && setDone(p.done));
      onDone(t("db.mongo.import.done", { count: n, name: collection }));
      onClose();
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  };

  const csv = preview?.format === "csv" ? preview : null;
  const canStart = Boolean(preview) && (!csv || fields.some((f) => f && f.trim()));

  return (
    <DbModal
      title={t("db.mongo.import.title", { name: collection })}
      onClose={() => !busy && onClose()}
      wide
      footer={
        <>
          {busy && <span className="db-modal-note">{t("db.import.progress", { count: done, total: preview?.total ?? 0 })}</span>}
          {error && <span className="db-modal-error">{error}</span>}
          <button type="button" className="btn-ghost" onClick={onClose} disabled={busy}>
            {t("db.cancel")}
          </button>
          <button type="button" className="btn-primary" onClick={() => void start()} disabled={busy || !canStart}>
            {t("db.mongo.import.start", { count: preview?.total ?? 0 })}
          </button>
        </>
      }
    >
      <div className="db-form">
        <div className="field">
          <span>{t("db.import.file")}</span>
          <div className="input-with-btn">
            <input className="text-input" value={path} readOnly placeholder={t("db.mongo.import.pick")} onClick={() => void pick()} />
            <button type="button" className="btn-secondary" onClick={() => void pick()}>
              <FolderOpen size={14} />
            </button>
          </div>
        </div>
        <div className="form-grid-3">
          <label className="field">
            <span>{t("db.mongo.import.format")}</span>
            <select className="text-input" value={format} onChange={(e) => setFormat(e.target.value)}>
              <option value="">{t("db.import.auto")}{preview ? ` (${preview.format.toUpperCase()})` : ""}</option>
              <option value="json">JSON</option>
              <option value="csv">CSV</option>
            </select>
          </label>
          {csv && (
            <>
              <label className="field">
                <span>{t("db.import.delimiter")}</span>
                <select className="text-input" value={delimiter} onChange={(e) => setDelimiter(e.target.value)}>
                  <option value="">{t("db.import.auto")}</option>
                  <option value=",">,</option>
                  <option value=";">;</option>
                  <option value="\t">Tab</option>
                  <option value="|">|</option>
                </select>
              </label>
              <label className="field">
                <span>{t("db.mongo.import.empty")}</span>
                <select className="text-input" value={empty} onChange={(e) => setEmpty(e.target.value as MongoImportOptions["empty"])}>
                  <option value="skip">{t("db.mongo.import.emptySkip")}</option>
                  <option value="null">null</option>
                  <option value="text">{t("db.mongo.import.emptyText")}</option>
                </select>
              </label>
            </>
          )}
        </div>
        {csv && (
          <div className="form-grid-3">
            <label className="checkbox-row">
              <input type="checkbox" checked={header} onChange={(e) => setHeader(e.target.checked)} />
              <span>{t("db.import.header")}</span>
            </label>
            <label className="checkbox-row" title={t("db.mongo.import.inferTip")}>
              <input type="checkbox" checked={infer} onChange={(e) => setInfer(e.target.checked)} />
              <span>{t("db.mongo.import.infer")}</span>
            </label>
          </div>
        )}
        <p className="adv-hint">{csv ? t("db.mongo.import.csvHint") : t("db.mongo.import.jsonHint")}</p>
        {csv && (
          <div className="db-import-preview">
            <table className="manager-table">
              <thead>
                <tr>
                  {csv.headers.map((h, i) => (
                    <th key={i}>
                      <div className="db-import-head">{h}</div>
                      <input
                        className="text-input db-mono"
                        value={fields[i] ?? ""}
                        placeholder={t("db.import.skip")}
                        title={t("db.mongo.import.fieldTip")}
                        onChange={(e) => setFields((f) => f.map((x, j) => (j === i ? e.target.value || null : x)))}
                      />
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {csv.rows.map((r, i) => (
                  <tr key={i}>
                    {csv.headers.map((_, j) => (
                      <td key={j}>{r[j] ?? ""}</td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        {preview?.format === "json" && (
          <div className="db-import-preview db-row-json">
            {preview.docs.map((d, i) => (
              <div key={i} className="db-mongo-doc">
                <JsonTree value={d} openDepth={0} className="db-mongo-json" />
              </div>
            ))}
            {preview.total > preview.docs.length && <div className="db-tree-muted">{t("db.mongo.import.moreDocs", { count: preview.total - preview.docs.length })}</div>}
          </div>
        )}
      </div>
    </DbModal>
  );
};
