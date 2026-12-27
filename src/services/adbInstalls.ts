import { useSyncExternalStore } from "react";
import { addInstalls, advanceInstall, clearDone, dismissInstall, finishInstall, isIdle, type InstallItem, type InstallQueue } from "../utils/adbInstall";
import { adb } from "./adb";
import { backend } from "./backend";

/**
 * APK installs started from the ADB panel, per pane. They live here and not in the panel:
 * the panel shows one device at a time and can be hidden while installs run. Installs of
 * one pane run one after another; panes do not wait for each other.
 */

/** An APK on this computer (`path`), or the bytes of a dropped one (`file`). */
export interface ApkSource {
  name: string;
  path?: string;
  file?: File;
}

/** A finished batch; `last` is its last result. */
export interface InstallReport {
  device: string;
  done: number;
  failed: number;
  last?: InstallItem;
}

/** How long successes stay on the card. */
export const DONE_VISIBLE_MS = 6000;

const queues = new Map<string, InstallQueue>();
const sources = new Map<string, ApkSource>();
const reporters = new Map<string, (r: InstallReport) => void>();
const running = new Set<string>();
const listeners = new Set<() => void>();
/** The pane whose card is on screen. */
let viewed: string | null = null;

function update(paneId: string, change: (q: InstallQueue) => InstallQueue) {
  const q = queues.get(paneId);
  if (!q) return;
  const next = change(q);
  if (next === q) return;
  queues.set(paneId, next);
  for (const l of listeners) l();
}

/** Drop the successes after a while; a minimized window waits until it is seen again. */
function clearLater(paneId: string, run: number) {
  window.setTimeout(() => {
    const q = queues.get(paneId);
    if (!q || q.runs !== run || !isIdle(q)) return;
    if (document.hidden) document.addEventListener("visibilitychange", () => clearLater(paneId, run), { once: true });
    else update(paneId, clearDone);
  }, DONE_VISIBLE_MS);
}

async function installOne(paneId: string, id: string, source: ApkSource) {
  let token = "";
  try {
    let path = source.path ?? "";
    if (source.file) {
      // The webview gives dropped files' bytes, not paths: copy the APK to a staging folder
      // first (the same one the file browser uses), then install from there.
      const total = source.file.size;
      let sent = 0;
      update(paneId, (q) => advanceInstall(q, id, { stage: "staging", sent, total }));
      token = "d" + crypto.randomUUID().replace(/-/g, "");
      const base = await backend.sftpStage(token, source.name, source.file, (n) => {
        sent += n;
        update(paneId, (q) => advanceInstall(q, id, { stage: "staging", sent, total }));
      });
      path = `${base}\\${source.name}`;
    } else {
      update(paneId, (q) => advanceInstall(q, id, { stage: "staging" }));
    }
    await adb.install(paneId, path, (p) => update(paneId, (q) => advanceInstall(q, id, p)));
    update(paneId, (q) => finishInstall(q, id));
  } catch (e) {
    update(paneId, (q) => finishInstall(q, id, e instanceof Error ? e.message : String(e)));
  } finally {
    if (token) void backend.sftpDiscardStage([token]).catch(() => undefined);
  }
}

async function run(paneId: string) {
  if (running.has(paneId)) return;
  running.add(paneId);
  let lastId = "";
  for (;;) {
    const next = queues.get(paneId)?.items.find((x) => x.stage === "queued");
    if (!next) break;
    const source = sources.get(next.id);
    sources.delete(next.id);
    lastId = next.id;
    await installOne(paneId, next.id, source ?? { name: next.name });
  }
  running.delete(paneId);
  const q = queues.get(paneId);
  if (!q) return;
  if (viewed !== paneId) {
    reporters.get(paneId)?.({ device: q.device, done: q.done, failed: q.failed, last: q.items.find((x) => x.id === lastId) });
  }
  reporters.delete(paneId);
  clearLater(paneId, q.runs);
}

export const adbInstalls = {
  /** Queue APKs for a pane's device. `report` is called at the end if the card is not on screen. */
  add(paneId: string, device: string, apks: ApkSource[], report: (r: InstallReport) => void) {
    if (!apks.length) return;
    const entries = apks.map((a) => ({ id: crypto.randomUUID(), name: a.name }));
    entries.forEach((e, i) => sources.set(e.id, apks[i]));
    reporters.set(paneId, report);
    queues.set(paneId, addInstalls(queues.get(paneId), device, entries));
    for (const l of listeners) l();
    void run(paneId);
  },
  dismiss(paneId: string, id: string) {
    update(paneId, (q) => dismissInstall(q, id));
  },
  setViewed(paneId: string | null) {
    viewed = paneId;
  },
  get: (paneId: string) => queues.get(paneId),
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => void listeners.delete(listener);
  },
};

export function useAdbInstalls(paneId: string): InstallQueue | undefined {
  return useSyncExternalStore(adbInstalls.subscribe, () => queues.get(paneId));
}
