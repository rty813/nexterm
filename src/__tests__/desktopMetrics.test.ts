import { describe, expect, it, vi } from "vitest";
import { followPointer, imageBox, toRemote } from "../utils/desktopView";
import { CanvasRate, formatRate, HISTORY_LENGTH, parseOverlay, parsePlayback, playbackLevel, sample, sparkPath } from "../utils/desktopMetrics";
import { desktopPreset } from "../utils/nodeDesktop";
import { DEFAULT_DESKTOP } from "../types/domain";

describe("original-size desktop tracking", () => {
  it("reveals each edge at the edge of the window and clamps a captured drag", () => {
    const b = imageBox(800, 450, 3840, 2160, "actual", 1.5);
    expect(followPointer(800, 450, b, 0, -28, 1.5)).toEqual({ x: 0, y: 0 });
    expect(followPointer(800, 450, b, 799, 449, 1.5)).toEqual({ x: -1760, y: -990 });
    expect(followPointer(800, 450, b, 2200, 960, 1.5)).toEqual({ x: -1760, y: -990 });
  });

  it("centers small axes and does not move them", () => {
    const b = imageBox(760, 800, 1920, 1080, "actual", 2);
    expect(b.y).toBe(130);
    expect(followPointer(760, 800, b, 760, 799, 2)).toEqual({ x: -200, y: 0 });
    expect(followPointer(1, 1, b, NaN, Infinity, 2)).toEqual({ x: 0, y: 0 });
  });

  it("keeps cursor mapping monotonic and aligned to physical pixels at fractional scale", () => {
    for (const dpr of [1, 1.25, 1.5, 2]) {
      const b = imageBox(801, 501, 3840, 2160, "actual", dpr);
      let x = -1;
      for (let i = 0; i <= 800; i++) {
        const v = followPointer(801, 501, b, i, 250, dpr);
        expect(v.x * dpr).toBeCloseTo(Math.round(v.x * dpr));
        const p = toRemote(i - v.x, 250 - v.y, b, 3840, 2160);
        expect(p.x).toBeGreaterThan(x);
        expect(p.x).toBeLessThan(3840);
        x = p.x;
      }
    }
  });
});

describe("playback and quality", () => {
  it("counts only distinct redraw intervals, resets on a new surface and excludes hidden time", () => {
    const pending = new Map<number, () => void>();
    let next = 0;
    vi.stubGlobal("requestAnimationFrame", (draw: () => void) => {
      pending.set(++next, draw);
      return next;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => { pending.delete(id); });
    try {
      const rate = new CanvasRate();
      rate.drawn();
      expect(pending.size).toBe(0);
      rate.track(true, 0);
      for (let i = 0; i < 15; i++) {
        rate.drawn();
        rate.drawn();
        expect(pending.size).toBe(1);
        pending.get(next)!();
        pending.clear();
      }
      expect(rate.read(100)).toBeNull();
      expect(rate.read(1000)).toBe(15);
      expect(rate.read(2000)).toBe(0);
      rate.drawn();
      rate.reset(2200);
      expect(pending.size).toBe(0);
      rate.drawn();
      pending.get(next)!();
      pending.clear();
      expect(rate.read(4200)).toBe(0.5);
      rate.drawn();
      rate.track(false, 4300);
      expect(pending.size).toBe(0);
      expect(rate.read(7200)).toBeNull();
    } finally {
      vi.unstubAllGlobals();
    }
  });
  it("restores the last nonzero level even after dragging to zero", () => {
    const p = playbackLevel(parsePlayback(null), 34);
    expect(playbackLevel(p, 0)).toEqual({ muted: true, level: 34 });
    expect(playbackLevel(p, 114)).toEqual({ muted: false, level: 100 });
    expect(parsePlayback(JSON.stringify({ ...p, muted: true }))).toEqual({ ...p, muted: true });
    expect(parsePlayback('{"level":0,"muted":true}')).toEqual(parsePlayback(null));
  });

  it("only sends presets, with automatic bandwidth and the default frame budget", () => {
    const limits = { maxFps: DEFAULT_DESKTOP.maxFps, bandwidthKbps: 0 };
    for (const quality of ["auto", "speed", "quality", "text"]) {
      expect(desktopPreset(quality)).toEqual({ quality, ...limits });
    }
    for (const quality of ["custom", "unknown", undefined]) {
      expect(desktopPreset(quality)).toEqual({ quality: "auto", ...limits });
    }
  });

  it("keeps display preferences valid and missing telemetry distinct from zero", () => {
    expect(parseOverlay("bad")).toEqual({ mode: "panel", corner: "bottomRight", expanded: false });
    expect(parseOverlay('{"mode":"bar","corner":"n/a","expanded":true}')).toMatchObject({ mode: "bar", corner: "bottomRight", expanded: true });
    const stats = { instanceId: "x", codec: "H.264", fps: 21, kbps: 1052, targetKbps: 900, rttMs: null,
      encodeMs: 2, queuedFrames: 2, viewOnly: false, clipboard: true, audio: true };
    expect(sample(stats).delay).toBeNull();
    expect(sample({ ...stats, rttMs: 0 }).delay).toBe(0);
    expect(formatRate(999)).toBe("999 kbps");
    expect(formatRate(1052)).toBe("1.05 Mbps");
    expect(sample(stats)).not.toHaveProperty("fps");
    const p = { ...sample({ ...stats, rttMs: 19 }), fps: 12 };
    const q = { ...sample(stats), fps: 0 };
    expect(sparkPath([p,q,p], "delay").match(/M/g)).toHaveLength(2);
    expect(sparkPath(new Array(HISTORY_LENGTH + 1).fill(p), "fps")).toEqual(sparkPath(new Array(HISTORY_LENGTH).fill(p), "fps"));
    expect(sparkPath([q], "delay")).toBe("");
  });
});
