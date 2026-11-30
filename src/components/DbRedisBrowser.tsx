import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronDown, ChevronRight, Clock, Copy, KeyRound, Plus, RefreshCw, Search, Terminal, Trash2 } from "lucide-react";
import { db } from "../services/db";
import { backend } from "../services/backend";
import type { Cell, DbInfo, RedisKey, RedisValue, RedisWrite, TreeNode } from "../types/db";
import { cellFullText, cellText } from "../utils/dbCell";
import { formatReply, keyName, keyTree, ttlText, type KeyFolder } from "../utils/redisKeys";
import { confirmAsk } from "../utils/confirm";
import { DbModal } from "./DbDialogs";
import { useContextMenu } from "./ContextMenu";

const TYPES = ["", "string", "hash", "list", "set", "zset", "stream"];
const SCAN_COUNT = 1000;

interface Props {
  paneId: string;
  info: DbInfo;
  visible: boolean;
  onToast: (msg: string) => void;
}

/** Redis: databases, keys (scanned, grouped by ":"), the value of the selected key, a console. */
export const DbRedisBrowser: React.FC<Props> = ({ paneId, info, visible, onToast }) => {
  const { t } = useTranslation();
  const openMenu = useContextMenu();
  const readOnly = info.readOnly;
  const [dbs, setDbs] = useState<TreeNode[]>([]);
  const [dbIndex, setDbIndex] = useState(Number(info.database) || 0);
  const [pattern, setPattern] = useState("");
  const [applied, setApplied] = useState("*");
  const [kind, setKind] = useState("");
  const [keys, setKeys] = useState<RedisKey[]>([]);
  const [cursor, setCursor] = useState("0");
  const [scanning, setScanning] = useState(false);
  const [separator, setSeparator] = useState(":");
  const [open, setOpen] = useState<Set<string>>(new Set());
  const [selected, setSelected] = useState<RedisKey | null>(null);
  const [value, setValue] = useState<RedisValue | null>(null);
  const [valueError, setValueError] = useState("");
  const [adding, setAdding] = useState(false);
  const [showConsole, setShowConsole] = useState(false);
  const scanId = useRef(0);

  const loadDbs = useCallback(() => {
    void db.tree(paneId, []).then(setDbs, (e) => onToast(String(e)));
  }, [paneId, onToast]);
  useEffect(loadDbs, [loadDbs]);

  /** Scan from the start (`reset`) or go on from the cursor, until enough keys came back. */
  const scan = useCallback(
    async (reset: boolean) => {
      const id = ++scanId.current;
      setScanning(true);
      let c = reset ? "0" : cursor;
      let got: RedisKey[] = [];
      try {
        // SCAN may return few keys per call on a sparse match: keep going for a while.
        for (let i = 0; i < 20; i++) {
          const page = await db.redisScan(paneId, dbIndex, c, applied, kind, SCAN_COUNT);
          if (id !== scanId.current) return;
          got = got.concat(page.keys);
          c = page.cursor;
          if (c === "0" || got.length >= 500) break;
        }
        setKeys((k) => (reset ? got : [...k, ...got]));
        setCursor(c);
      } catch (e) {
        onToast(String(e));
      } finally {
        if (id === scanId.current) setScanning(false);
      }
    },
    [paneId, dbIndex, applied, kind, cursor, onToast]
  );

  useEffect(() => {
    setSelected(null);
    setValue(null);
    void scan(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [dbIndex, applied, kind]);

  const loadValue = useCallback(
    async (k: RedisKey | null) => {
      if (!k) return;
      setValueError("");
      try {
        setValue(await db.redisKey(paneId, dbIndex, k.key));
      } catch (e) {
        setValue(null);
        setValueError(String(e));
      }
    },
    [paneId, dbIndex]
  );
  useEffect(() => {
    void loadValue(selected);
  }, [selected, loadValue]);

  const write = async (op: RedisWrite, done?: string) => {
    try {
      await db.redisWrite(paneId, dbIndex, op);
      if (done) onToast(done);
      return true;
    } catch (e) {
      onToast(String(e));
      return false;
    }
  };

  const deleteKey = async (k: RedisKey) => {
    if (!(await confirmAsk(t("db.redis.confirmDelete", { key: keyName(k.key) })))) return;
    if (await write({ op: "del", key: k.key })) {
      setKeys((list) => list.filter((x) => x !== k));
      if (selected === k) {
        setSelected(null);
        setValue(null);
      }
      loadDbs();
    }
  };

  const tree = useMemo(() => keyTree(keys, separator), [keys, separator]);

  const keyMenu = (e: React.MouseEvent, k: RedisKey) => {
    e.preventDefault();
    openMenu(e, [
      { label: t("db.redis.copyKey"), onClick: () => void backend.writeClipboard(keyName(k.key)) },
      { label: t("db.redis.delete"), danger: true, disabled: readOnly, onClick: () => void deleteKey(k) },
    ]);
  };

  const renderFolder = (f: KeyFolder, depth: number): React.ReactNode => (
    <>
      {f.folders.map((sub) => {
        const isOpen = open.has(sub.prefix);
        return (
          <React.Fragment key={sub.prefix}>
            <div
              className="db-tree-row"
              style={{ paddingLeft: 8 + depth * 14 }}
              onClick={() =>
                setOpen((s) => {
                  const n = new Set(s);
                  if (n.has(sub.prefix)) n.delete(sub.prefix);
                  else n.add(sub.prefix);
                  return n;
                })
              }
            >
              <span className="db-tree-caret">{isOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}</span>
              <span className="db-tree-name">{sub.name}</span>
              <span className="db-tree-detail">{sub.count}</span>
            </div>
            {isOpen && renderFolder(sub, depth + 1)}
          </React.Fragment>
        );
      })}
      {f.keys.map((k, i) => {
        const name = keyName(k.key);
        const short = separator && f.prefix && name.startsWith(f.prefix) ? name.slice(f.prefix.length) : name;
        return (
          <div
            key={`${name}-${i}`}
            className={`db-tree-row ${selected === k ? "selected" : ""}`}
            style={{ paddingLeft: 22 + depth * 14 }}
            onClick={() => setSelected(k)}
            onContextMenu={(e) => keyMenu(e, k)}
            title={name}
          >
            <span className={`db-redis-type t-${k.type}`}>{k.type.slice(0, 3)}</span>
            <span className="db-tree-name">{short || name}</span>
            {k.ttl >= 0 && <span className="db-tree-detail">{ttlText(k.ttl)}</span>}
          </div>
        );
      })}
    </>
  );

  return (
    <div className="db-redis" style={{ display: visible ? "flex" : "none" }}>
      <div className="db-redis-side">
        <div className="db-tree-tools">
          <select className="text-input db-db-select" value={dbIndex} onChange={(e) => setDbIndex(Number(e.target.value))}>
            {(dbs.length ? dbs : [{ name: `db${dbIndex}`, kind: "database", leaf: true } as TreeNode]).map((d) => (
              <option key={d.name} value={Number(d.name.slice(2))}>
                {d.name}
                {d.detail && d.detail !== "0" ? ` (${d.detail})` : ""}
              </option>
            ))}
          </select>
          <select className="text-input db-redis-kind" value={kind} onChange={(e) => setKind(e.target.value)} title={t("db.redis.type")}>
            {TYPES.map((x) => (
              <option key={x} value={x}>
                {x || t("db.redis.allTypes")}
              </option>
            ))}
          </select>
          <button type="button" className="btn-ghost btn-xs" title={t("db.refresh")} onClick={() => (loadDbs(), void scan(true))}>
            <RefreshCw size={13} className={scanning ? "spin" : ""} />
          </button>
          {!readOnly && (
            <button type="button" className="btn-ghost btn-xs" title={t("db.redis.add")} onClick={() => setAdding(true)}>
              <Plus size={13} />
            </button>
          )}
        </div>
        <div className="db-tree-tools">
          <div className="db-tree-search">
            <Search size={12} />
            <input
              className="text-input"
              placeholder={t("db.redis.pattern")}
              value={pattern}
              onChange={(e) => setPattern(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && setApplied(pattern.trim() ? (/[*?[]/.test(pattern) ? pattern.trim() : `*${pattern.trim()}*`) : "*")}
            />
          </div>
          <input className="text-input db-redis-sep" value={separator} onChange={(e) => setSeparator(e.target.value)} title={t("db.redis.separator")} />
        </div>
        <div className="db-tree-body">
          {renderFolder(tree, 0)}
          {keys.length === 0 && !scanning && <div className="db-tree-muted">{t("db.redis.noKeys")}</div>}
        </div>
        <div className="db-statusbar">
          <span>{t("db.redis.loaded", { count: keys.length })}</span>
          <span className="db-spacer" />
          {cursor !== "0" && (
            <button type="button" className="btn-ghost btn-xs" disabled={scanning} onClick={() => void scan(false)}>
              {t("db.redis.more")}
            </button>
          )}
        </div>
      </div>
      <div className="db-redis-main">
        <div className="db-redis-value">
          {selected && value ? (
            <RedisValueView
              k={selected}
              value={value}
              readOnly={readOnly}
              write={write}
              reload={() => void loadValue(selected)}
              onDelete={() => void deleteKey(selected)}
              onRenamed={(to) => {
                const next = { ...selected, key: to };
                setKeys((list) => list.map((x) => (x === selected ? next : x)));
                setSelected(next);
              }}
            />
          ) : valueError ? (
            <div className="db-tab-error">{valueError}</div>
          ) : (
            <div className="db-placeholder">
              <KeyRound size={28} />
              <span>{t("db.redis.pick")}</span>
            </div>
          )}
        </div>
        <div className={`db-redis-console-wrap ${showConsole ? "open" : ""}`}>
          <button type="button" className="db-console-toggle" onClick={() => setShowConsole((v) => !v)}>
            <Terminal size={12} /> {t("db.redis.console")} {showConsole ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
          </button>
          {showConsole && <RedisConsole paneId={paneId} dbIndex={dbIndex} onChanged={() => selected && void loadValue(selected)} />}
        </div>
      </div>
      {adding && (
        <RedisAddKey
          onClose={() => setAdding(false)}
          onAdd={async (op) => {
            if (await write(op)) {
              setAdding(false);
              void scan(true);
              loadDbs();
            }
          }}
        />
      )}
    </div>
  );
};

const RedisValueView: React.FC<{
  k: RedisKey;
  value: RedisValue;
  readOnly: boolean;
  write: (op: RedisWrite, done?: string) => Promise<boolean>;
  reload: () => void;
  onDelete: () => void;
  onRenamed: (to: Cell) => void;
}> = ({ k, value, readOnly, write, reload, onDelete, onRenamed }) => {
  const { t } = useTranslation();
  const [text, setText] = useState("");
  const [ttl, setTtl] = useState("");
  const [field, setField] = useState("");
  const [fieldValue, setFieldValue] = useState("");
  const [score, setScore] = useState("0");
  const name = keyName(k.key);

  useEffect(() => {
    setText(value.type === "string" ? cellFullText(value.value as Cell) : "");
    setTtl(value.ttl >= 0 ? String(Math.ceil(value.ttl / 1000)) : "");
  }, [value]);

  const after = async (op: RedisWrite) => {
    if (await write(op)) reload();
  };

  const [renaming, setRenaming] = useState<string | null>(null);
  const rename = async (to: string) => {
    setRenaming(null);
    if (to && to !== name && (await write({ op: "rename", key: k.key, to }))) onRenamed(to);
  };

  const items = Array.isArray(value.value) ? (value.value as unknown[]) : [];
  const ro = readOnly;

  return (
    <div className="db-redis-detail">
      <div className="db-redis-head">
        <span className={`db-redis-type t-${value.type}`}>{value.type}</span>
        {renaming !== null ? (
          <input
            className="text-input db-redis-rename"
            autoFocus
            value={renaming}
            placeholder={t("db.redis.renameTo")}
            onChange={(e) => setRenaming(e.target.value)}
            onBlur={() => setRenaming(null)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void rename(renaming.trim());
              if (e.key === "Escape") setRenaming(null);
            }}
          />
        ) : (
          <span className="db-redis-keyname" title={name}>
            {name}
          </span>
        )}
        <button type="button" className="btn-ghost btn-xs" title={t("db.redis.copyKey")} onClick={() => void backend.writeClipboard(name)}>
          <Copy size={12} />
        </button>
        <span className="db-spacer" />
        <span className="db-redis-meta">
          <Clock size={12} />
          <input
            className="text-input db-redis-ttl"
            value={ttl}
            placeholder={t("db.redis.noTtl")}
            disabled={ro}
            onChange={(e) => setTtl(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void after({ op: "expire", key: k.key, ttl: ttl.trim() ? Number(ttl) : -1 });
            }}
            title={t("db.redis.ttlTip")}
          />
          {t("db.redis.len", { count: value.len })}
        </span>
        {!ro && (
          <>
            <button type="button" className="btn-ghost btn-xs" onClick={() => setRenaming(name)}>
              {t("db.redis.rename")}
            </button>
            <button type="button" className="btn-ghost btn-xs danger" title={t("db.redis.delete")} onClick={onDelete}>
              <Trash2 size={13} />
            </button>
          </>
        )}
        <button type="button" className="btn-ghost btn-xs" title={t("db.refresh")} onClick={reload}>
          <RefreshCw size={13} />
        </button>
      </div>
      {value.truncated && <div className="db-truncated">{t("db.redis.truncated", { count: items.length || value.len })}</div>}
      {value.type === "string" ? (
        <div className="db-redis-string">
          <textarea className="text-input db-redis-text" value={text} readOnly={ro || value.truncated} onChange={(e) => setText(e.target.value)} />
          {!ro && !value.truncated && (
            <div className="db-redis-actions">
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => {
                  try {
                    setText(JSON.stringify(JSON.parse(text), null, 2));
                  } catch {
                    /* not JSON */
                  }
                }}
              >
                {t("db.redis.formatJson")}
              </button>
              <button type="button" className="btn-primary btn-xs" onClick={() => void after({ op: "set", key: k.key, value: text })}>
                {t("db.redis.saveValue")}
              </button>
            </div>
          )}
        </div>
      ) : value.type === "stream" ? (
        <div className="db-redis-items">
          {items.map((it, i) => {
            const [id, fields] = it as [string, Record<string, Cell>];
            return (
              <div key={i} className="db-redis-item">
                <span className="db-mono db-redis-field">{id}</span>
                <span className="db-mono db-redis-val">{Object.entries(fields).map(([f, v]) => `${f}=${cellText(v, 200)}`).join("  ")}</span>
                {!ro && (
                  <button type="button" className="btn-ghost btn-xs" onClick={() => void after({ op: "xdel", key: k.key, id })}>
                    <Trash2 size={12} />
                  </button>
                )}
              </div>
            );
          })}
        </div>
      ) : (
        <div className="db-redis-items">
          {items.map((it, i) => {
            const pair = value.type === "hash" || value.type === "zset";
            const [a, b] = pair ? (it as [Cell, Cell]) : [it as Cell, null];
            const remove: RedisWrite | null =
              value.type === "hash" ? { op: "hdel", key: k.key, field: a } : value.type === "set" ? { op: "srem", key: k.key, member: a } : value.type === "zset" ? { op: "zrem", key: k.key, member: a } : value.type === "list" ? { op: "lrem", key: k.key, value: a } : null;
            return (
              <div key={i} className="db-redis-item">
                {value.type === "list" && <span className="db-redis-index">{i}</span>}
                <span className="db-mono db-redis-field" title={cellFullText(a)}>
                  {cellText(a, 300)}
                </span>
                {pair && (
                  <span className="db-mono db-redis-val" title={cellFullText(b)}>
                    {cellText(b, 300)}
                  </span>
                )}
                <button type="button" className="btn-ghost btn-xs" title={t("db.grid.copy")} onClick={() => void backend.writeClipboard(cellFullText(pair && value.type === "hash" ? b : a))}>
                  <Copy size={12} />
                </button>
                {!ro && remove && (
                  <button type="button" className="btn-ghost btn-xs" onClick={() => void after(remove)}>
                    <Trash2 size={12} />
                  </button>
                )}
              </div>
            );
          })}
          {items.length === 0 && <div className="db-tree-muted">{t("db.redis.emptyValue")}</div>}
        </div>
      )}
      {!ro && value.type !== "string" && (
        <form
          className="db-redis-add"
          onSubmit={(e) => {
            e.preventDefault();
            const op: RedisWrite | null =
              value.type === "hash" ? { op: "hset", key: k.key, field, value: fieldValue } :
              value.type === "list" ? { op: "rpush", key: k.key, value: field } :
              value.type === "set" ? { op: "sadd", key: k.key, member: field } :
              value.type === "zset" ? { op: "zadd", key: k.key, member: field, score: Number(score) || 0 } :
              value.type === "stream" ? { op: "xadd", key: k.key, fields: [[field, fieldValue]] } : null;
            if (op && field) void after(op).then(() => (setField(""), setFieldValue("")));
          }}
        >
          <input className="text-input" placeholder={value.type === "hash" || value.type === "stream" ? t("db.redis.field") : t("db.redis.member")} value={field} onChange={(e) => setField(e.target.value)} />
          {(value.type === "hash" || value.type === "stream") && <input className="text-input" placeholder={t("db.redis.value")} value={fieldValue} onChange={(e) => setFieldValue(e.target.value)} />}
          {value.type === "zset" && <input className="text-input db-redis-score" placeholder={t("db.redis.score")} value={score} onChange={(e) => setScore(e.target.value)} />}
          <button type="submit" className="btn-secondary btn-xs" disabled={!field}>
            <Plus size={12} /> {value.type === "list" ? t("db.redis.push") : t("db.redis.addItem")}
          </button>
        </form>
      )}
    </div>
  );
};

const RedisAddKey: React.FC<{ onClose: () => void; onAdd: (op: RedisWrite) => void }> = ({ onClose, onAdd }) => {
  const { t } = useTranslation();
  const [type, setType] = useState("string");
  const [key, setKey] = useState("");
  const [field, setField] = useState("");
  const [value, setValue] = useState("");
  const [ttl, setTtl] = useState("");
  const submit = () => {
    if (!key) return;
    const op: RedisWrite =
      type === "string" ? { op: "set", key, value, ttl: ttl ? Number(ttl) : null } :
      type === "hash" ? { op: "hset", key, field, value } :
      type === "list" ? { op: "rpush", key, value } :
      type === "set" ? { op: "sadd", key, member: value } :
      type === "zset" ? { op: "zadd", key, member: value, score: Number(field) || 0 } :
      { op: "xadd", key, fields: [[field, value]] };
    onAdd(op);
  };
  return (
    <DbModal
      title={t("db.redis.add")}
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn-ghost" onClick={onClose}>
            {t("db.cancel")}
          </button>
          <button type="button" className="btn-primary" disabled={!key} onClick={submit}>
            {t("db.redis.create")}
          </button>
        </>
      }
    >
      <div className="db-form">
        <div className="form-grid-2">
          <label className="field">
            <span>{t("db.redis.type")}</span>
            <select className="text-input" value={type} onChange={(e) => setType(e.target.value)}>
              {TYPES.filter(Boolean).map((x) => (
                <option key={x} value={x}>
                  {x}
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span>{t("db.redis.key")}</span>
            <input className="text-input" value={key} autoFocus onChange={(e) => setKey(e.target.value)} />
          </label>
        </div>
        {(type === "hash" || type === "stream" || type === "zset") && (
          <label className="field">
            <span>{type === "zset" ? t("db.redis.score") : t("db.redis.field")}</span>
            <input className="text-input" value={field} onChange={(e) => setField(e.target.value)} />
          </label>
        )}
        <label className="field">
          <span>{type === "set" || type === "zset" ? t("db.redis.member") : t("db.redis.value")}</span>
          <textarea className="text-input" rows={4} value={value} onChange={(e) => setValue(e.target.value)} />
        </label>
        {type === "string" && (
          <label className="field">
            <span>{t("db.redis.ttlSeconds")}</span>
            <input className="text-input" value={ttl} placeholder={t("db.redis.noTtl")} onChange={(e) => setTtl(e.target.value)} />
          </label>
        )}
      </div>
    </DbModal>
  );
};

const RedisConsole: React.FC<{ paneId: string; dbIndex: number; onChanged: () => void }> = ({ paneId, dbIndex, onChanged }) => {
  const { t } = useTranslation();
  const [line, setLine] = useState("");
  const [log, setLog] = useState<{ cmd: string; out: string; error?: boolean }[]>([]);
  const [past, setPast] = useState<string[]>([]);
  const [pos, setPos] = useState(-1);
  const [busy, setBusy] = useState(false);
  const end = useRef<HTMLDivElement>(null);
  useEffect(() => {
    end.current?.scrollIntoView({ block: "end" });
  }, [log]);

  const run = async () => {
    const cmd = line.trim();
    if (!cmd || busy) return;
    setLine("");
    setPast((p) => [cmd, ...p.filter((x) => x !== cmd)].slice(0, 100));
    setPos(-1);
    const head = cmd.split(/\s+/)[0].toUpperCase();
    if (["FLUSHDB", "FLUSHALL", "SHUTDOWN"].includes(head) && !(await confirmAsk(t("db.redis.confirmDanger", { cmd: head })))) return;
    setBusy(true);
    try {
      const out = await db.redisCommand(paneId, dbIndex, cmd);
      setLog((l) => [...l, { cmd, out: formatReply(out) }]);
      onChanged();
    } catch (e) {
      setLog((l) => [...l, { cmd, out: String(e), error: true }]);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="db-redis-console">
      <div className="db-console-log">
        {log.map((x, i) => (
          <div key={i} className="db-console-entry">
            <div className="db-console-cmd">db{dbIndex}&gt; {x.cmd}</div>
            <pre className={x.error ? "error" : ""}>{x.out}</pre>
          </div>
        ))}
        <div ref={end} />
      </div>
      <div className="db-console-input">
        <span>db{dbIndex}&gt;</span>
        <input
          className="text-input"
          value={line}
          placeholder={t("db.redis.consoleHint")}
          disabled={busy}
          onChange={(e) => setLine(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void run();
            else if (e.key === "ArrowUp" && past.length) {
              e.preventDefault();
              const n = Math.min(past.length - 1, pos + 1);
              setPos(n);
              setLine(past[n]);
            } else if (e.key === "ArrowDown") {
              e.preventDefault();
              const n = pos - 1;
              setPos(Math.max(-1, n));
              setLine(n >= 0 ? past[n] : "");
            }
          }}
        />
      </div>
    </div>
  );
};
