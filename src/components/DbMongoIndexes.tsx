import React, { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Plus, RefreshCw, Trash2 } from "lucide-react";
import { db } from "../services/db";
import { confirmAsk } from "../utils/confirm";
import { formatBytes } from "../utils/dbCell";
import { describeIndexKeys, indexCommand, indexFlags, numberOf, type MongoIndex } from "../utils/dbMongo";
import { DbModal } from "./DbDialogs";

interface Props {
  paneId: string;
  database: string;
  collection: string;
  readOnly: boolean;
  visible: boolean;
  onToast: (msg: string) => void;
}

type Stats = Record<string, unknown>;

/** A collection's statistics and indexes; indexes can be created and dropped. */
export const DbMongoIndexes: React.FC<Props> = ({ paneId, database, collection, readOnly, visible, onToast }) => {
  const { t } = useTranslation();
  const [stats, setStats] = useState<Stats | null>(null);
  const [statsError, setStatsError] = useState("");
  const [indexes, setIndexes] = useState<MongoIndex[]>([]);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  const [creating, setCreating] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    setStatsError("");
    const [s, ix] = await Promise.allSettled([
      db.mongoCommand(paneId, database, JSON.stringify({ collStats: collection })),
      db.mongoCommand(paneId, database, JSON.stringify({ listIndexes: collection })),
    ]);
    if (s.status === "fulfilled") setStats(s.value as Stats);
    else setStatsError(String(s.reason));
    if (ix.status === "fulfilled") setIndexes(((ix.value as { cursor?: { firstBatch?: MongoIndex[] } }).cursor?.firstBatch ?? []) as MongoIndex[]);
    else setError(String(ix.reason));
    setLoading(false);
  }, [paneId, database, collection]);

  useEffect(() => {
    if (visible) void load();
  }, [visible, load]);

  const drop = async (name: string) => {
    if (!(await confirmAsk(t("db.mongo.ix.confirmDrop", { name })))) return;
    try {
      await db.mongoCommand(paneId, database, JSON.stringify({ dropIndexes: collection, index: name }));
      onToast(t("db.mongo.ix.dropped", { name }));
      void load();
    } catch (e) {
      onToast(String(e));
    }
  };

  const sizes = (stats?.indexSizes ?? {}) as Record<string, unknown>;
  const ts = stats?.timeseries as Record<string, unknown> | undefined;
  const cards: [string, string][] = stats
    ? [
        [t("db.mongo.ix.count"), numberOf(stats.count).toLocaleString()],
        [t("db.mongo.ix.size"), formatBytes(numberOf(stats.size))],
        [t("db.mongo.ix.storage"), formatBytes(numberOf(stats.storageSize))],
        [t("db.mongo.ix.avg"), formatBytes(numberOf(stats.avgObjSize))],
        [t("db.mongo.ix.nindexes"), String(numberOf(stats.nindexes))],
        [t("db.mongo.ix.indexSize"), formatBytes(numberOf(stats.totalIndexSize))],
      ]
    : [];

  return (
    <div className="db-mongo-indexes">
      <div className="db-ix-head">
        <strong>{t("db.mongo.ix.stats")}</strong>
        {stats?.capped === true && <span className="db-chip">{t("db.mongo.ix.capped")}</span>}
        {ts && <span className="db-chip">{t("db.mongo.ix.timeseries")}</span>}
        <span className="db-spacer" />
        <button type="button" className="btn-ghost btn-xs" onClick={() => void load()} disabled={loading} title={t("db.refresh")}>
          <RefreshCw size={13} className={loading ? "spin" : ""} />
        </button>
      </div>
      {statsError ? (
        <div className="db-fp-bad">{statsError}</div>
      ) : (
        <div className="db-ix-cards">
          {cards.map(([label, value]) => (
            <div key={label} className="db-ix-card">
              <span>{label}</span>
              <strong>{value}</strong>
            </div>
          ))}
        </div>
      )}

      <div className="db-ix-head">
        <strong>{t("db.mongo.ix.title")}</strong>
        <span className="db-spacer" />
        {!readOnly && (
          <button type="button" className="btn-ghost btn-xs" onClick={() => setCreating(true)}>
            <Plus size={13} /> {t("db.mongo.ix.create")}
          </button>
        )}
      </div>
      {error ? (
        <div className="db-tab-error">{error}</div>
      ) : (
        <table className="manager-table db-structure-table">
          <thead>
            <tr>
              <th>{t("db.mongo.ix.name")}</th>
              <th>{t("db.mongo.ix.keys")}</th>
              <th>{t("db.mongo.ix.props")}</th>
              <th>{t("db.mongo.ix.indexSizeOne")}</th>
              {!readOnly && <th />}
            </tr>
          </thead>
          <tbody>
            {indexes.map((ix) => (
              <tr key={ix.name}>
                <td className="db-mono">{ix.name}</td>
                <td className="db-mono">{describeIndexKeys(ix.key)}</td>
                <td>
                  {indexFlags(ix).map((f) => (
                    <span key={f.key} className="db-chip" title={f.detail}>
                      {t(`db.mongo.ix.flag.${f.key}`, { value: f.value })}
                    </span>
                  ))}
                </td>
                <td>{sizes[ix.name] !== undefined ? formatBytes(numberOf(sizes[ix.name])) : ""}</td>
                {!readOnly && (
                  <td>
                    {ix.name !== "_id_" && (
                      <button type="button" className="btn-ghost btn-xs" title={t("db.mongo.ix.drop")} onClick={() => void drop(ix.name)}>
                        <Trash2 size={12} />
                      </button>
                    )}
                  </td>
                )}
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {creating && (
        <CreateIndex
          onClose={() => setCreating(false)}
          onCreate={async (command) => {
            await db.mongoCommand(paneId, database, command(collection));
            onToast(t("db.mongo.ix.created"));
            setCreating(false);
            void load();
          }}
        />
      )}
    </div>
  );
};

const CreateIndex: React.FC<{ onClose: () => void; onCreate: (command: (collection: string) => string) => Promise<void> }> = ({ onClose, onCreate }) => {
  const { t } = useTranslation();
  const [keys, setKeys] = useState('{ "field": 1 }');
  const [name, setName] = useState("");
  const [unique, setUnique] = useState(false);
  const [sparse, setSparse] = useState(false);
  const [ttl, setTtl] = useState("");
  const [partial, setPartial] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const submit = async () => {
    const built = indexCommand({ keys, name, unique, sparse, ttl, partial });
    if ("error" in built) {
      setError(t(`db.mongo.ix.bad.${built.error}`));
      return;
    }
    setBusy(true);
    setError("");
    try {
      await onCreate(built.command);
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  };

  return (
    <DbModal
      title={t("db.mongo.ix.create")}
      onClose={() => !busy && onClose()}
      footer={
        <>
          {busy && <span className="db-modal-note">{t("db.mongo.ix.building")}</span>}
          {error && <span className="db-modal-error">{error}</span>}
          <button type="button" className="btn-ghost" onClick={onClose} disabled={busy}>
            {t("db.cancel")}
          </button>
          <button type="button" className="btn-primary" onClick={() => void submit()} disabled={busy}>
            {t("db.mongo.ix.create")}
          </button>
        </>
      }
    >
      <div className="db-form">
        <label className="field">
          <span>{t("db.mongo.ix.keysField")}</span>
          <input className="text-input db-mono" value={keys} onChange={(e) => setKeys(e.target.value)} autoFocus />
        </label>
        <p className="adv-hint">{t("db.mongo.ix.keysHint")}</p>
        <label className="field">
          <span>{t("db.mongo.ix.name")}</span>
          <input className="text-input db-mono" value={name} placeholder={t("db.mongo.ix.nameAuto")} onChange={(e) => setName(e.target.value)} />
        </label>
        <label className="checkbox-row">
          <input type="checkbox" checked={unique} onChange={(e) => setUnique(e.target.checked)} />
          <span>{t("db.mongo.ix.unique")}</span>
        </label>
        <label className="checkbox-row">
          <input type="checkbox" checked={sparse} onChange={(e) => setSparse(e.target.checked)} />
          <span>{t("db.mongo.ix.sparse")}</span>
        </label>
        <label className="field">
          <span>{t("db.mongo.ix.ttl")}</span>
          <input className="text-input" inputMode="numeric" value={ttl} placeholder={t("db.mongo.ix.ttlHint")} onChange={(e) => setTtl(e.target.value)} />
        </label>
        <label className="field">
          <span>{t("db.mongo.ix.partial")}</span>
          <input className="text-input db-mono" value={partial} placeholder='{ "status": "active" }' onChange={(e) => setPartial(e.target.value)} />
        </label>
      </div>
    </DbModal>
  );
};
