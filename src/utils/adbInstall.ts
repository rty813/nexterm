/** APK installs of one ADB pane: a queue run one at a time, and the results still shown. */

/** What the backend reports while it installs one APK. */
export type ApkInstallProgress = { stage: "pushing"; sent: number; total: number } | { stage: "installing" };

export type InstallStage = "queued" | "staging" | "pushing" | "installing" | "done" | "failed";

export interface InstallItem {
  id: string;
  name: string;
  /** Position in its batch, from 1. */
  index: number;
  stage: InstallStage;
  /** Bytes of the stage that counts them (staging, pushing). */
  sent: number;
  total: number;
  error?: string;
}

export interface InstallQueue {
  /** Name of the device when the batch started. */
  device: string;
  items: InstallItem[];
  /** Installs of the current batch: all, succeeded, failed (dismissed ones included). */
  count: number;
  done: number;
  failed: number;
  /** Batches finished so far. */
  runs: number;
}

const ORDER: InstallStage[] = ["queued", "staging", "pushing", "installing", "done", "failed"];

export const isFinished = (item: InstallItem) => item.stage === "done" || item.stage === "failed";

export const isIdle = (q: InstallQueue) => q.items.every(isFinished);

/** The install that is running. */
export const runningItem = (q: InstallQueue) => q.items.find((x) => !isFinished(x) && x.stage !== "queued");

/**
 * Add installs. They join the batch that is running; otherwise a new batch starts, which
 * drops earlier successes but keeps failures nobody has dismissed.
 */
export function addInstalls(q: InstallQueue | undefined, device: string, entries: { id: string; name: string }[]): InstallQueue {
  const joins = q && !isIdle(q);
  const base: InstallQueue = joins
    ? q
    : { device, items: q?.items.filter((x) => x.stage === "failed") ?? [], count: 0, done: 0, failed: 0, runs: q?.runs ?? 0 };
  return {
    ...base,
    count: base.count + entries.length,
    items: [
      ...base.items,
      ...entries.map((e, i): InstallItem => ({ ...e, index: base.count + i + 1, stage: "queued", sent: 0, total: 0 })),
    ],
  };
}

/** Move an install on. Late reports never take it back to an earlier stage. */
export function advanceInstall(q: InstallQueue, id: string, to: { stage: "staging" | "pushing" | "installing"; sent?: number; total?: number }): InstallQueue {
  const item = q.items.find((x) => x.id === id);
  if (!item || isFinished(item) || ORDER.indexOf(to.stage) < ORDER.indexOf(item.stage)) return q;
  const next = { ...item, stage: to.stage, sent: to.sent ?? 0, total: to.total ?? 0 };
  return { ...q, items: q.items.map((x) => (x === item ? next : x)) };
}

/** Record a result; `error` makes it a failure. The last one ends the batch. */
export function finishInstall(q: InstallQueue, id: string, error?: string): InstallQueue {
  const item = q.items.find((x) => x.id === id);
  if (!item || isFinished(item)) return q;
  const failed = error !== undefined;
  const next: InstallItem = { ...item, stage: failed ? "failed" : "done", error };
  const out = {
    ...q,
    done: q.done + (failed ? 0 : 1),
    failed: q.failed + (failed ? 1 : 0),
    items: q.items.map((x) => (x === item ? next : x)),
  };
  return isIdle(out) ? { ...out, runs: out.runs + 1 } : out;
}

/** Take a finished install off the card. */
export function dismissInstall(q: InstallQueue, id: string): InstallQueue {
  return { ...q, items: q.items.filter((x) => x.id !== id || !isFinished(x)) };
}

/** Take the successes off the card. */
export function clearDone(q: InstallQueue): InstallQueue {
  return { ...q, items: q.items.filter((x) => x.stage !== "done") };
}

/** Whole percent of a stage that counts bytes, else null (nothing to measure). */
export function installPercent(item: InstallItem): number | null {
  if ((item.stage !== "staging" && item.stage !== "pushing") || item.total <= 0) return null;
  return Math.floor(Math.min(1, Math.max(0, item.sent / item.total)) * 100);
}
