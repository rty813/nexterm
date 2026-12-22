import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../services/backend";
import {
  monitorDelay, readMonitor, setMonitorInterval, stopMonitor, subscribeServerMonitor,
} from "../services/serverMonitor";
import { processWindow } from "../utils/processWindow";

vi.mock("../services/backend", () => ({
  backend: {
    serverStatsSample: vi.fn(),
    serverStatsStop: vi.fn(async () => undefined),
  },
}));

const sample = "@@cpu\ncpu 1 0 0 1\n@@mem\nMemTotal: 123 kB\nMemAvailable: 55 kB\n@@end\n";
const read = vi.mocked(backend.serverStatsSample);
const stop = vi.mocked(backend.serverStatsStop);
const doc = Object.assign(new EventTarget(), { hidden: false });
const flush = () => vi.advanceTimersByTimeAsync(0);

describe("server monitor lifecycle", () => {
  const releases: (() => void)[] = [];
  function subscribe() {
    const release = subscribeServerMonitor("p", vi.fn());
    releases.push(release);
    return release;
  }

  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal("window", globalThis);
    vi.stubGlobal("document", doc);
    doc.hidden = false;
    read.mockReset().mockResolvedValue(sample);
    stop.mockClear();
    setMonitorInterval(3000);
  });

  afterEach(async () => {
    releases.splice(0).forEach((release) => release());
    await flush();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("shares the overview between panel and alerts, releasing only the last reader", async () => {
    const panel = subscribe();
    const alerts = subscribe();
    await flush();
    expect(read).toHaveBeenCalledTimes(1);
    panel();
    await vi.advanceTimersByTimeAsync(3000);
    expect(read).toHaveBeenCalledTimes(2);
    expect(stop).not.toHaveBeenCalled();
    alerts();
    expect(stop).toHaveBeenCalledWith("p", true);
    await vi.advanceTimersByTimeAsync(9000);
    expect(read).toHaveBeenCalledTimes(2);
  });

  it("orders rapid reopen after the previous in-flight call and skips superseded reads", async () => {
    let finish!: (value: string) => void;
    read.mockImplementationOnce(() => new Promise<string>((resolve) => { finish = resolve; }));
    let close = subscribe();
    await flush();
    for (let i = 0; i < 8; i++) {
      close();
      close = subscribe();
      await flush();
    }
    expect(read).toHaveBeenCalledTimes(1);
    finish(sample);
    await flush();
    expect(read).toHaveBeenCalledTimes(2);
  });

  it("suspends on pause and document hide, then resumes", async () => {
    subscribe();
    await flush();
    setMonitorInterval(0);
    await vi.advanceTimersByTimeAsync(6000);
    expect(read).toHaveBeenCalledTimes(1);
    setMonitorInterval(1000);
    await flush();
    doc.hidden = true;
    doc.dispatchEvent(new Event("visibilitychange"));
    await vi.advanceTimersByTimeAsync(3000);
    expect(stop).toHaveBeenCalledTimes(2);
    expect(read).toHaveBeenCalledTimes(2);
    doc.hidden = false;
    doc.dispatchEvent(new Event("visibilitychange"));
    await flush();
    expect(read).toHaveBeenCalledTimes(3);
  });

  it("completes the first sample if paused mid-read and releases its channel", async () => {
    let finish!: (value: string) => void;
    read.mockImplementationOnce(() => new Promise<string>(resolve => { finish = resolve; }));
    const listener = vi.fn();
    releases.push(subscribeServerMonitor("p", listener));
    await flush();
    setMonitorInterval(0);
    expect(stop).not.toHaveBeenCalled();
    finish(sample);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(listener).toHaveBeenLastCalledWith(expect.objectContaining({ status: "ok" }));
    expect(read).toHaveBeenCalledTimes(1);
    expect(stop).toHaveBeenCalledExactlyOnceWith("p", true);
  });

  it("does not leave the initial paused reading loading after a failure", async () => {
    setMonitorInterval(0);
    read.mockRejectedValueOnce(new Error("timeout"));
    const listener = vi.fn();
    releases.push(subscribeServerMonitor("p", listener));
    await flush();
    expect(listener).toHaveBeenLastCalledWith(expect.objectContaining({ status: "error" }));
    setMonitorInterval(3000);
    await flush();
    expect(listener).toHaveBeenLastCalledWith(expect.objectContaining({ status: "ok" }));
  });

  it("backs off after a stale sample, resets on success and limits repeated failures", async () => {
    subscribe();
    await flush();
    read.mockRejectedValueOnce(new Error("timeout"));
    await vi.advanceTimersByTimeAsync(8999);
    expect(read).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(3001);
    expect(read).toHaveBeenCalledTimes(4);
    expect([1, 2, 3, 4, 5, 6].map(n => monitorDelay(5000, n))).toEqual([10000, 20000, 40000, 60000, 300000, 300000]);
    expect(monitorDelay(0, 5)).toBe(0);
  });

  it("does not start a new detail request until the previous stop finishes", async () => {
    let finish!: () => void;
    stop.mockImplementationOnce(() => new Promise<void>((resolve) => { finish = resolve; }));
    stopMonitor("p", false);
    const load = vi.fn(async () => "value");
    const work = readMonitor("p", false, () => true, load);
    await flush();
    expect(load).not.toHaveBeenCalled();
    finish();
    expect(await work).toBe("value");
  });
});

describe("virtualized process table", () => {
  it("bounds the DOM, accounts for expanded rows and covers both ends", () => {
    for (const top of [0, 39, 4000, 4050, 5123, 199999, 300000]) {
      const { start, end, above, below } = processWindow(5000, top, 600, 40, 100, 900);
      expect(end - start).toBeLessThanOrEqual(29);
      const extra = start <= 100 && 100 < end ? 900 : 0;
      expect(above + below + 40 * (end - start) + extra).toEqual(200900);
      if (top === 4050) expect(extra).toBe(900);
      if (top === 300000) expect(end).toBe(5000);
    }
    expect(processWindow(0, 0, 500, 24, -1, 0)).toEqual({ start: 0, end: 0, above: 0, below: 0 });
  });
});
