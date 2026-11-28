// SQL editor history: per connection, newest first, kept on this computer only
// (localStorage; SQL can hold secrets, so it never syncs).

export interface HistoryEntry {
  sql: string;
  database: string;
  at: number;
  ms?: number;
  ok: boolean;
}

const KEY = "nexterm.db.history";
export const HISTORY_MAX = 300;

type Store = Record<string, HistoryEntry[]>;

/** Add an entry; the same statement again moves to the top. Returns the new list. */
export function pushHistory(list: HistoryEntry[], entry: HistoryEntry, max = HISTORY_MAX): HistoryEntry[] {
  const sql = entry.sql.trim();
  if (!sql) return list;
  const rest = list.filter((e) => e.sql.trim() !== sql || e.database !== entry.database);
  return [{ ...entry, sql }, ...rest].slice(0, max);
}

export function filterHistory(list: HistoryEntry[], query: string): HistoryEntry[] {
  const q = query.trim().toLowerCase();
  if (!q) return list;
  const words = q.split(/\s+/);
  return list.filter((e) => {
    const s = e.sql.toLowerCase();
    return words.every((w) => s.includes(w));
  });
}

function read(storage: Pick<Storage, "getItem">): Store {
  try {
    const v = JSON.parse(storage.getItem(KEY) ?? "{}");
    return v && typeof v === "object" ? (v as Store) : {};
  } catch {
    return {};
  }
}

export function loadHistory(sessionId: string, storage: Pick<Storage, "getItem"> = localStorage): HistoryEntry[] {
  const list = read(storage)[sessionId];
  return Array.isArray(list) ? list : [];
}

export function saveHistory(sessionId: string, list: HistoryEntry[], storage: Pick<Storage, "getItem" | "setItem"> = localStorage): void {
  const all = read(storage);
  all[sessionId] = list;
  try {
    storage.setItem(KEY, JSON.stringify(all));
  } catch {
    // Full storage: drop the oldest half of every list and try once more.
    for (const k of Object.keys(all)) all[k] = all[k].slice(0, Math.floor(all[k].length / 2));
    try {
      storage.setItem(KEY, JSON.stringify(all));
    } catch {
      /* give up: history is a convenience */
    }
  }
}

export function clearHistory(sessionId: string, storage: Pick<Storage, "getItem" | "setItem"> = localStorage): void {
  saveHistory(sessionId, [], storage);
}
