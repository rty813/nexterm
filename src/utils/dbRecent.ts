// Conditions typed before (WHERE, MongoDB filter / sort / projection), offered again in a
// dropdown. Kept on this computer only (they can hold values from the data).

const PREFIX = "nexterm.db.recent.";
const MAX = 30;

/** `value` first, without an older copy, at most `max` entries. */
export function pushRecent(list: string[], value: string, max = MAX): string[] {
  const v = value.trim();
  if (!v) return list;
  return [v, ...list.filter((x) => x !== v)].slice(0, max);
}

/** Entries that hold `text` (all of them when it is empty), the newest first. */
export function matchRecent(list: string[], text: string): string[] {
  const q = text.trim().toLowerCase();
  return q ? list.filter((x) => x.toLowerCase().includes(q) && x !== text.trim()) : list;
}

export function loadRecent(key: string, storage: Pick<Storage, "getItem"> = localStorage): string[] {
  try {
    const v = JSON.parse(storage.getItem(PREFIX + key) ?? "[]");
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string").slice(0, MAX) : [];
  } catch {
    return [];
  }
}

export function saveRecent(key: string, list: string[], storage: Pick<Storage, "setItem"> = localStorage): void {
  try {
    storage.setItem(PREFIX + key, JSON.stringify(list.slice(0, MAX)));
  } catch {
    // Storage full or blocked: not remembered.
  }
}

/** Remembers a submitted value; returns the new list. */
export function rememberRecent(key: string, value: string): string[] {
  const next = pushRecent(loadRecent(key), value);
  saveRecent(key, next);
  return next;
}

const VIEW_KEY = "nexterm.db.mongoView";

/** The MongoDB view used last: documents or table. */
export function loadMongoView(storage: Pick<Storage, "getItem"> = localStorage): "docs" | "table" {
  return storage.getItem(VIEW_KEY) === "table" ? "table" : "docs";
}

export function saveMongoView(view: "docs" | "table", storage: Pick<Storage, "setItem"> = localStorage): void {
  try {
    storage.setItem(VIEW_KEY, view);
  } catch {
    // Not remembered.
  }
}
