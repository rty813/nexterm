import type { DesktopStats } from "../services/backend";

export type OverlayMode = "panel" | "bar" | "hidden";
export type OverlayCorner = "topLeft" | "topRight" | "bottomLeft" | "bottomRight";
export interface OverlayPreferences {
  mode: OverlayMode;
  corner: OverlayCorner;
  expanded: boolean;
}

export const corners: OverlayCorner[] = ["topLeft", "topRight", "bottomLeft", "bottomRight"];
export const overlayModes: OverlayMode[] = ["panel", "bar", "hidden"];

export function parseOverlay(raw: string | null): OverlayPreferences {
  const fallback: OverlayPreferences = { mode: "panel", corner: "bottomRight", expanded: false };
  try {
    const value = JSON.parse(raw || "null");
    if (!value) return fallback;
    return {
      mode: overlayModes.includes(value.mode) ? value.mode : fallback.mode,
      corner: corners.includes(value.corner) ? value.corner : fallback.corner,
      expanded: value.expanded === true,
    };
  } catch { return fallback; }
}

export function preference(key: string) {
  try { return localStorage.getItem(key); } catch { return null; }
}

export function remember(key: string, value: string) {
  try { localStorage.setItem(key, value); } catch { /* Private windows can disable storage. */ }
}

export interface RatePoint {
  fps: number;
  kbps: number;
  delay: number | null;
}

export const HISTORY_LENGTH = 48;

/** Count visible canvas changes at the WebView redraw boundary. Several
 * writes in one interval can only yield one displayed picture. ACKs and
 * input readiness never wait for a (possibly throttled) animation frame. */
export class CanvasRate {
  private pending: number | null = null;
  private active = false;
  private count = 0;
  private started = 0;

  track(active: boolean, now = performance.now()) {
    this.active = active;
    this.reset(now);
  }

  reset(now = performance.now()) {
    if (this.pending !== null) cancelAnimationFrame(this.pending);
    this.pending = null;
    this.count = 0;
    this.started = now;
  }

  drawn() {
    if (!this.active || this.pending !== null) return;
    this.pending = requestAnimationFrame(() => {
      this.pending = null;
      this.count++;
    });
  }

  read(now = performance.now()): number | null {
    const elapsed = now - this.started;
    if (!this.active || elapsed < 500) return null;
    const fps = 1000 * this.count / elapsed;
    this.count = 0;
    this.started = now;
    return fps;
  }
}

/** Only CanvasRate supplies the overlay's FPS, including its history graph. */
export function sample(stats: DesktopStats): Pick<RatePoint, "kbps" | "delay"> {
  const delay = "sentKbps" in stats ? stats.updateMs : stats.rttMs;
  return {
    kbps: Number.isFinite(stats.kbps) ? Math.max(0, stats.kbps) : 0,
    delay: delay != null && Number.isFinite(delay) && delay >= 0 ? delay : null,
  };
}

export function formatRate(kbps: number) {
  return kbps >= 1000 ? (kbps / 1000).toFixed(kbps < 10000 ? 2 : 1) + " Mbps" : Math.round(kbps) + " kbps";
}

/** Time advances to the left. A missing sample leaves a gap in the line. */
export function sparkPath(series: RatePoint[], field: keyof RatePoint): string {
  const tail = series.slice(-HISTORY_LENGTH);
  const max = Math.max(1, ...tail.map((s) => s[field] ?? 0));
  let path = "";
  let contiguous = false;
  tail.forEach((point, i) => {
    const n = point[field];
    if (n == null || !Number.isFinite(n)) { contiguous = false; return; }
    const x = 94 - (tail.length - 1 - i) * 2;
    const y = (21 - 19 * n / max).toFixed(1);
    path += (contiguous ? "L" : "M") + x + " " + y;
    if (!contiguous) path += "l0.01 0";
    contiguous = true;
  });
  return path;
}

export interface Playback { level: number; muted: boolean }

export function parsePlayback(raw: string | null): Playback {
  try {
    const x = JSON.parse(raw || "null");
    if (x && Number.isInteger(x.level) && x.level > 0 && x.level <= 100)
      return { level: x.level, muted: x.muted === true };
  } catch { /* Reset invalid saved values. */ }
  return { level: 100, muted: false };
}

export function playbackLevel(prev: Playback, value: number): Playback {
  const level = Math.max(0, Math.min(100, Math.round(value)));
  return level ? { level, muted: false } : { ...prev, muted: true };
}
