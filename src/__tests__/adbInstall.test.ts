import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { addInstalls, advanceInstall, clearDone, dismissInstall, finishInstall, installPercent, isIdle, runningItem, type ApkInstallProgress } from "../utils/adbInstall";
import { adb } from "../services/adb";
import { DONE_VISIBLE_MS, adbInstalls, type InstallReport } from "../services/adbInstalls";
import { backend } from "../services/backend";

const two = () => addInstalls(undefined, "Pixel", [{ id: "a", name: "a.apk" }, { id: "b", name: "b.apk" }]);

describe("install queue", () => {
  it("numbers a batch and lets later installs join it", () => {
    const q = addInstalls(advanceInstall(two(), "a", { stage: "staging" }), "Pixel", [{ id: "c", name: "c.apk" }]);
    expect(q.count).toBe(3);
    expect(q.items.map((x) => x.index)).toEqual([1, 2, 3]);
    expect(runningItem(q)?.id).toBe("a");
  });

  it("never goes back a stage", () => {
    let q = advanceInstall(two(), "a", { stage: "installing" });
    expect(advanceInstall(q, "a", { stage: "pushing", sent: 5, total: 10 })).toBe(q);
    q = finishInstall(q, "a");
    expect(advanceInstall(q, "a", { stage: "installing" })).toBe(q);
    expect(finishInstall(q, "a", "late")).toBe(q);
  });

  it("measures only the stages that count bytes", () => {
    const at = (to: Parameters<typeof advanceInstall>[2]) => installPercent(advanceInstall(two(), "a", to).items[0]);
    expect(at({ stage: "pushing", sent: 999, total: 1000 })).toBe(99);
    expect(at({ stage: "pushing", sent: 1000, total: 1000 })).toBe(100);
    expect(at({ stage: "staging", sent: 1, total: 4 })).toBe(25);
    expect(at({ stage: "staging" })).toBeNull();
    expect(at({ stage: "installing" })).toBeNull();
  });

  it("keeps failures until they are dismissed", () => {
    let q = finishInstall(finishInstall(two(), "a", "Failure [X]"), "b");
    expect(isIdle(q)).toBe(true);
    expect([q.done, q.failed, q.runs]).toEqual([1, 1, 1]);
    q = clearDone(q);
    expect(q.items.map((x) => x.id)).toEqual(["a"]);
    q = addInstalls(q, "Pixel", [{ id: "c", name: "c.apk" }]);
    expect([q.count, q.failed, q.items.length]).toEqual([1, 0, 2]);
    expect(dismissInstall(q, "c")).toEqual(q);
    expect(dismissInstall(q, "a").items.map((x) => x.id)).toEqual(["c"]);
  });
});

describe("install service", () => {
  type Call = { pane: string; path: string; progress: (p: ApkInstallProgress) => void; ok: () => void; fail: (e: string) => void };
  let calls: Call[];
  const reports: InstallReport[] = [];
  const add = (pane: string, ...names: string[]) => adbInstalls.add(pane, `dev-${pane}`, names.map((name) => ({ name, path: `C:\\${name}` })), (r) => reports.push(r));
  const stages = (pane: string) => adbInstalls.get(pane)!.items.map((x) => x.stage);
  const flush = () => vi.advanceTimersByTimeAsync(0);

  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal("window", globalThis);
    vi.stubGlobal("document", { hidden: false, addEventListener: vi.fn() });
    calls = [];
    reports.length = 0;
    adbInstalls.setViewed(null);
    vi.spyOn(adb, "install").mockImplementation((pane, path, progress) => new Promise((ok, fail) => calls.push({ pane, path, progress, ok: () => ok("Success"), fail })));
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("runs one install at a time per pane and keeps panes apart", async () => {
    add("p1", "a.apk", "b.apk");
    add("p2", "c.apk");
    add("p1", "d.apk");
    expect(calls.map((c) => c.path)).toEqual(["C:\\a.apk", "C:\\c.apk"]);
    calls[0].progress({ stage: "pushing", sent: 5, total: 10 });
    expect(stages("p1")).toEqual(["pushing", "queued", "queued"]);
    expect(stages("p2")).toEqual(["staging"]);
    calls[0].ok();
    await flush();
    expect(calls[2]).toMatchObject({ pane: "p1", path: "C:\\b.apk" });
    calls[2].fail("Failure [INSTALL_FAILED_TEST_ONLY]");
    await flush();
    calls[3].ok();
    await flush();
    expect(stages("p1")).toEqual(["done", "failed", "done"]);
    expect(reports).toMatchObject([{ device: "dev-p1", done: 2, failed: 1 }]);
    await vi.advanceTimersByTimeAsync(DONE_VISIBLE_MS);
    expect(adbInstalls.get("p1")!.items.map((x) => x.error)).toEqual(["Failure [INSTALL_FAILED_TEST_ONLY]"]);
    calls[1].ok();
    await flush();
  });

  it("stays quiet when the card is on screen", async () => {
    adbInstalls.setViewed("p3");
    add("p3", "a.apk");
    calls[0].ok();
    await flush();
    expect(stages("p3")).toEqual(["done"]);
    expect(reports).toEqual([]);
  });

  it("keeps a success while the window is minimized", async () => {
    vi.stubGlobal("document", { hidden: true, addEventListener: vi.fn() });
    add("p4", "a.apk");
    calls[0].ok();
    await vi.advanceTimersByTimeAsync(DONE_VISIBLE_MS * 3);
    expect(stages("p4")).toEqual(["done"]);
  });

  it("stages a dropped file, installs the copy and removes it", async () => {
    let staged = (_n: number) => {};
    let ready = (_base: string) => {};
    vi.spyOn(backend, "sftpStage").mockImplementation((_t, _r, _f, progress) => new Promise((ok) => ((staged = progress!), (ready = ok))));
    const discard = vi.spyOn(backend, "sftpDiscardStage").mockResolvedValue();
    adbInstalls.add("p5", "Pixel", [{ name: "x.apk", file: { size: 8 } as File }], (r) => reports.push(r));
    staged(4);
    expect(installPercent(adbInstalls.get("p5")!.items[0])).toBe(50);
    ready("C:\\stage");
    await flush();
    expect(calls[0].path).toBe("C:\\stage\\x.apk");
    expect(discard).not.toHaveBeenCalled();
    calls[0].fail("offline");
    await flush();
    expect(discard).toHaveBeenCalledTimes(1);
    expect(discard.mock.calls[0][0][0]).toMatch(/^d[0-9a-f]{32}$/);
    expect(reports[0].last).toMatchObject({ stage: "failed", error: "offline" });
  });
});
