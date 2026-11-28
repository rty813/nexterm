import React, { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { History, X } from "lucide-react";
import { loadRecent, matchRecent, rememberRecent, saveRecent } from "../utils/dbRecent";

/**
 * A condition box that remembers what was run: clicking it lists earlier entries (typing
 * narrows them), picking one runs it. Enter runs what is typed and remembers it.
 */
export const DbHistoryInput: React.FC<{
  /** Which history (sqlWhere, mongoFilter, …). */
  historyKey: string;
  value: string;
  placeholder?: string;
  className?: string;
  onChange: (v: string) => void;
  onSubmit: (v: string) => void;
  onBlur?: () => void;
}> = ({ historyKey, value, placeholder, className, onChange, onSubmit, onBlur }) => {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [list, setList] = useState<string[]>(() => loadRecent(historyKey));
  const [typed, setTyped] = useState(false);
  const [hi, setHi] = useState(-1);
  const box = useRef<HTMLDivElement>(null);
  const shown = matchRecent(list, typed ? value : "");

  useEffect(() => {
    if (!open) return;
    const down = (e: MouseEvent) => {
      if (box.current && !box.current.contains(e.target as Node)) setOpen(false);
    };
    window.addEventListener("mousedown", down);
    return () => window.removeEventListener("mousedown", down);
  }, [open]);

  const submit = (v: string) => {
    setOpen(false);
    setTyped(false);
    if (v.trim()) setList(rememberRecent(historyKey, v));
    onSubmit(v);
  };

  return (
    <div className={`db-hist ${className ?? ""}`} ref={box}>
      <input
        className="text-input"
        value={value}
        placeholder={placeholder}
        spellCheck={false}
        onFocus={() => {
          setList(loadRecent(historyKey));
          setTyped(false);
          setHi(-1);
          setOpen(true);
        }}
        onClick={() => setOpen(true)}
        onChange={(e) => {
          onChange(e.target.value);
          setTyped(true);
          setHi(-1);
          setOpen(true);
        }}
        onBlur={onBlur}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            if (!shown.length) return;
            e.preventDefault();
            setOpen(true);
            setHi((h) => (e.key === "ArrowDown" ? Math.min(shown.length - 1, h + 1) : Math.max(-1, h - 1)));
          } else if (e.key === "Enter") {
            e.preventDefault();
            const v = open && hi >= 0 && shown[hi] ? shown[hi] : value;
            if (v !== value) onChange(v);
            submit(v);
          } else if (e.key === "Escape") setOpen(false);
        }}
      />
      {open && shown.length > 0 && (
        <div className="db-field-list db-hist-list">
          <div className="db-hist-head">
            <History size={11} /> {t("db.recent.title")}
          </div>
          {shown.map((x, i) => (
            <div
              key={x}
              className={`db-field-item ${i === hi ? "hi" : ""}`}
              title={x}
              onMouseEnter={() => setHi(i)}
              onMouseDown={(e) => {
                e.preventDefault();
                onChange(x);
                submit(x);
              }}
            >
              <span className="db-field-name db-hist-text">{x}</span>
              <button
                type="button"
                className="db-hist-del"
                title={t("db.recent.remove")}
                onMouseDown={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  const next = list.filter((y) => y !== x);
                  saveRecent(historyKey, next);
                  setList(next);
                }}
              >
                <X size={11} />
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
};
