import { Channel, invoke } from "@tauri-apps/api/core";
import { useSyncExternalStore } from "react";
import type { DbInfo } from "../types/db";
import type { Results, ToolProgress, ToolRequest } from "../types/dbTools";

/** Only connected panes in this workspace window. No session credentials. */
export interface ToolPane {
  id: string;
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

export function runDbTool<R extends ToolRequest>(request: R, execId: string, progress: (event: ToolProgress) => void): Promise<Results[R["action"]]> {
  return invoke("db_tools", { request, execId, channel: new Channel<ToolProgress>(progress) });
}
