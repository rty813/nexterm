import React, { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronDown } from "lucide-react";
import type { ColKind } from "../types/db";

export interface FieldOption {
  name: string;
  kind?: ColKind;
  /** The column's type as the database names it (shown next to the name). */
  type?: string;
}

/**
 * A field box: the arrow (or a click) lists every field, typing narrows the list, and a name
 * that is not in it can be used as typed (a nested MongoDB field, a column added since).
 */
export const DbFieldPicker: React.FC<{
  value: string;
  options: FieldOption[];
  onChange: (name: string) => void;
  className?: string;
}> = ({ value, options, onChange, className }) => {
  const { t } = useTranslation();
  const [draft, setDraft] = useState(value);
  const [open, setOpen] = useState(false);
  /** What was typed since the list opened (null: show every field). */
  const [query, setQuery] = useState<string | null>(null);
  const [hi, setHi] = useState(0);
  const box = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);

  useEffect(() => setDraft(value), [value]);

  const shown = useMemo(() => {
    const q = query?.trim().toLowerCase();
    return q ? options.filter((o) => o.name.toLowerCase().includes(q)) : options;
  }, [options, query]);
  const custom = draft.trim() && !options.some((o) => o.name === draft.trim()) ? draft.trim() : "";
  const items: { name: string; option?: FieldOption }[] = [...(custom ? [{ name: custom }] : []), ...shown.map((o) => ({ name: o.name, option: o }))];

  const commit = (name: string) => {
    const n = name.trim();
    setOpen(false);
    setQuery(null);
    if (!n) {
      setDraft(value);
      return;
    }
    setDraft(n);
    if (n !== value) onChange(n);
  };

  useEffect(() => {
    if (!open) return;
    const down = (e: MouseEvent) => {
      if (box.current && !box.current.contains(e.target as Node)) commit(draft);
    };
    window.addEventListener("mousedown", down);
    return () => window.removeEventListener("mousedown", down);
  });

  useEffect(() => {
    if (!open) return;
    // Start on the current field so the list opens where it is.
    const i = items.findIndex((x) => x.name === value);
    setHi(query === null && i >= 0 ? i : 0);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, query]);

  useEffect(() => {
    list.current?.querySelector<HTMLElement>(`[data-i="${hi}"]`)?.scrollIntoView({ block: "nearest" });
  }, [hi, open]);

  return (
    <div className={`db-field ${className ?? ""}`} ref={box}>
      <input
        className="text-input"
        value={draft}
        placeholder={t("db.filter.field")}
        spellCheck={false}
        onFocus={(e) => e.target.select()}
        onClick={() => setOpen(true)}
        onChange={(e) => {
          setDraft(e.target.value);
          setQuery(e.target.value);
          setOpen(true);
        }}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            if (!open) setOpen(true);
            else setHi((h) => Math.max(0, Math.min(items.length - 1, h + (e.key === "ArrowDown" ? 1 : -1))));
          } else if (e.key === "Enter") {
            e.preventDefault();
            e.stopPropagation();
            commit(open && items[hi] ? items[hi].name : draft);
          } else if (e.key === "Escape" && open) {
            e.stopPropagation();
            setOpen(false);
            setQuery(null);
            setDraft(value);
          } else if (e.key === "Tab" && open) commit(draft);
        }}
      />
      <button type="button" className="db-field-arrow" tabIndex={-1} onMouseDown={(e) => e.preventDefault()} onClick={() => (open ? commit(draft) : (setQuery(null), setOpen(true)))}>
        <ChevronDown size={12} />
      </button>
      {open && (
        <div className="db-field-list" ref={list}>
          {items.length === 0 && <div className="db-fp-empty">{t("db.filter.noFields")}</div>}
          {items.map((x, i) => (
            <div
              key={`${x.option ? "f" : "c"}:${x.name}`}
              data-i={i}
              className={`db-field-item ${i === hi ? "hi" : ""} ${x.name === value ? "current" : ""}`}
              onMouseEnter={() => setHi(i)}
              onMouseDown={(e) => {
                e.preventDefault();
                commit(x.name);
              }}
            >
              {x.option ? (
                <>
                  <span className="db-field-name">{x.name}</span>
                  {(x.option.type || x.option.kind) && <span className={`db-field-type k-${x.option.kind ?? "other"}`}>{x.option.type || x.option.kind}</span>}
                </>
              ) : (
                <span className="db-field-custom">{t("db.filter.useField", { name: x.name })}</span>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  );
};
