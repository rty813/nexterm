import { useEffect, useRef, useState } from "react";
import { backend } from "../services/backend";
import { clampQuickBarRows } from "../utils/quickCommands";
import { MONITOR_ALERT_DEFAULTS, normalizeMonitorAlerts, type MonitorAlertSettings } from "../utils/monitorAlerts";

export interface UiState {
  sidebarOpen: boolean;
  sidebarWidth: number;
  quickBarOpen: boolean;
  /** Rows of chips the quick bar shows (dragged on its top edge). */
  quickBarRows: number;
  /** Collapsed sidebar sections ("recent", "frequent", ...). */
  sidebarRecentOpen: boolean;
  sidebarFrequentOpen: boolean;
  collapsedSessionPaths: string[];
  /** Side panels left open at exit, reopened on the next start. */
  senderOpen: boolean;
  historyOpen: boolean;
  filesOpen: boolean;
  monitorOpen: boolean;
  /** Width of the server-monitor panel (dragged on its left edge). */
  monitorWidth: number;
  /** Refresh interval of the server-monitor panel in ms; 0 = paused (manual refresh only). */
  monitorIntervalMs: number;
  /** Threshold alerts of the server monitor (title-bar icon colour + one-shot notification). */
  monitorAlerts: MonitorAlertSettings;
  portForwardOpen: boolean;
  tmuxOpen: boolean;
  /** Widths of the other docked panels (dragged on their left edge); missing = the panel's default. */
  panelWidths: Partial<Record<PanelKey, number>>;
}

/** Docked right-hand panels with a draggable width (the server monitor keeps `monitorWidth`). */
export type PanelKey = "sftp" | "sender" | "history" | "forward" | "tmux" | "adb" | "mirror";

export const PANEL_WIDTH_LIMITS: Record<PanelKey, { def: number; min: number; max: number }> = {
  sftp: { def: 400, min: 300, max: 900 },
  sender: { def: 330, min: 260, max: 720 },
  history: { def: 330, min: 260, max: 720 },
  forward: { def: 330, min: 260, max: 720 },
  tmux: { def: 330, min: 260, max: 720 },
  adb: { def: 330, min: 260, max: 720 },
  mirror: { def: 360, min: 240, max: 900 },
};

/** Clamps a panel width into that panel's range; anything unusable falls back to its default. */
export function clampPanelWidth(key: PanelKey, n: unknown): number {
  const { def, min, max } = PANEL_WIDTH_LIMITS[key];
  const width = Number(n);
  if (!Number.isFinite(width) || width <= 0) return def;
  return Math.min(max, Math.max(min, Math.round(width)));
}

/** Keeps the known panels with a usable saved width. */
export function normalizePanelWidths(src: unknown): Partial<Record<PanelKey, number>> {
  const out: Partial<Record<PanelKey, number>> = {};
  if (!src || typeof src !== "object") return out;
  for (const key of Object.keys(PANEL_WIDTH_LIMITS) as PanelKey[]) {
    const v = (src as Record<string, unknown>)[key];
    if (typeof v === "number" && Number.isFinite(v) && v > 0) out[key] = clampPanelWidth(key, v);
  }
  return out;
}

export const MONITOR_WIDTH_MIN = 260;
export const MONITOR_WIDTH_MAX = 640;
export const MONITOR_WIDTH_DEFAULT = 330;

/** Clamps a monitor panel width into the allowed range; anything unusable falls back to 330. */
export function clampMonitorWidth(n: unknown): number {
  const width = Number(n);
  if (!Number.isFinite(width) || width <= 0) return MONITOR_WIDTH_DEFAULT;
  return Math.min(MONITOR_WIDTH_MAX, Math.max(MONITOR_WIDTH_MIN, Math.round(width)));
}

/** Refresh intervals offered by the monitor panel (ms); 0 = paused. */
export const MONITOR_INTERVAL_CHOICES = [1000, 2000, 3000, 5000, 10000, 30000, 0] as const;
export const MONITOR_INTERVAL_DEFAULT = 3000;

/** Snaps a saved refresh interval to an offered choice; anything unusable falls back to 3s. */
export function normalizeMonitorInterval(n: unknown): number {
  const ms = Number(n);
  if (!Number.isFinite(ms)) return MONITOR_INTERVAL_DEFAULT;
  return (MONITOR_INTERVAL_CHOICES as readonly number[]).includes(ms) ? ms : MONITOR_INTERVAL_DEFAULT;
}

export const UI_DEFAULTS: UiState = {
  sidebarOpen: true,
  sidebarWidth: 268,
  quickBarOpen: true,
  quickBarRows: 1,
  sidebarRecentOpen: true,
  sidebarFrequentOpen: true,
  collapsedSessionPaths: [],
  senderOpen: false,
  historyOpen: false,
  filesOpen: false,
  monitorOpen: false,
  monitorWidth: MONITOR_WIDTH_DEFAULT,
  monitorIntervalMs: MONITOR_INTERVAL_DEFAULT,
  monitorAlerts: MONITOR_ALERT_DEFAULTS,
  portForwardOpen: false,
  tmuxOpen: false,
  panelWidths: {},
};

/** Merges saved ui_state.json over the current state, keeping only well-typed values. */
export function mergeUiState(cur: UiState, saved: unknown): UiState {
  if (!saved || typeof saved !== "object") return cur;
  const src = saved as Record<string, unknown>;
  const next = { ...cur };
  for (const key of Object.keys(UI_DEFAULTS) as (keyof UiState)[]) {
    if (typeof UI_DEFAULTS[key] === "boolean" && typeof src[key] === "boolean") {
      (next as Record<string, unknown>)[key] = src[key];
    }
  }
  if (Array.isArray(src.collapsedSessionPaths)) {
    const paths = src.collapsedSessionPaths.filter((p): p is string => typeof p === "string" && !!p.trim());
    next.collapsedSessionPaths = [...new Set(paths)];
  }
  const width = Number(src.sidebarWidth);
  if (Number.isFinite(width) && width > 0) next.sidebarWidth = Math.min(480, Math.max(190, width));
  if (typeof src.quickBarRows === "number") next.quickBarRows = clampQuickBarRows(src.quickBarRows);
  if (src.monitorWidth != null) next.monitorWidth = clampMonitorWidth(src.monitorWidth);
  if (src.monitorIntervalMs != null) next.monitorIntervalMs = normalizeMonitorInterval(src.monitorIntervalMs);
  if (src.monitorAlerts != null) next.monitorAlerts = normalizeMonitorAlerts(src.monitorAlerts);
  if (src.panelWidths != null) next.panelWidths = normalizePanelWidths(src.panelWidths);
  return next;
}

/**
 * Layout chrome the user arranged (sidebar open / width, quick bar, side panels ...), kept in
 * ui_state.json. Only the main window persists it; other windows start from defaults, with the
 * session sidebar closed (a tab dragged out is mostly about the terminal).
 */
export function usePersistentUiState(persist: boolean) {
  const [ui, setUi] = useState<UiState>(() => (persist ? UI_DEFAULTS : { ...UI_DEFAULTS, sidebarOpen: false }));
  const loaded = useRef(!persist);

  useEffect(() => {
    if (!persist) return;
    void backend.loadDataFile<Partial<UiState>>("ui_state").then((saved) => {
      setUi((cur) => mergeUiState(cur, saved));
      loaded.current = true;
    });
  }, [persist]);

  useEffect(() => {
    if (!persist || !loaded.current) return;
    const timer = window.setTimeout(() => void backend.saveDataFile("ui_state", ui), 400);
    return () => window.clearTimeout(timer);
  }, [ui, persist]);

  const set = <K extends keyof UiState>(key: K) => (value: UiState[K] | ((prev: UiState[K]) => UiState[K])) =>
    setUi((cur) => ({
      ...cur,
      [key]: typeof value === "function" ? (value as (p: UiState[K]) => UiState[K])(cur[key]) : value,
    }));

  return {
    ui,
    setSidebarOpen: set("sidebarOpen"),
    setSidebarWidth: set("sidebarWidth"),
    setQuickBarOpen: set("quickBarOpen"),
    setQuickBarRows: set("quickBarRows"),
    setSidebarRecentOpen: set("sidebarRecentOpen"),
    setSidebarFrequentOpen: set("sidebarFrequentOpen"),
    setCollapsedSessionPaths: set("collapsedSessionPaths"),
    setSenderOpen: set("senderOpen"),
    setHistoryOpen: set("historyOpen"),
    setFilesOpen: set("filesOpen"),
    setMonitorOpen: set("monitorOpen"),
    setMonitorWidth: set("monitorWidth"),
    setMonitorIntervalMs: set("monitorIntervalMs"),
    setMonitorAlerts: set("monitorAlerts"),
    setPortForwardOpen: set("portForwardOpen"),
    setTmuxOpen: set("tmuxOpen"),
    setPanelWidth: (key: PanelKey, width: number) =>
      setUi((cur) => ({ ...cur, panelWidths: { ...cur.panelWidths, [key]: clampPanelWidth(key, width) } })),
  };
}
