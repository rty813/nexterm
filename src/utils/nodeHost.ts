/**
 * Pure helpers of the node program's window (`nexterm-node-gui`, sources in `src/node-gui/`):
 * one-time password rotation <-> `node.toml`, rule lists, serial rules, status summaries,
 * audit lines and formatting. Mirrors `nexterm-core` `node::host_store` / `node::policy`.
 */

import { PERMANENT_MIN_LEN } from "./nodes";
import type { DesktopAccess, HostStatus, Mode, Policy, PrefsView } from "../node-gui/api";

/** A viewer has no authority over the process hosting the node. Older and non-Windows
 * GUIs omit the token state. The native command repeats the session checks. */
export function nodeRunAccess(
  mode: Mode,
  runLevel: PrefsView["runLevel"],
  status: Pick<HostStatus, "pending" | "sessions"> | null,
  changed: boolean,
) {
  if (mode !== "host" || runLevel === undefined) return null;
  const active = !status || status.pending?.length || status.sessions.some((s) => s.streams.length > 0);
  return {
    level: runLevel ?? "unknown",
    canElevate: runLevel === "standard" || runLevel === "limited",
    blocked: changed ? "saveFirst" : active ? "finishSessions" : null,
  } as const;
}

export type DesktopPolicy = Pick<Policy, "desktop" | "desktop_audio" | "desktop_clipboard" | "desktop_clipboard_files">;

/** Preserve file roots and unrelated policy changes made outside the GUI. */
export function withDesktopPolicy(base: Policy, edit: DesktopPolicy | null): Policy {
  if (!edit) return base;
  const next = { ...base, ...edit };
  if (next.desktop !== "control") next.desktop_clipboard = false;
  if (!next.desktop_clipboard) next.desktop_clipboard_files = false;
  if (!next.desktop || next.desktop === "off") next.desktop_audio = false;
  return next;
}

/** The Stop button addresses the shared desktop stream, never the entire node session. */
export function activeDesktops(status: Pick<HostStatus, "sessions"> | null) {
  return (status?.sessions ?? []).flatMap((session) =>
    session.streams.filter((stream) => stream.kind === "desktop")
      .map((stream) => ({ key: stream.key, who: session.deviceName || session.peer, desktop: stream.desktop }))
  );
}

export function desktopScope(access: DesktopAccess, t: (key: string) => string) {
  const labels = [t(access.viewOnly ? "desktop.view" : "desktop.control")];
  if (access.clipboard) labels.push(t("desktop.clipboard"));
  if (access.clipboard && access.clipboardFiles) labels.push(t("desktop.clipboardFiles"));
  if (access.audio) labels.push(t("desktop.audio"));
  return labels.join(" · ");
}

export type RotationMode = "after_each" | "interval" | "manual" | "off";

export interface Rotation {
  mode: RotationMode;
  /** Minutes for `interval` (kept for the other modes so switching back keeps the value). */
  minutes: number;
}

/** `30m`, `2h`, `45` -> minutes, or null (Rust `host_store::parse_minutes`). */
export function parseMinutes(input: string): number | null {
  const s = input.trim().toLowerCase();
  let num = s;
  let mult = 1;
  if (s.endsWith("h")) {
    num = s.slice(0, -1);
    mult = 60;
  } else if (s.endsWith("m")) {
    num = s.slice(0, -1);
  }
  if (!/^\d+$/.test(num.trim())) return null;
  const n = Number(num.trim()) * mult;
  return n > 0 && Number.isSafeInteger(n) ? n : null;
}

/** `[auth]` of `node.toml` -> what the rotation picker shows. */
export function rotationFromAuth(auth: { one_time: string; one_time_interval: string }): Rotation {
  const minutes = parseMinutes(auth.one_time_interval) ?? 30;
  const m = auth.one_time.trim().toLowerCase();
  const mode: RotationMode = m === "interval" || m === "manual" || m === "off" ? m : "after_each";
  return { mode, minutes };
}

/** The picker -> `one_time` / `one_time_interval`. */
export function rotationToAuth(r: Rotation): { one_time: RotationMode; one_time_interval: string } {
  const minutes = Math.max(1, Math.round(r.minutes) || 30);
  return { one_time: r.mode, one_time_interval: `${minutes}m` };
}

export interface StreamLike {
  bytesIn: number;
  bytesOut: number;
}

export interface SessionLike {
  streams: StreamLike[];
}

export interface StatusLike {
  relayState: { state: string; error?: string };
  sessions: SessionLike[];
}

export interface StatusSummary {
  online: boolean;
  sessions: number;
  streams: number;
  bytesIn: number;
  bytesOut: number;
}

export function summarizeStatus(s: StatusLike | null | undefined): StatusSummary {
  const out: StatusSummary = { online: s?.relayState.state === "online", sessions: 0, streams: 0, bytesIn: 0, bytesOut: 0 };
  for (const sess of s?.sessions ?? []) {
    out.sessions += 1;
    for (const st of sess.streams) {
      out.streams += 1;
      out.bytesIn += st.bytesIn;
      out.bytesOut += st.bytesOut;
    }
  }
  return out;
}

/** i18n key suffix of the relay state (`ng.relay.<key>`). */
export function relayStateKey(state: string | undefined): "online" | "connecting" | "offline" | "idle" {
  return state === "online" || state === "connecting" || state === "offline" ? state : "idle";
}

/** i18n key suffix of an auth kind (`ng.auth.<key>`). */
export function authKey(auth: string): "device" | "oneTime" | "permanent" | "unknown" {
  switch (auth) {
    case "device":
      return "device";
    case "one_time":
    case "oneTime":
      return "oneTime";
    case "permanent":
      return "permanent";
    default:
      return "unknown";
  }
}

export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}

/** "3 分钟前" / "3 min ago"; `ms` is Unix milliseconds (0: never). */
export function formatAgo(ms: number, now: number, en: boolean): string {
  if (!ms) return "—";
  const s = Math.max(0, Math.floor((now - ms) / 1000));
  if (s < 60) return en ? `${s} s ago` : `${s} 秒前`;
  if (s < 3600) return en ? `${Math.floor(s / 60)} min ago` : `${Math.floor(s / 60)} 分钟前`;
  if (s < 86400) return en ? `${Math.floor(s / 3600)} h ago` : `${Math.floor(s / 3600)} 小时前`;
  return en ? `${Math.floor(s / 86400)} d ago` : `${Math.floor(s / 86400)} 天前`;
}

/** Elapsed time since `ms`: `42s`, `5m 03s`, `2h 05m`. */
export function formatSince(ms: number, now: number): string {
  const s = Math.max(0, Math.floor((now - ms) / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(s / 3600)}h ${String(Math.floor((s % 3600) / 60)).padStart(2, "0")}m`;
}

/** Why a new permanent password cannot be used (`ng.pw.<key>`), or null. */
export function passwordProblem(pw: string, confirm: string): "short" | "mismatch" | null {
  if ([...pw].length < PERMANENT_MIN_LEN) return "short";
  if (pw !== confirm) return "mismatch";
  return null;
}

export interface AuditRow {
  time: string;
  type: string;
  device: string;
  auth: string;
  stream: string;
  target: string;
  result: string;
  ok: boolean;
  bytesIn: number;
  bytesOut: number;
}

/** One line of `node_audit.log`, or null when it is not one. */
export function parseAuditLine(line: string): AuditRow | null {
  let v: unknown;
  try {
    v = JSON.parse(line);
  } catch {
    return null;
  }
  if (!v || typeof v !== "object") return null;
  const o = v as Record<string, unknown>;
  const str = (k: string) => (typeof o[k] === "string" ? (o[k] as string) : "");
  const num = (k: string) => (typeof o[k] === "number" ? (o[k] as number) : 0);
  if (!str("type")) return null;
  const result = str("result");
  return {
    time: str("time"),
    type: str("type"),
    device: str("device"),
    auth: str("auth"),
    stream: str("stream"),
    target: str("target"),
    result,
    ok: result === "ok" && str("type") !== "handshake_failed",
    bytesIn: num("bytesIn"),
    bytesOut: num("bytesOut"),
  };
}

/** `2026-12-03T10:20:30.123Z` -> local `12-03 18:20:30`. */
export function shortTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const p = (n: number) => String(n).padStart(2, "0");
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

/** Shows a one-time password in two halves for reading aloud: `k7m 2xq`. */
export function spacedCode(code: string): string {
  return code.length === 6 ? `${code.slice(0, 3)} ${code.slice(3)}` : code;
}
