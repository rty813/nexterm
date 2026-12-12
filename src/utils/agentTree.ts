import type { Conversation } from "./agentHistory";

export interface HistoryFolder {
  key: string;
  path: string;
  items: Conversation[];
}

/** Each distinct working directory has one row, in order of most recent activity. */
export function historyFolders(rows: Conversation[], unknown: string): HistoryFolder[] {
  const folders = new Map<string, HistoryFolder>();
  for (const row of rows) {
    const raw = row.cwd || "";
    const win = /^(?:[a-z]:[\\/]|\\\\|\/\/)/i.test(raw);
    const cleaned = win ? raw.replace(/^\\\\\?\\UNC\\/i, "//").replace(/^\\\\\?\\/, "").replaceAll("\\", "/") : raw;
    const path = cleaned.replace(/\/+$/, "") || (raw ? "/" : unknown);
    const label = win && /^[a-z]:$/i.test(path) ? path + "/" : path;
    const key = !raw ? "?" : win ? "win:" + label.toLowerCase() : "posix:" + label;
    if (!folders.has(key)) folders.set(key, {key, path:label, items:[]});
    folders.get(key)!.items.push(row);
  }
  return Array.from(folders.values());
}
