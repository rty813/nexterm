import { useSyncExternalStore } from "react";
import { api, type Snapshot } from "./api";

/** The node state shown by every page: `get_state` once, then the `node-state` event. */
let snap: Snapshot | null = null;
const listeners = new Set<() => void>();
let started = false;

function set(s: Snapshot) {
  snap = s;
  for (const l of listeners) l();
}

function start() {
  if (started) return;
  started = true;
  void api.onState(set).catch(() => undefined);
  void refreshState();
}

export async function refreshState(): Promise<void> {
  try {
    set(await api.getState());
  } catch {
    // No backend (plain browser): nothing to show.
  }
}

export function useSnapshot(): Snapshot | null {
  return useSyncExternalStore(
    (l) => {
      start();
      listeners.add(l);
      return () => void listeners.delete(l);
    },
    () => snap,
  );
}

/** A clock for "x s ago" texts, ticking every second while something listens. */
let now = Date.now();
const clockListeners = new Set<() => void>();
let timer: number | undefined;

export function useNow(): number {
  return useSyncExternalStore(
    (l) => {
      clockListeners.add(l);
      if (timer === undefined) {
        timer = window.setInterval(() => {
          now = Date.now();
          for (const c of clockListeners) c();
        }, 1000);
      }
      return () => {
        clockListeners.delete(l);
        if (!clockListeners.size && timer !== undefined) {
          window.clearInterval(timer);
          timer = undefined;
        }
      };
    },
    () => now,
  );
}

/** Promise-based confirmation shown by `ConfirmHost` in the app root. */
export interface ConfirmRequest {
  text: string;
  danger?: boolean;
  resolve: (ok: boolean) => void;
}

let pending: ConfirmRequest | null = null;
const confirmListeners = new Set<() => void>();

export function confirmAsk(text: string, danger = false): Promise<boolean> {
  return new Promise((resolve) => {
    pending?.resolve(false);
    pending = { text, danger, resolve };
    for (const l of confirmListeners) l();
  });
}

export function useConfirm(): [ConfirmRequest | null, (ok: boolean) => void] {
  const req = useSyncExternalStore(
    (l) => {
      confirmListeners.add(l);
      return () => void confirmListeners.delete(l);
    },
    () => pending,
  );
  const answer = (ok: boolean) => {
    const p = pending;
    pending = null;
    for (const l of confirmListeners) l();
    p?.resolve(ok);
  };
  return [req, answer];
}
