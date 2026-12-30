import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowDown, ArrowUp, KeyRound, Plus, RefreshCw, Save, Trash2, Undo2, X } from "lucide-react";
import { db } from "../services/db";
import type { DbInfo, DesignWanted, TableDesign, TableInfo, TableRef } from "../types/db";
import type { DbEngine } from "../types/domain";
import {
  addColumn,
  addIndex,
  changeCount,
  changedFields,
  defaultSuggestions,
  designCaps,
  draftOf,
  draftProblem,
  indexGone,
  liveColumns,
  liveParts,
  moveColumn,
  patchColumn,
  patchIndex,
  riskyColumns,
  tidyDefault,
  toggleColumn,
  toggleIndex,
  togglePrimary,
  typeSuggestions,
  wantedOf,
  type ColumnField,
  type Draft,
  type DraftColumn,
  type DraftIndex,
  type DraftPart,
} from "../utils/dbDesign";
import { DbSqlPreviewDialog } from "./DbDialogs";
import { DbLoading } from "./DbPager";

interface Props {
  paneId: string;
  info: DbInfo;
  table: TableRef;
  meta: TableInfo;
  visible: boolean;
  /** Unsaved cells in the data view: saving the structure would reload them away. */
  gridDirty: boolean;
  onToast: (msg: string) => void;
  onDirty: (dirty: boolean) => void;
  /** The structure changed; `name` is the table's name now. */
  onSaved: (name: string) => void;
  onRefresh: () => void;
}

const newExecId = () => `design-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;

/** The overlay with its stop button; most waits are too short to be worth showing. */
const Waiting: React.FC<{ on: boolean; onStop: () => void }> = ({ on, onStop }) => {
  const [late, setLate] = useState(false);
  useEffect(() => {
    if (!on) return;
    const timer = window.setTimeout(() => setLate(true), 400);
    return () => {
      window.clearTimeout(timer);
      setLate(false);
    };
  }, [on]);
  return <DbLoading loading={on && late} onCancel={onStop} />;
};

/** A table's columns, indexes and DDL. Tables of a writable session are edited in place. */
export const DbStructure: React.FC<Props> = (props) => {
  const { t } = useTranslation();
  const { paneId, info, table, meta, visible } = props;
  const canEdit = info.editable && meta.kind !== "view";
  /** `load` numbers the loads: each starts a new draft. */
  const [design, setDesign] = useState<{ load: number; table: TableDesign } | null>(null);
  const [reason, setReason] = useState("");
  const [loading, setLoading] = useState(canEdit);
  const [reload, setReload] = useState(0);
  const loadId = useRef("");

  useEffect(() => {
    if (!canEdit) return;
    let alive = true;
    const execId = newExecId();
    loadId.current = execId;
    setLoading(true);
    db.designLoad(paneId, table, execId).then(
      (d) => alive && (setDesign((old) => ({ load: (old?.load ?? 0) + 1, table: d })), setReason(""), setLoading(false)),
      (e) => alive && (setDesign(null), setReason(designError(t, e)), setLoading(false))
    );
    return () => {
      alive = false;
      db.cancel(paneId, execId);
    };
    // Only the language changes `t`; that is no reason to load again.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [paneId, table, canEdit, reload]);

  // `loading` is set here and not only in the effect: the form is locked from this moment until the
  // new structure replaces it, so nothing can be typed into a draft about to go.
  const loadAgain = () => {
    if (canEdit) setLoading(true);
    setReload((n) => n + 1);
  };
  const refresh = () => {
    loadAgain();
    props.onRefresh();
  };
  const saved = (name: string) => {
    loadAgain();
    props.onSaved(name);
  };

  return (
    <div className="db-structure-wrap" style={{ display: visible ? "flex" : "none" }}>
      {design ? (
        <Designer key={design.load} {...props} design={design.table} loading={loading} onRefresh={refresh} onSaved={saved} />
      ) : (
        <div className="db-structure">
          {reason && (
            <p className="db-ds-note">
              {t("db.design.readOnly", { reason })}
              <button type="button" className="btn-ghost btn-xs" title={t("db.refresh")} disabled={loading} onClick={refresh}>
                <RefreshCw size={12} className={loading ? "spin" : ""} />
              </button>
            </p>
          )}
          <ReadOnlyStructure meta={meta} />
        </div>
      )}
      <Waiting on={loading} onStop={() => db.cancel(paneId, loadId.current)} />
    </div>
  );
};

function designError(t: (key: string) => string, e: unknown): string {
  return String(e).replace(/(tools|design):([a-zA-Z]+)/g, (_, kind, key) => t(kind === "tools" ? `dbTools.error.${key}` : `db.design.error.${key}`));
}

const Designer: React.FC<Props & { design: TableDesign; loading: boolean }> = ({ paneId, info, table, meta, visible, gridDirty, design, loading, onToast, onDirty, onSaved, onRefresh }) => {
  const { t } = useTranslation();
  const engine = info.engine as DbEngine;
  const caps = useMemo(() => designCaps(engine), [engine]);
  const base = useMemo(() => draftOf(design), [design]);
  const [draft, setDraft] = useState<Draft>(base);
  /** The statements shown and exactly what they were made from: that is what gets saved. */
  const [preview, setPreview] = useState<{ wanted: DesignWanted; statements: string[]; busy: boolean; error?: string } | null>(null);
  const [working, setWorking] = useState(false);
  const execId = useRef("");
  const focusId = useRef("");
  const lists = `db-ds-${paneId}`;
  /** While statements are worked out, shown or run, and while a new structure is on its way. */
  const locked = working || loading || preview !== null;

  const count = changeCount(base, draft);
  const problem = count ? draftProblem(draft, engine) : null;
  useEffect(() => {
    onDirty(count > 0);
  }, [count, onDirty]);
  useEffect(() => () => onDirty(false), [onDirty]);

  const save = async () => {
    if (!count || problem || locked) return;
    if (gridDirty) {
      onToast(t("db.design.gridDirty"));
      return;
    }
    setWorking(true);
    execId.current = newExecId();
    const wanted = wantedOf(draft);
    try {
      const statements = await db.designPreview(paneId, table, wanted, design.stamp, execId.current);
      // Edited back and forth to the same thing.
      if (!statements.length) setDraft(base);
      else setPreview({ wanted, statements, busy: false });
    } catch (e) {
      onToast(designError(t, e));
    } finally {
      setWorking(false);
    }
  };

  const commit = async () => {
    if (!preview || preview.busy) return;
    // Cells can have been edited while the preview was on its way.
    if (gridDirty) {
      setPreview({ ...preview, error: t("db.design.gridDirty") });
      return;
    }
    const { wanted } = preview;
    setPreview({ ...preview, busy: true, error: undefined });
    execId.current = newExecId();
    try {
      await db.designApply(paneId, table, wanted, design.stamp, execId.current);
      setPreview(null);
      onToast(t("db.design.saved"));
      onSaved(wanted.name);
    } catch (e) {
      setPreview({ ...preview, busy: false, error: designError(t, e) });
    }
  };

  const warnings = useMemo(() => {
    const risk = riskyColumns(base, draft);
    return [
      risk.dropped.length ? t("db.design.dropWarning", { names: risk.dropped.join(", ") }) : "",
      risk.retyped.length ? t("db.design.typeWarning", { names: risk.retyped.join(", ") }) : "",
    ].filter(Boolean);
  }, [base, draft, t]);

  const column = (id: string, patch: Partial<DraftColumn>) => setDraft((d) => patchColumn(d, id, patch));
  const newColumn = () => {
    const next = addColumn(draft, engine);
    focusId.current = next.columns[next.columns.length - 1].id;
    setDraft(next);
  };
  const newIndex = () => {
    const next = addIndex(draft, draft.name);
    focusId.current = next.indexes[next.indexes.length - 1].id;
    setDraft(next);
  };
  /** The name field of a row just added is ready to be typed over. */
  const focusNew = useCallback((el: HTMLInputElement | null) => {
    if (!el || el.dataset.row !== focusId.current) return;
    focusId.current = "";
    el.focus();
    el.select();
    el.scrollIntoView({ block: "nearest" });
  }, []);

  const mark = (changed: boolean) => `db-ds-input${changed ? " changed" : ""}`;
  const live = liveColumns(draft);

  return (
    <>
      <fieldset className="db-ds-form" disabled={locked}>
        <div className="db-toolbar">
          <button type="button" className="btn-ghost btn-xs" title={count ? t("db.design.refreshDirty") : t("db.refresh")} disabled={count > 0 || loading} onClick={onRefresh}>
            <RefreshCw size={13} className={loading ? "spin" : ""} />
          </button>
          <span className="db-sep" />
          <button type="button" className="btn-ghost btn-xs" onClick={newColumn}>
            <Plus size={13} /> {t("db.design.addColumn")}
          </button>
          <button type="button" className="btn-ghost btn-xs" onClick={newIndex}>
            <Plus size={13} /> {t("db.design.addIndex")}
          </button>
          <span className="db-sep" />
          <button type="button" className="btn-ghost btn-xs" title={t("db.edit.discard")} disabled={!count} onClick={() => setDraft(base)}>
            <Undo2 size={13} />
          </button>
          <button type="button" className={`btn-xs ${count ? "btn-primary" : "btn-ghost"}`} disabled={!count || Boolean(problem) || working} onClick={() => void save()}>
            <Save size={13} /> {count ? t("db.edit.save", { count }) : t("db.edit.saveNone")}
          </button>
          <span className={`db-ds-status${problem ? " bad" : ""}`}>
            {problem ? `${t(`db.design.error.${problem.key}`)}${problem.name ? ` · ${problem.name}` : ""}` : count ? "" : t("db.design.hint")}
          </span>
        </div>
        <div
          className="db-structure"
          onKeyDown={(e) => {
            if (!(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey || e.key.toLowerCase() !== "s") return;
            e.preventDefault();
            void save();
          }}
        >
          <datalist id={`${lists}-types`}>
            {typeSuggestions(engine).map((v) => (
              <option key={v} value={v} />
            ))}
          </datalist>
          <datalist id={`${lists}-defaults`}>
            {defaultSuggestions(engine).map((v) => (
              <option key={v} value={v} />
            ))}
          </datalist>
          <div className="db-ds-table">
            <label>
              <span>{t("db.design.tableName")}</span>
              <input className={`${mark(draft.name !== base.name)} db-mono`} value={draft.name} spellCheck={false} onChange={(e) => setDraft((d) => ({ ...d, name: e.target.value }))} />
            </label>
            {caps.comments && (
              <label className="wide">
                <span>{t("db.design.comment")}</span>
                <input className={mark(draft.comment !== base.comment)} value={draft.comment} onChange={(e) => setDraft((d) => ({ ...d, comment: e.target.value }))} />
              </label>
            )}
          </div>

          <h4>{t("db.table.columns")}</h4>
          <table className="manager-table db-structure-table db-ds-grid">
            <thead>
              <tr>
                <th>{t("db.table.colName")}</th>
                <th>{t("db.table.colType")}</th>
                <th className="narrow">{t("db.table.colNull")}</th>
                <th title={t("db.design.defaultTip")}>{t("db.table.colDefault")}</th>
                <th className="narrow">{t("db.table.colKey")}</th>
                {caps.comments && <th>{t("db.table.colComment")}</th>}
                <th className="narrow" />
              </tr>
            </thead>
            <tbody>
              {draft.columns.map((c, i) => {
                const changed = changedFields(base, c);
                const cls = (f: ColumnField) => mark(changed.has(f));
                const key = draft.primary.filter((id) => live.some((x) => x.id === id)).indexOf(c.id);
                const off = Boolean(c.removed);
                const autoShown = caps.auto && !c.generated && (caps.autoExisting || c.orig === undefined || c.auto);
                return (
                  <tr key={c.id} className={off ? "removed" : c.orig === undefined ? "added" : ""}>
                    <td>
                      <input ref={focusNew} data-row={c.id} className={`${cls("name")} db-mono`} value={c.name} disabled={off} spellCheck={false} aria-label={t("db.table.colName")} onChange={(e) => column(c.id, { name: e.target.value })} />
                    </td>
                    <td>
                      <input
                        className={`${cls("type")} db-mono`}
                        value={c.type}
                        disabled={off || c.generated}
                        spellCheck={false}
                        list={`${lists}-types`}
                        aria-label={t("db.table.colType")}
                        onChange={(e) => column(c.id, { type: e.target.value })}
                      />
                    </td>
                    <td className="narrow">
                      <input
                        type="checkbox"
                        className={changed.has("nullable") ? "changed" : ""}
                        checked={c.nullable && (key < 0 || engine === "sqlite")}
                        disabled={off || c.generated || key >= 0}
                        aria-label={t("db.table.colNull")}
                        onChange={(e) => column(c.id, { nullable: e.target.checked })}
                      />
                    </td>
                    <td>
                      <input
                        className={`${cls("default")} db-mono`}
                        value={c.auto ? "" : c.default}
                        disabled={off || c.generated || c.auto}
                        spellCheck={false}
                        list={`${lists}-defaults`}
                        placeholder={c.auto || c.generated ? "" : t("db.design.noDefault")}
                        title={c.generated ? c.default : t("db.design.defaultTip")}
                        aria-label={t("db.table.colDefault")}
                        onChange={(e) => column(c.id, { default: e.target.value })}
                        onBlur={() => changed.has("default") && column(c.id, { default: tidyDefault(engine, c.type, c.default) })}
                      />
                    </td>
                    <td className="narrow">
                      <span className="db-ds-key">
                        <button
                          type="button"
                          className={`btn-ghost btn-xs${key >= 0 ? " active" : ""}`}
                          title={design.primaryLocked ? t("db.design.pkLocked") : t("db.design.pkTip")}
                          aria-pressed={key >= 0}
                          aria-label={t("db.design.pk")}
                          disabled={off || design.primaryLocked}
                          onClick={() => setDraft((d) => togglePrimary(d, c.id))}
                        >
                          <KeyRound size={12} />
                          {key >= 0 && draft.primary.length > 1 ? key + 1 : ""}
                        </button>
                        {autoShown && (
                          <label className="db-ds-auto" title={!caps.autoExisting && c.orig !== undefined ? t("db.design.autoFixed") : undefined}>
                            <input type="checkbox" checked={c.auto} disabled={off || (!caps.autoExisting && c.orig !== undefined)} onChange={(e) => column(c.id, { auto: e.target.checked })} />
                            {t("db.design.auto")}
                          </label>
                        )}
                        {c.generated && (
                          <span className="db-chip" title={t("db.design.generatedTip")}>
                            {t("db.design.generated")}
                          </span>
                        )}
                      </span>
                    </td>
                    {caps.comments && (
                      <td>
                        <input className={cls("comment")} value={c.comment} disabled={off} aria-label={t("db.table.colComment")} onChange={(e) => column(c.id, { comment: e.target.value })} />
                      </td>
                    )}
                    <td className="narrow">
                      <span className="db-ds-actions">
                        {caps.order && (
                          <>
                            <button type="button" className="btn-ghost btn-xs" title={t("db.design.up")} disabled={off || i === 0} onClick={() => setDraft((d) => moveColumn(d, c.id, -1))}>
                              <ArrowUp size={12} />
                            </button>
                            <button type="button" className="btn-ghost btn-xs" title={t("db.design.down")} disabled={off || i === draft.columns.length - 1} onClick={() => setDraft((d) => moveColumn(d, c.id, 1))}>
                              <ArrowDown size={12} />
                            </button>
                          </>
                        )}
                        <button type="button" className="btn-ghost btn-xs" title={off ? t("db.design.restore") : t("db.design.dropColumn")} onClick={() => setDraft((d) => toggleColumn(d, c.id))}>
                          {off ? <Undo2 size={12} /> : <Trash2 size={12} />}
                        </button>
                      </span>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>

          {draft.indexes.length > 0 && (
            <>
              <h4>{t("db.table.indexes")}</h4>
              <table className="manager-table db-structure-table db-ds-grid">
                <thead>
                  <tr>
                    <th>{t("db.table.colName")}</th>
                    <th>{t("db.table.indexColumns")}</th>
                    <th className="narrow">{t("db.table.unique")}</th>
                    <th className="narrow" />
                  </tr>
                </thead>
                <tbody>
                  {draft.indexes.map((ix) => {
                    const old = base.indexes.find((x) => x.id === ix.id);
                    const off = indexGone(draft, ix);
                    return (
                      <tr key={ix.id} className={off ? "removed" : old ? "" : "added"}>
                        <td>
                          <input
                            ref={focusNew}
                            data-row={ix.id}
                            className={`${mark(Boolean(old && old.name !== ix.name))} db-mono`}
                            value={ix.name}
                            disabled={off || ix.locked}
                            spellCheck={false}
                            aria-label={t("db.table.colName")}
                            onChange={(e) => setDraft((d) => patchIndex(d, ix.id, { name: e.target.value }))}
                          />
                        </td>
                        <td>
                          {ix.fixed ? (
                            <span className="db-mono db-ds-fixed" title={ix.locked ? t("db.design.indexLocked") : t("db.design.indexFixed")}>
                              {ix.definition}
                            </span>
                          ) : (
                            <IndexParts draft={draft} index={ix} disabled={off} prefix={caps.prefix} onChange={(parts) => setDraft((d) => patchIndex(d, ix.id, { parts }))} />
                          )}
                        </td>
                        <td className="narrow">
                          <select
                            className={mark(Boolean(old && old.unique !== ix.unique))}
                            value={ix.unique ? "unique" : "index"}
                            disabled={off || ix.fixed}
                            aria-label={t("db.table.unique")}
                            onChange={(e) => setDraft((d) => patchIndex(d, ix.id, { unique: e.target.value === "unique" }))}
                          >
                            <option value="index">{t("db.design.indexKind.index")}</option>
                            <option value="unique">{t("db.design.indexKind.unique")}</option>
                          </select>
                        </td>
                        <td className="narrow">
                          {!ix.locked && (
                            <span className="db-ds-actions">
                              <button
                                type="button"
                                className="btn-ghost btn-xs"
                                title={ix.removed ? t("db.design.restore") : t("db.design.dropIndex")}
                                disabled={off && !ix.removed}
                                onClick={() => setDraft((d) => toggleIndex(d, ix.id))}
                              >
                                {ix.removed ? <Undo2 size={12} /> : <Trash2 size={12} />}
                              </button>
                            </span>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </>
          )}
          <Ddl ddl={meta.ddl} />
        </div>
      </fieldset>
      <Waiting on={working} onStop={() => db.cancel(paneId, execId.current)} />
      {preview && visible && (
        <DbSqlPreviewDialog
          statements={preview.statements}
          busy={preview.busy}
          error={preview.error}
          hint={t(engine === "mysql" ? "db.design.previewHintMysql" : "db.design.previewHint")}
          warnings={warnings}
          onStop={() => db.cancel(paneId, execId.current)}
          onConfirm={() => void commit()}
          onClose={() => !preview.busy && setPreview(null)}
        />
      )}
    </>
  );
};

/** The columns of an index as chips, in order. */
const IndexParts: React.FC<{ draft: Draft; index: DraftIndex; disabled: boolean; prefix: boolean; onChange: (parts: DraftPart[]) => void }> = ({ draft, index, disabled, prefix, onChange }) => {
  const { t } = useTranslation();
  const parts = liveParts(draft, index);
  const names = new Map(draft.columns.map((c) => [c.id, c]));
  const rest = liveColumns(draft).filter((c) => !parts.some((p) => p.column === c.id));
  const patch = (id: string, p: Partial<DraftPart>) => onChange(parts.map((x) => (x.column === id ? { ...x, ...p } : x)));
  return (
    <span className="db-ds-parts">
      {parts.map((p) => {
        const col = names.get(p.column)!;
        return (
          <span key={p.column} className="db-ds-part">
            <button type="button" className="db-mono" title={t(index.constraint && index.unique ? "db.design.constraintSort" : "db.design.sortTip")} disabled={disabled || (index.constraint && index.unique && !p.desc)} onClick={() => patch(p.column, { desc: !p.desc })}>
              {col.name} {p.desc ? "↓" : "↑"}
            </button>
            {prefix && (p.length !== undefined || /char|text|blob|binary/i.test(col.type)) && (
              <input
                className="db-mono"
                inputMode="numeric"
                value={p.length ?? ""}
                placeholder={t("db.design.prefix")}
                title={t("db.design.prefixTip")}
                disabled={disabled}
                onChange={(e) => {
                  const n = parseInt(e.target.value.replace(/\D/g, "").slice(0, 5), 10);
                  patch(p.column, { length: n > 0 ? n : undefined });
                }}
              />
            )}
            <button type="button" title={t("db.design.removePart")} aria-label={t("db.design.removePart")} disabled={disabled} onClick={() => onChange(parts.filter((x) => x.column !== p.column))}>
              <X size={11} />
            </button>
          </span>
        );
      })}
      {!disabled && rest.length > 0 && (
        <select className="db-ds-input db-ds-add" value="" aria-label={t("db.design.addPart")} onChange={(e) => e.target.value && onChange([...parts, { column: e.target.value, desc: false }])}>
          <option value="">{t("db.design.addPart")}</option>
          {rest.map((c) => (
            <option key={c.id} value={c.id}>
              {c.name}
            </option>
          ))}
        </select>
      )}
    </span>
  );
};

const Ddl: React.FC<{ ddl?: string }> = ({ ddl }) =>
  ddl ? (
    <>
      <h4>DDL</h4>
      <pre className="db-sql-preview">{ddl}</pre>
    </>
  ) : null;

const ReadOnlyStructure: React.FC<{ meta: TableInfo }> = ({ meta }) => {
  const { t } = useTranslation();
  return (
    <>
      <h4>{t("db.table.columns")}</h4>
      <table className="manager-table db-structure-table">
        <thead>
          <tr>
            <th>{t("db.table.colName")}</th>
            <th>{t("db.table.colType")}</th>
            <th>{t("db.table.colNull")}</th>
            <th>{t("db.table.colDefault")}</th>
            <th>{t("db.table.colKey")}</th>
            <th>{t("db.table.colComment")}</th>
          </tr>
        </thead>
        <tbody>
          {meta.columns.map((c) => (
            <tr key={c.name}>
              <td className="db-mono">{c.name}</td>
              <td className="db-mono">{c.dbType}</td>
              <td>{c.nullable ? "✓" : ""}</td>
              <td className="db-mono">{c.default ?? ""}</td>
              <td>{[c.key ? "PK" : "", c.auto ? "AUTO" : ""].filter(Boolean).join(" ")}</td>
              <td>{c.comment ?? ""}</td>
            </tr>
          ))}
        </tbody>
      </table>
      {meta.indexes.length > 0 && (
        <>
          <h4>{t("db.table.indexes")}</h4>
          <table className="manager-table db-structure-table">
            <thead>
              <tr>
                <th>{t("db.table.colName")}</th>
                <th>{t("db.table.indexColumns")}</th>
                <th>{t("db.table.unique")}</th>
              </tr>
            </thead>
            <tbody>
              {meta.indexes.map((i) => (
                <tr key={i.name}>
                  <td className="db-mono">{i.name}</td>
                  <td className="db-mono">{i.columns.join(", ")}</td>
                  <td>{i.primary ? "PRIMARY" : i.unique ? "UNIQUE" : ""}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}
      <Ddl ddl={meta.ddl} />
    </>
  );
};
