import type { NodeStatus, NodeSummary, ProtocolType } from "../types/domain";
import { NODE_AUTH_REQUIRED } from "../types/domain";

/**
 * Remote nodes on the controller side: node IDs, password kinds, which protocols may go
 * through a node, the `@node` suffix of quick connect. Mirrors `nexterm-core` `node::id` /
 * `node::password` and `node_manager::check_supported`.
 */

export const NODE_ID_LEN = 10;
/** The port a node listens on for direct (LAN) connections unless configured otherwise. */
export const DEFAULT_DIRECT_PORT = 7590;
/** Exactly this many characters: a one-time password. */
export const ONE_TIME_LEN = 6;
/** At least this many: a permanent password. */
export const PERMANENT_MIN_LEN = 8;

/** The bare 10 digits of a node ID typed with spaces or dashes, or null when it is not one. */
export function parseNodeId(input: string): string | null {
  const digits = input.replace(/[\s-]/g, "");
  return /^[1-9]\d{9}$/.test(digits) ? digits : null;
}

export function isNodeId(input: string): boolean {
  return parseNodeId(input) !== null;
}

/**
 * A direct (LAN) target typed where a node ID goes: `host`, `host:port`, `[v6]` or `[v6]:port`
 * (mirrors `nexterm-core` `node::direct::parse_address`; a missing port is the default). Null
 * when the text is a node ID or not an address.
 */
export function parseNodeAddress(input: string): string | null {
  const s = input.trim();
  if (!s || parseNodeId(s)) return null;
  if (/[\s/@]/.test(s) || s.includes("://")) return null;
  const portOk = (p: string | undefined) => p === undefined || (/^\d{1,5}$/.test(p) && Number(p) > 0 && Number(p) <= 65535);
  if (s.startsWith("[")) {
    const m = /^\[([0-9a-fA-F:.%]+)\](?::(\d{1,5}))?$/.exec(s);
    return m && portOk(m[2]) ? s : null;
  }
  const parts = s.split(":");
  if (parts.length > 2) return null;
  const [host, port] = parts;
  if (!/^[A-Za-z0-9._-]+$/.test(host) || !portOk(port)) return null;
  return s;
}

/** In a saved desktop route a partial ID must never become a hostname. Accept only
 * IP literals here. A bare IPv6 literal uses the default port, just like a bare IPv4. */
export function desktopNodeIp(input: string): string | null {
  const text = input.trim();
  const ipv4 = /^(\d+\.\d+\.\d+\.\d+)(?::(\d{1,5}))?$/.exec(text);
  if (ipv4) {
    if (!ipv4[1].split(".").every((s) => /^(0|[1-9]\d{0,2})$/.test(s) && Number(s) <= 255)) return null;
    return parseNodeAddress(text);
  }
  const wrapped = /^\[([\da-fA-F:.]+)\](?::(\d{1,5}))?$/.exec(text);
  const host = wrapped ? wrapped[1] : text;
  if (!/^[\da-fA-F:.]+$/.test(host) || !host.includes(":")) return null;
  try {
    // URL validates the IPv6 groups, compression and optional embedded IPv4.
    const h = new URL(`http://[${host}]/`).hostname;
    return parseNodeAddress(h + (wrapped?.[2] ? `:${wrapped[2]}` : ""));
  } catch {
    return null;
  }
}

export function parseDesktopNode(input: string): string | null {
  return parseNodeId(input) ?? desktopNodeIp(input);
}

/** UI-only aliases for IP-based desktop sessions. The backend always checks
 * the authenticated ID and key. Never guess a status for an ambiguous IP. */
export function desktopNodeStatuses(nodes: Pick<NodeSummary, "id" | "direct">[], status: Record<string, NodeStatus>) {
  const aliases = new Map<string, string | null>();
  for (const node of nodes) {
    if (!node.direct) continue;
    const direct = desktopNodeIp(node.direct);
    if (!direct) continue;
    const base = direct.startsWith("[") ? direct.slice(0, direct.indexOf("]") + 1) : direct.split(":")[0];
    const port = direct === base ? DEFAULT_DIRECT_PORT : Number(direct.slice(base.length + 1));
    const key = `${base}:${port}`;
    for (const alias of port === DEFAULT_DIRECT_PORT ? [base, key] : [key]) {
      aliases.set(alias, aliases.has(alias) ? null : node.id);
    }
  }
  const next = { ...status };
  for (const [alias, id] of aliases) {
    if (id && status[id]) next[alias] = status[id];
  }
  return next;
}

/** `123 456 7890`; anything that is not a node ID is returned unchanged. */
export function formatNodeId(id: string): string {
  const digits = parseNodeId(id);
  if (!digits) return id;
  return `${digits.slice(0, 3)} ${digits.slice(3, 6)} ${digits.slice(6)}`;
}

/** What an ID field shows while typing: digits only (at most 10), grouped 3-3-4. */
export function groupNodeIdInput(raw: string): string {
  const d = raw.replace(/\D/g, "").slice(0, NODE_ID_LEN);
  return [d.slice(0, 3), d.slice(3, 6), d.slice(6)].filter(Boolean).join(" ");
}

export type NodePasswordKind = "oneTime" | "permanent";

/** By length in characters, as the node checks it: 6 → one-time, 8 or more → permanent. */
export function passwordKind(password: string): NodePasswordKind | null {
  const n = Array.from(password).length;
  if (n === ONE_TIME_LEN) return "oneTime";
  if (n >= PERMANENT_MIN_LEN) return "permanent";
  return null;
}

/**
 * Whether a session can go through a node: everything (SSH / Telnet / TCP / RDP / VNC / databases
 * dial from the node; serial ports, ADB devices and local shells are on the node's machine)
 * except SQLite, a file on this computer.
 */
export function protocolUsesNode(protocol: ProtocolType, dbEngine?: string): boolean {
  return !(protocol === "database" && (dbEngine ?? "").trim().toLowerCase() === "sqlite");
}

/** `via` of the ADB commands for a device on a node's machine. */
export function nodeAdbVia(node: string | null | undefined): string | null {
  return node ? `node:${node}` : null;
}

/** A connect error (possibly wrapped, e.g. "TCP 连接失败 (...): node_auth_required: ...") that needs the node's password. */
export function isNodeAuthRequired(message: string | null | undefined): boolean {
  return Boolean(message && message.includes(NODE_AUTH_REQUIRED));
}

/** The message without the machine-readable `node_auth_required: ` marker. */
export function stripNodeErrorCode(message: string): string {
  return message.replace(new RegExp(`${NODE_AUTH_REQUIRED}:?\\s*`, "g"), "");
}

/** What a node is called in tabs and pickers: its name, else the grouped ID. */
export function nodeLabel(id: string, nodes: Pick<NodeSummary, "id" | "name">[]): string {
  const name = nodes.find((n) => n.id === id)?.name.trim();
  return name || formatNodeId(id);
}

/** The letter on a tab's node mark: the first letter or digit of the node's label, upper case. */
export function nodeInitial(label: string): string {
  const ch = [...label.trim()].find((c) => /[\p{L}\p{N}]/u.test(c));
  return ch ? ch.toUpperCase() : "?";
}

/** Number of node mark colors (`.node-mark.c0` ... in app.css). */
export const NODE_COLORS = 8;

/** A stable color slot for a node (by its ID), so tabs of different nodes look different. */
export function nodeColor(id: string): number {
  let h = 0x811c9dc5;
  for (const c of id.replace(/\D/g, "")) h = Math.imul(h ^ c.charCodeAt(0), 0x01000193) >>> 0;
  h = Math.imul(h ^ (h >>> 16), 0x45d9f3b) >>> 0;
  return ((h ^ (h >>> 16)) >>> 0) % NODE_COLORS;
}

/** A trailing ` @ref` (after whitespace, so `user@host` is never taken for one). */
const SUFFIX = /\s+@([^@]+)$/;

/** Split quick-connect input into the target and the `@<node ID or name>` suffix, if any. */
export function splitNodeSuffix(raw: string): { rest: string; ref: string | null } {
  const s = raw.trim();
  const m = SUFFIX.exec(s);
  if (!m) return { rest: s, ref: null };
  return { rest: s.slice(0, m.index).trim(), ref: m[1].trim() };
}

/**
 * The node a suffix names: a node ID (saved or not), or a saved node's name (case-insensitive).
 * Null when it names nothing.
 */
export function resolveNodeRef(ref: string, nodes: Pick<NodeSummary, "id" | "name">[]): string | null {
  if (/^[\d\s-]+$/.test(ref)) return parseNodeId(ref);
  const want = ref.trim().toLowerCase();
  return nodes.find((n) => n.name.trim().toLowerCase() === want)?.id ?? null;
}
