import { useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Search } from "lucide-react";
import { Pager } from "./Controls";
import { toggle } from "../../utils/dbTools";
import type { Tool } from "../../types/dbTools";

const PAGE = 100;

interface Props {
  tool: Tool;
  names: string[];
  source: string[];
  target: string[];
  showTarget: boolean;
  create: boolean;
  /** Existing targets are dropped and created again. */
  replace: boolean;
  picked: Set<string>;
  setPicked: (s: Set<string>) => void;
  map: Map<string, string>;
  setMap: (map: Map<string, string>) => void;
}

export function TableSelection({ tool, names, source, target, showTarget, create, replace, picked, setPicked, map, setMap }: Props) {
  const { t } = useTranslation();
  const [search, setSearch] = useState("");
  const [page, setPage] = useState(0);
  const filtered = useMemo(() => names.filter((n) => n.toLowerCase().includes(search.toLowerCase())), [names, search]);
  const [onlySelected, setOnlySelected] = useState(false);
  const visible = onlySelected ? filtered.filter((name) => picked.has(name)) : filtered;
  const pages = Math.ceil(visible.length / PAGE);
  const current = Math.max(0, Math.min(page, pages - 1));
  const shown = visible.slice(current * PAGE, (current + 1) * PAGE);
  const sourceSet = useMemo(() => new Set(source), [source]);
  const targetSet = useMemo(() => new Set(target), [target]);
  const mappedNames = useMemo(() => new Set([...map].filter(([n]) => picked.has(n)).map(([, m]) => m)), [map, picked]);
  const selectedCount = [...picked].filter((n) => sourceSet.has(n) || !mappedNames.has(n)).length;
  const edit = (name: string, value: string) => {
    const next = new Map(map);
    if (name === value) next.delete(name);
    else next.set(name, value);
    setMap(next);
  };
  // Reuse a datalist instead of rendering a separate catalog per row.
  const choices = useId();
  return (
    <section className="dbt-picker">
      <div className="dbt-controls">
        <strong>{t("dbTools.tables")}</strong>
        <div className="dbt-search">
          <Search size={13} />
          <input
            className="text-input"
            value={search}
            placeholder={t("dbTools.search")}
            onChange={(e) => {
              setSearch(e.target.value);
              setPage(0);
            }}
          />
        </div>
        <button
          className="btn-ghost btn-xs"
          disabled={!filtered.length}
          onClick={() => {
            setPicked(new Set(filtered));
            setOnlySelected(false);
          }}
        >
          {t(search ? "dbTools.pickFilter" : "dbTools.all")}
        </button>
        <button
          className="btn-ghost btn-xs"
          onClick={() => {
            setPicked(new Set());
            setOnlySelected(false);
          }}
        >
          {t("dbTools.none")}
        </button>
        <span className="dbt-spacer" />
        <label>
          <input
            type="checkbox"
            checked={onlySelected}
            onChange={(e) => {
              setOnlySelected(e.target.checked);
              setPage(0);
            }}
          />
          {t("dbTools.onlySelected", { number: selectedCount })}
        </label>
        <Pager page={current} pages={pages} set={setPage} />
      </div>
      <datalist id={choices}>
        {target.map((n) => (
          <option key={n} value={n} />
        ))}
      </datalist>
      {showTarget && (
        <div className="dbt-table-row dbt-list-head">
          <span>{t("dbTools.sourceTable")}</span>
          <span>{t("dbTools.targetTable")}</span>
          <small>{t("dbTools.status")}</small>
        </div>
      )}
      <div className="dbt-scroll dbt-table-list">
        {!shown.length && <div className="dbt-empty">{t("dbTools.noTables")}</div>}
        {shown.map((name) => {
          const has = sourceSet.has(name);
          const match = map.get(name) ?? name;
          const exists = targetSet.has(match);
          const mapped = !has && mappedNames.has(name);
          return (
            <div className={`dbt-table-row${picked.has(name) ? " active" : ""}`} key={name}>
              <label>
                <input
                  type="checkbox"
                  aria-label={name}
                  disabled={mapped}
                  checked={!mapped && picked.has(name)}
                  onChange={() => setPicked(toggle(picked, name))}
                />
                <span className="dbt-ellipsis" title={name}>
                  {has ? name : "—"}
                </span>
              </label>
              {showTarget && (
                <>
                  {has && picked.has(name) ? (
                    <input
                      className="text-input"
                      list={create && !replace && tool === "transfer" ? undefined : choices}
                      placeholder={t("dbTools.targetTable")}
                      aria-label={`${t("dbTools.targetTable")} · ${name}`}
                      value={match}
                      onFocus={(e) => e.currentTarget.select()}
                      onChange={(e) => edit(name, e.target.value)}
                    />
                  ) : (
                    <span className="dbt-ellipsis">{exists ? match : "—"}</span>
                  )}
                  <small className={(!has && !mapped) || !exists || (replace && picked.has(name)) ? "dbt-risk" : ""}>
                    {t(
                      mapped
                        ? "dbTools.mapped"
                        : !has
                          ? "dbTools.targetOnly"
                          : exists
                            ? replace && picked.has(name)
                              ? "dbTools.replaced"
                              : "dbTools.existing"
                            : create
                              ? "dbTools.newTable"
                              : "dbTools.sourceOnly"
                    )}
                  </small>
                </>
              )}
            </div>
          );
        })}
      </div>
    </section>
  );
}
