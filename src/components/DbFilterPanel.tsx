import React, { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowDownUp, Check, Filter, Loader2, Plus, Search, Trash2, X } from "lucide-react";
import type { ColKind } from "../types/db";
import {
  FILTER_OPS,
  defaultValueType,
  newFilterRule,
  newSortRule,
  opArity,
  pickedValues,
  valuesLabel,
  type FilterOp,
  type FilterRule,
  type SortRule,
  type Suggestion,
  type ValueType,
} from "../utils/dbFilter";

export interface FilterColumn {
  name: string;
  kind?: ColKind;
}

interface Props {
  columns: FilterColumn[];
  mongo: boolean;
  rules: FilterRule[];
  sorts: SortRule[];
  onRules: (rules: FilterRule[]) => void;
  onSorts: (sorts: SortRule[]) => void;
  onApply: () => void;
  onClear: () => void;
  /** Values of a column for the value editor. */
  suggest: (column: string, search: string, type: ValueType) => Promise<Suggestion[]>;
  /** Ids of rules that are enabled but cannot be used (a value does not fit its type). */
  invalid: string[];
  /** What the applied rules become (WHERE / filter document), shown under the editor. */
  preview: string;
  /** The draft differs from what is applied. */
  dirty: boolean;
}

const VALUE_TYPES: ValueType[] = ["text", "number", "bool", "raw"];
const MONGO_VALUE_TYPES: ValueType[] = ["text", "number", "bool", "objectId", "raw"];

/** The visual filter & sort editor of a table or collection (above its grid). */
export const DbFilterPanel: React.FC<Props> = ({ columns, mongo, rules, sorts, onRules, onSorts, onApply, onClear, suggest, invalid, preview, dirty }) => {
  const { t } = useTranslation();
  const [editing, setEditing] = useState<string | null>(null);
  const kindOf = (c: string) => columns.find((x) => x.name === c)?.kind;
  const first = columns[0]?.name ?? "";

  const setRule = (id: string, patch: Partial<FilterRule>) => onRules(rules.map((r) => (r.id === id ? { ...r, ...patch } : r)));
  const addRule = (after?: string) => {
    const r = newFilterRule(first, defaultValueType(kindOf(first), first, mongo));
    const i = after ? rules.findIndex((x) => x.id === after) + 1 : rules.length;
    onRules([...rules.slice(0, i), r, ...rules.slice(i)]);
  };
  const setSort = (id: string, patch: Partial<SortRule>) => onSorts(sorts.map((s) => (s.id === id ? { ...s, ...patch } : s)));
  const addSort = () => {
    const used = new Set(sorts.map((s) => s.column));
    onSorts([...sorts, newSortRule(columns.find((c) => !used.has(c.name))?.name ?? first)]);
  };

  const columnField = (value: string, onChange: (v: string) => void) =>
    mongo ? (
      <input className="text-input db-fp-col" list="db-fp-fields" value={value} placeholder={t("db.filter.field")} onChange={(e) => onChange(e.target.value)} />
    ) : (
      <select className="text-input db-fp-col" value={value} onChange={(e) => onChange(e.target.value)}>
        {!columns.some((c) => c.name === value) && <option value={value}>{value}</option>}
        {columns.map((c) => (
          <option key={c.name} value={c.name}>
            {c.name}
          </option>
        ))}
      </select>
    );

  return (
    <div className="db-filter-panel" onKeyDown={(e) => e.key === "Enter" && (e.ctrlKey || e.metaKey) && onApply()}>
      {mongo && (
        <datalist id="db-fp-fields">
          {columns.map((c) => (
            <option key={c.name} value={c.name} />
          ))}
        </datalist>
      )}
      <div className="db-fp-head">
        <Filter size={12} />
        <strong>{t("db.filter.title")}</strong>
        <button type="button" className="btn-ghost btn-xs" title={t("db.filter.add")} onClick={() => addRule()} disabled={!columns.length && !mongo}>
          <Plus size={12} />
        </button>
      </div>
      {rules.length === 0 && <div className="db-fp-empty">{t("db.filter.none")}</div>}
      {rules.map((r, i) => {
        const arity = opArity(r.op);
        const label = valuesLabel(r);
        return (
          <div key={r.id} className={`db-fp-row ${r.enabled ? "" : "off"} ${invalid.includes(r.id) ? "invalid" : ""}`}>
            <input type="checkbox" checked={r.enabled} onChange={(e) => setRule(r.id, { enabled: e.target.checked })} title={t("db.filter.enable")} />
            {i === 0 ? (
              <span className="db-fp-join db-fp-where">{t("db.filter.where")}</span>
            ) : (
              <select className="text-input db-fp-join" value={r.join} onChange={(e) => setRule(r.id, { join: e.target.value as "and" | "or" })}>
                <option value="and">AND</option>
                <option value="or">OR</option>
              </select>
            )}
            {columnField(r.column, (column) => setRule(r.id, { column, type: defaultValueType(kindOf(column), column, mongo), values: [] }))}
            <select className="text-input db-fp-op" value={r.op} onChange={(e) => setRule(r.id, { op: e.target.value as FilterOp })}>
              {FILTER_OPS.map((op) => (
                <option key={op} value={op}>
                  {t(`db.filter.ops.${op}`)}
                </option>
              ))}
            </select>
            {arity !== 0 && (
              <span className="db-fp-value-wrap">
                <button type="button" className={`db-fp-value ${label ? "" : "empty"}`} onClick={() => setEditing(editing === r.id ? null : r.id)} title={label || undefined}>
                  {label || "<?>"}
                </button>
                {editing === r.id && (
                  <ValueEditor
                    rule={r}
                    mongo={mongo}
                    suggest={suggest}
                    onClose={() => setEditing(null)}
                    onDone={(patch) => {
                      setRule(r.id, patch);
                      setEditing(null);
                    }}
                  />
                )}
              </span>
            )}
            {arity !== 0 && (
              <select className="text-input db-fp-type" value={r.type} onChange={(e) => setRule(r.id, { type: e.target.value as ValueType })} title={t("db.filter.valueType")}>
                {(mongo ? MONGO_VALUE_TYPES : VALUE_TYPES).map((vt) => (
                  <option key={vt} value={vt}>
                    {t(`db.filter.types.${mongo && vt === "raw" ? "json" : vt}`)}
                  </option>
                ))}
              </select>
            )}
            <span className="db-spacer" />
            <button type="button" className="btn-ghost btn-xs" title={t("db.filter.addAfter")} onClick={() => addRule(r.id)}>
              <Plus size={12} />
            </button>
            <button type="button" className="btn-ghost btn-xs" title={t("db.filter.remove")} onClick={() => onRules(rules.filter((x) => x.id !== r.id))}>
              <X size={12} />
            </button>
          </div>
        );
      })}

      <div className="db-fp-head">
        <ArrowDownUp size={12} />
        <strong>{t("db.filter.sortTitle")}</strong>
        <button type="button" className="btn-ghost btn-xs" title={t("db.filter.addSort")} onClick={addSort} disabled={!columns.length && !mongo}>
          <Plus size={12} />
        </button>
      </div>
      {sorts.map((s) => (
        <div key={s.id} className={`db-fp-row ${s.enabled ? "" : "off"}`}>
          <input type="checkbox" checked={s.enabled} onChange={(e) => setSort(s.id, { enabled: e.target.checked })} />
          {columnField(s.column, (column) => setSort(s.id, { column }))}
          <select className="text-input db-fp-op" value={s.desc ? "desc" : "asc"} onChange={(e) => setSort(s.id, { desc: e.target.value === "desc" })}>
            <option value="asc">{t("db.filter.asc")}</option>
            <option value="desc">{t("db.filter.desc")}</option>
          </select>
          <span className="db-spacer" />
          <button type="button" className="btn-ghost btn-xs" title={t("db.filter.remove")} onClick={() => onSorts(sorts.filter((x) => x.id !== s.id))}>
            <X size={12} />
          </button>
        </div>
      ))}

      <div className="db-fp-foot">
        <button type="button" className="btn-primary btn-xs" onClick={onApply} title="Ctrl+Enter">
          <Check size={12} /> {t("db.filter.apply")}
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={onClear} disabled={!rules.length && !sorts.length}>
          <Trash2 size={12} /> {t("db.filter.clearAll")}
        </button>
        {dirty && <span className="db-fp-dirty">{t("db.filter.notApplied")}</span>}
        {invalid.length > 0 && <span className="db-fp-bad">{t("db.filter.invalid", { count: invalid.length })}</span>}
        <span className="db-fp-preview" title={preview}>
          {preview}
        </span>
      </div>
    </div>
  );
};

/** The popup of a rule's value: typed value(s), its type, and values found in the column. */
const ValueEditor: React.FC<{
  rule: FilterRule;
  mongo: boolean;
  suggest: Props["suggest"];
  onClose: () => void;
  onDone: (patch: Partial<FilterRule>) => void;
}> = ({ rule, mongo, suggest, onClose, onDone }) => {
  const { t } = useTranslation();
  const [op, setOp] = useState(rule.op);
  const [type, setType] = useState(rule.type);
  const [values, setValues] = useState<string[]>(rule.values);
  const [input, setInput] = useState(opArity(rule.op) === "many" ? "" : rule.values[0] ?? "");
  const [search, setSearch] = useState("");
  const [items, setItems] = useState<Suggestion[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const box = useRef<HTMLDivElement>(null);
  const arity = opArity(op);

  useEffect(() => {
    const down = (e: MouseEvent) => {
      if (box.current && !box.current.contains(e.target as Node)) onClose();
    };
    window.addEventListener("mousedown", down);
    return () => window.removeEventListener("mousedown", down);
  }, [onClose]);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    const timer = window.setTimeout(() => {
      suggest(rule.column, search, rule.type)
        .then((list) => alive && (setItems(list), setError("")))
        .catch((e) => alive && (setItems([]), setError(String(e))))
        .finally(() => alive && setLoading(false));
    }, search ? 250 : 0);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [rule.column, rule.type, search, suggest]);

  const picked = useMemo(() => new Set(arity === "many" ? values : arity === 1 ? [input] : values), [arity, values, input]);

  const toggle = (s: Suggestion) => {
    const on = picked.has(s.value);
    if (arity === 1 && !on && (op === "=" || op === "!=") && input && input !== s.value) {
      // A second value: "=" becomes "in", "!=" becomes "not in".
      const many = [input, s.value];
      setOp(op === "=" ? "in" : "notIn");
      applyPicked(many, s);
      return;
    }
    if (arity === "many") {
      const next = on ? values.filter((v) => v !== s.value) : [...values, s.value];
      applyPicked(next, s);
    } else if (arity === 1) {
      setInput(on ? "" : s.value);
      setValues(on ? [] : [s.value]);
      if (!on) setType(s.type);
    } else {
      const next = on ? values.filter((v) => v !== s.value) : [...values, s.value].slice(-2);
      applyPicked(next, s);
    }
  };

  /** Picked values and the type they share (from the suggestions that hold them). */
  const applyPicked = (next: string[], last: Suggestion) => {
    const known = next.map((v) => items.find((x) => x.value === v) ?? (v === last.value ? last : { label: v, value: v, type }));
    const r = pickedValues(known);
    setValues(r?.values ?? []);
    if (r) setType(r.type);
    setInput("");
  };

  /** Another operator keeps the values typed so far. */
  const changeOp = (next: FilterOp) => {
    const a = opArity(next);
    const current = arity === 1 ? (input ? [input] : []) : values;
    if (a === 1) {
      setInput(current[0] ?? "");
      setValues(current.slice(0, 1));
    } else if (a === "many" || a === 2) {
      setValues(a === 2 ? current.slice(0, 2) : current);
      setInput("");
    }
    setOp(next);
  };

  const done = () => {
    let v = values;
    if (arity === 1) v = [input];
    if (arity === "many" && input.trim()) v = [...values, ...input.split(/\s*,\s*/).filter(Boolean)];
    onDone({ op, type, values: v });
  };

  return (
    <div className="db-fp-pop" ref={box} onMouseDown={(e) => e.stopPropagation()}>
      <div className="db-fp-pop-row">
        {arity === 2 ? (
          <>
            <input className="text-input" autoFocus value={values[0] ?? ""} placeholder={t("db.filter.from")} onChange={(e) => setValues([e.target.value, values[1] ?? ""])} />
            <input className="text-input" value={values[1] ?? ""} placeholder={t("db.filter.to")} onChange={(e) => setValues([values[0] ?? "", e.target.value])} />
          </>
        ) : (
          <input
            className="text-input"
            autoFocus
            value={input}
            placeholder={arity === "many" ? t("db.filter.manyHint") : t("db.filter.valueHint")}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                if (arity === "many" && input.trim()) {
                  setValues([...values, ...input.split(/\s*,\s*/).filter(Boolean)]);
                  setInput("");
                } else done();
              } else if (e.key === "Escape") onClose();
            }}
          />
        )}
      </div>
      <div className="db-fp-pop-row">
        <select className="text-input" value={op} onChange={(e) => changeOp(e.target.value as FilterOp)}>
          {FILTER_OPS.filter((o) => opArity(o) !== 0).map((o) => (
            <option key={o} value={o}>
              {t(`db.filter.ops.${o}`)}
            </option>
          ))}
        </select>
        <select className="text-input" value={type} onChange={(e) => setType(e.target.value as ValueType)}>
          {(mongo ? MONGO_VALUE_TYPES : VALUE_TYPES).map((vt) => (
            <option key={vt} value={vt}>
              {t(`db.filter.types.${mongo && vt === "raw" ? "json" : vt}`)}
            </option>
          ))}
        </select>
      </div>
      {arity === "many" && values.length > 0 && (
        <div className="db-fp-chips">
          {values.map((v) => (
            <span key={v} className="db-chip">
              {v}
              <button type="button" onClick={() => setValues(values.filter((x) => x !== v))}>
                <X size={10} />
              </button>
            </span>
          ))}
        </div>
      )}
      <div className="db-fp-pop-label">
        {t("db.filter.suggestions")}
        {loading && <Loader2 size={11} className="spin" />}
      </div>
      <div className="db-fp-suggest">
        {error && <div className="db-fp-bad">{error}</div>}
        {!loading && !error && items.length === 0 && <div className="db-fp-empty">{t("db.filter.noSuggestions")}</div>}
        {items.map((s) => (
          <label key={`${s.type}:${s.value}`} className={`db-fp-sugg ${picked.has(s.value) ? "on" : ""}`} title={s.label}>
            <input type="checkbox" checked={picked.has(s.value)} onChange={() => toggle(s)} />
            <span>{s.label}</span>
          </label>
        ))}
      </div>
      <div className="db-fp-search">
        <Search size={12} />
        <input className="text-input" value={search} placeholder={t("db.filter.search")} onChange={(e) => setSearch(e.target.value)} />
      </div>
      <div className="db-fp-pop-foot">
        <button type="button" className="btn-primary btn-xs" onClick={done}>
          {t("db.filter.ok")}
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={onClose}>
          {t("db.cancel")}
        </button>
      </div>
    </div>
  );
};
