// Redis key browser: grouping keys into a folder tree by a separator, and TTL text.
import type { Cell } from "../types/db";
import type { RedisKey } from "../types/db";
import { cellText } from "./dbCell";

export interface KeyFolder {
  name: string;
  /** Path of the folder ("a:b:"). */
  prefix: string;
  folders: KeyFolder[];
  keys: RedisKey[];
  count: number;
}

export function keyName(k: Cell): string {
  return typeof k === "string" ? k : cellText(k, 200);
}

/** Group keys into folders by `sep` (e.g. "user:1:name" → user / 1 / name). Empty sep: flat. */
export function keyTree(keys: RedisKey[], sep: string): KeyFolder {
  const root: KeyFolder = { name: "", prefix: "", folders: [], keys: [], count: 0 };
  const sorted = [...keys].sort((a, b) => keyName(a.key).localeCompare(keyName(b.key)));
  for (const k of sorted) {
    root.count++;
    const name = keyName(k.key);
    if (!sep || typeof k.key !== "string") {
      root.keys.push(k);
      continue;
    }
    const parts = name.split(sep);
    let node = root;
    for (let i = 0; i < parts.length - 1; i++) {
      const prefix = parts.slice(0, i + 1).join(sep) + sep;
      let child = node.folders.find((f) => f.prefix === prefix);
      if (!child) {
        child = { name: parts[i], prefix, folders: [], keys: [], count: 0 };
        node.folders.push(child);
      }
      child.count++;
      node = child;
    }
    node.keys.push(k);
  }
  return root;
}

/** "12s", "5m 3s", "2h 4m", "3d 1h"; "" for no expiry. */
export function ttlText(ms: number): string {
  if (ms < 0) return "";
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ${m % 60}m`;
  return `${Math.floor(h / 24)}d ${h % 24}h`;
}

/** Quote an argument for the console (`redis-cli` rules). */
export function quoteArg(s: string): string {
  if (s && !/[\s"'\\]/.test(s)) return s;
  return `"${s.replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\n/g, "\\n").replace(/\r/g, "\\r").replace(/\t/g, "\\t")}"`;
}

/** Console reply as redis-cli prints it. */
export function formatReply(v: unknown, indent = ""): string {
  if (v === null || v === undefined) return "(nil)";
  if (typeof v === "number") return `(integer) ${v}`;
  if (typeof v === "string") return JSON.stringify(v);
  if (Array.isArray(v)) {
    if (!v.length) return "(empty array)";
    const w = String(v.length).length;
    return v
      .map((x, i) => {
        const head = `${String(i + 1).padStart(w)}) `;
        const body = formatReply(x, indent + " ".repeat(head.length));
        return (i === 0 ? "" : indent) + head + body;
      })
      .join("\n");
  }
  const o = v as Record<string, unknown>;
  if (typeof o.$status === "string") return o.$status;
  if (typeof o.$error === "string") return `(error) ${o.$error}`;
  if (typeof o.$bin === "string") return `0x${o.$bin}`;
  if (typeof o.$text === "string") return JSON.stringify(o.$text);
  return JSON.stringify(v);
}
