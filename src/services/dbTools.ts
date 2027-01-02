import { Channel, invoke } from "@tauri-apps/api/core";
import { useSyncExternalStore } from "react";
import type { DbInfo } from "../types/db";
import type { SessionConfig, TerminalLeafNode } from "../types/domain";
import type { Results, ToolProgress, ToolRequest } from "../types/dbTools";

type PaneStatus = TerminalLeafNode["status"];

/** Only connected panes in this workspace window. No session credentials. */
export interface ToolPane {
  id: string;
  sessionId: string;
  label: string;
  summary: string;
  info: DbInfo;
  query: (database: string, schema: string, sql: string) => void;
  refresh: (database: string, schema: string, name: string) => void;
  hasEdits: () => boolean;
}

let panes: ToolPane[] = [];
const listeners = new Set<() => void>();
function subscribe(fn: () => void) {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}
function snapshot() {
  return panes;
}
export function useToolPanes(): ToolPane[] {
  return useSyncExternalStore(subscribe, snapshot);
}

export function registerToolPane(pane: ToolPane): () => void {
  panes = [...panes.filter((p) => p.id !== pane.id), pane];
  listeners.forEach((fn) => fn());
  return () => {
    panes = panes.filter((p) => p !== pane);
    listeners.forEach((fn) => fn());
  };
}

/** Every database pane of this window, connected or not: what a picker shows while one connects. */
export interface ToolPaneState {
  label: string;
  status: PaneStatus;
}
let states: ReadonlyMap<string, ToolPaneState> = new Map();
export function useToolPaneStates(): ReadonlyMap<string, ToolPaneState> {
  return useSyncExternalStore(subscribe, () => states);
}
export function setToolPaneState(id: string, state: ToolPaneState | null): void {
  const next = new Map(states);
  if (state) next.set(id, state);
  else next.delete(id);
  states = next;
  listeners.forEach((fn) => fn());
}

/** Saved sessions for the connection pickers, from the app. */
export interface DbHost {
  sessions: SessionConfig[];
  /** Opens a session in a tab of this window without switching to it (or finds its tab); returns the pane. */
  openInBackground: (session: SessionConfig) => string;
}

export function runDbTool<R extends ToolRequest>(request: R, execId: string, progress: (event: ToolProgress) => void): Promise<Results[R["action"]]> {
  return invoke("db_tools", { request, execId, channel: new Channel<ToolProgress>(progress) });
}
