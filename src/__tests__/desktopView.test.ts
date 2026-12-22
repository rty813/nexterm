import { describe, expect, it } from "vitest";
import { DEFAULT_DESKTOP } from "../types/domain";
import { initialWindowMode, rdpSecurityMode, supportsDynamicResize, windowModeSettings, windowModes } from "../utils/desktopModes";
import {
  MSG_BATCH,
  MSG_CURSOR,
  MSG_CURSOR_HIDDEN,
  MSG_RESIZE,
  NodeInputSequence,
  clampToolbarX,
  imageBox,
  fromRemote,
  localInputAllowed,
  missingDesktopCredentials,
  nodePointerAt,
  parseToolbarX,
  parseFrame,
  requestedSize,
  toRemote,
  wheelUnits,
} from "../utils/desktopView";

function bytes(...parts: number[][]): ArrayBuffer {
  return new Uint8Array(parts.flat()).buffer;
}
const u16 = (v: number) => [v & 0xff, v >> 8];
const u32 = (v: number) => [v & 0xff, (v >> 8) & 0xff, (v >> 16) & 0xff, v >>> 24];

describe("desktop frame messages", () => {
  it("parses resize, batches and cursors like desktop/frame.rs encodes them", () => {
    expect(parseFrame(bytes([MSG_RESIZE], u16(1920), u16(1080)))).toEqual({ kind: "resize", width: 1920, height: 1080 });

    const px = [1, 2, 3, 255, 4, 5, 6, 255];
    const batch = parseFrame(bytes([MSG_BATCH], u32(7), u16(2), u16(10), u16(20), u16(2), u16(1), px, u16(0), u16(0), u16(1), u16(1), px.slice(0, 4)));
    expect(batch).toEqual({
      kind: "batch",
      seq: 7,
      rects: [
        { x: 10, y: 20, w: 2, h: 1, offset: 15 },
        { x: 0, y: 0, w: 1, h: 1, offset: 31 },
      ],
    });

    const cursor = parseFrame(bytes([MSG_CURSOR], u16(3), u16(4), u16(1), u16(1), [9, 9, 9, 9]));
    expect(cursor).toEqual({ kind: "cursor", hotX: 3, hotY: 4, width: 1, height: 1, offset: 9 });
    expect(parseFrame(bytes([MSG_CURSOR_HIDDEN]))).toEqual({ kind: "cursorHidden" });
  });

  it("rejects truncated and unknown messages", () => {
    expect(parseFrame(new ArrayBuffer(0))).toBeNull();
    expect(parseFrame(bytes([MSG_RESIZE], u16(5)))).toBeNull();
    // Claims a 2x2 rect but carries one pixel.
    expect(parseFrame(bytes([MSG_BATCH], u32(1), u16(1), u16(0), u16(0), u16(2), u16(2), [0, 0, 0, 0]))).toBeNull();
    expect(parseFrame(bytes([99]))).toBeNull();
  });

  it("reads suspension resets with the same dimensions and an optional little-endian epoch", () => {
    const same = [[MSG_RESIZE], u16(1600), u16(900)];
    expect(parseFrame(bytes(...same, u32(4), u32(1)))).toEqual({
      kind: "resize", width: 1600, height: 900, mediaEpoch: 2 ** 32 + 4,
    });
    expect(parseFrame(bytes(...same, u32(1)))).toBeNull();
    expect(parseFrame(bytes(...same, u32(1), u32(2 ** 21)))).toBeNull();
  });
});

describe("Node desktop suspension", () => {
  it("keeps the previous picture hidden when the resume event beats the image channel", () => {
    const input = new NodeInputSequence();
    expect(input.pause(false, 2, "login/2")).toBe(true);
    expect(input.button(0, true)).toBe(true);
    expect(input.key("Enter", true, false)).toBe(true);
    const before = input.generation;
    expect(input.pause(true, 3, null, 1, true)).toBe(true);
    expect(input.generation).toBeGreaterThan(before);
    expect(input.pauseKind).toBe("desktop");
    expect(input.stamp).toBeUndefined();
    expect(input.canPaint).toBe(false);
    expect(input.pause(false, 4, "login/4", 2, false)).toBe(true);
    expect(input.suspended).toBe(true);
    expect(input.stamp).toBeUndefined();
    expect(input.key("Enter", true, false)).toBe(false);
    expect(input.resize(1)).toBe(true);
    expect(input.resize()).toBe(true);
    expect(input.suspended).toBe(true);
    expect(input.canPaint).toBe(false);
    expect(input.resize(2)).toBe(true);
    expect(input.pauseKind).toBeNull();
    expect(input.stamp).toBe("login/4");
    expect(input.canPaint).toBe(true);
    expect(input.button(0, false)).toBe(false);
    expect(input.key("Enter", true, true)).toBe(false);
    expect(input.key("Enter", false, false)).toBe(false);
    expect(input.move(1)).toBe(false);
  });

  it("paints a fresh frame behind the cover when the pointer channel is delayed", () => {
    const input = new NodeInputSequence();
    input.pause(false, 2, "login/2");
    input.resize(1);
    expect(input.pauseKind).toBe("desktop");
    expect(input.canPaint).toBe(false);
    expect(input.move(0)).toBe(false);
    expect(input.stamp).toBeUndefined();
    expect(input.pause(false, 2, "login/2")).toBe(false);
    input.resize(2);
    expect(input.suspended).toBe(true);
    expect(input.canPaint).toBe(true);
    expect(input.blocked).toBe(true);
    expect(input.pause(true, 3, null, 1, true)).toBe(false);
    // The local user can retain control even after the desktop is visible again.
    expect(input.pause(true, 5, null, 2, false)).toBe(true);
    expect(input.pauseKind).toBe("input");
    expect(input.suspended).toBe(false);
    expect(input.canPaint).toBe(true);
    expect(input.move(0)).toBe(false);
    expect(input.pause(false, 6, "login/6", 2)).toBe(true);
    expect(input.move(0)).toBe(true);
  });

  it("ignores stale notices and image resets across repeated locks, even for viewers", () => {
    const input = new NodeInputSequence();
    expect(input.pause(false, 0)).toBe(true);
    input.resize(1);
    expect(input.pause(true, 1, null, 1, true)).toBe(true);
    expect(input.pause(true, 1, null, 2, false)).toBe(false);
    expect(input.pause(true, 3, null, 3, true)).toBe(true);
    input.resize(2);
    expect(input.canPaint).toBe(false);
    input.resize(3);
    expect(input.resize(2)).toBe(false);
    expect(input.pause(false, 2, null, 2, false)).toBe(false);
    expect(input.pauseKind).toBe("desktop");
    input.resize(4);
    expect(input.pause(false, 4, null, 4, false)).toBe(true);
    expect(input.mediaEpoch).toBe(4);
    expect(input.stamp).toBeUndefined();
    expect(input.pauseKind).toBeNull();
    expect(nodePointerAt({
      instanceId: "pane", epoch: 5, mediaEpoch: 5, suspended: true, paused: true, visible: true,
      width: 64, height: 64, remainingMs: 0, x: 16, y: 16,
    }, true, imageBox(64, 64, 64, 64, "fit"), 64, 64)).toBeNull();
  });

  it("keeps legacy local-priority pauses visible and compatible with ordinary resizes", () => {
    const input = new NodeInputSequence();
    expect(input.pause(true, 1)).toBe(true);
    expect(input.resize()).toBe(true);
    expect(input.pauseKind).toBe("input");
    expect(input.canPaint).toBe(true);
    expect(input.suspended).toBe(false);
    expect(input.pause(false, 2, "login/2")).toBe(true);
    expect(input.pauseKind).toBeNull();
    expect(input.stamp).toBe("login/2");
  });
});

describe("window modes", () => {
  it("always follows the pane on ordinary RDP, including saved fixed-size profiles", () => {
    expect(initialWindowMode("rdp")).toBe("dynamic");
    expect(initialWindowMode("rdp", DEFAULT_DESKTOP)).toBe("dynamic");
    for (const resize of ["fixed", "fit-window"]) {
      for (const scale of ["fit", "actual", "stretch"]) {
        const saved = { resize, scale, width: 1280, height: 720 };
        const mode = initialWindowMode("rdp", saved);
        expect(mode).toBe("dynamic");
        expect(windowModeSettings(mode)).toEqual({ resize: "fit-window", scale: "fit" });
      }
    }
    expect(windowModes("rdp", true)).toEqual([]);
    expect(windowModes("rdp", false)).toEqual([]);
  });

  it("normalizes retired settings and leaves new VNC and Node connections at their own size", () => {
    for (const kind of ["node", "vnc"] as const) {
      expect(initialWindowMode(kind, DEFAULT_DESKTOP)).toBe("fit");
      expect(initialWindowMode(kind, { resize: "fixed", scale: "stretch" })).toBe("fit");
      expect(initialWindowMode(kind, { resize: "fit-window", scale: "stretch" })).toBe("fit");
      for (const scale of ["fit", "actual"] as const) {
        expect(windowModeSettings(scale)).toEqual({ resize: "fixed", scale });
        expect(initialWindowMode(kind, windowModeSettings(scale))).toBe(scale);
      }
    }
  });

  it("only offers a dynamic resolution switch for eligible VNC connections", () => {
    expect(windowModes("vnc", true)).toEqual(["dynamic", "fit", "actual"]);
    expect(windowModes("vnc", false)).toEqual(["fit", "actual"]);
    expect(windowModes("node", false)).toEqual(["fit", "actual"]);
    expect(windowModes("node", true)).toEqual(["fit", "actual"]);
    expect(supportsDynamicResize("rdp", false)).toBe(true);
    expect(supportsDynamicResize("node", false, true)).toBe(false);
    expect(supportsDynamicResize("vnc", false)).toBe(false);
    expect(supportsDynamicResize("vnc", true, true)).toBe(false);
    expect(supportsDynamicResize("vnc", false, true)).toBe(true);
  });
});

describe("desktop geometry", () => {
  it("keeps the picture proportional while resizing and at actual size", () => {
    // 1600x900 pane, 1280x1024 desktop: height limits the scale.
    const fit = imageBox(1600, 900, 1280, 1024, "fit");
    expect(fit.h).toBe(900);
    expect(fit.w).toBeCloseTo(1125);
    expect(fit.x).toBeCloseTo((1600 - 1125) / 2);
    for (const mode of ["dynamic", "fit"] as const) {
      expect(imageBox(800, 600, 1920, 1080, mode)).toEqual({ x: 0, y: 75, w: 800, h: 450 });
      expect(imageBox(800, 600, 800, 600, mode)).toEqual({ x: 0, y: 0, w: 800, h: 600 });
    }
    for (const mode of ["dynamic", "fit", "actual"] as const) {
      for (const [w, h] of [[1920, 1080], [1080, 1920], [5760, 1080], [1600, 900]]) {
        for (const dpr of [1, 1.25, 1.5, 2]) {
          const box = imageBox(1000, 715, w, h, mode, dpr);
          expect(box.w / box.h).toBeCloseTo(w / h, 9);
        }
      }
    }
    // One remote pixel per device pixel at 150 %.
    expect(imageBox(800, 600, 1920, 1080, "actual", 1.5)).toEqual({ x: 0, y: 0, w: 1280, h: 720 });
    expect(imageBox(0, 600, 1920, 1080, "fit").w).toBe(0);
  });

  it("maps pane points to remote pixels and clamps them", () => {
    const box = { x: 0, y: 0, w: 960, h: 540 };
    expect(toRemote(480, 270, box, 1920, 1080)).toEqual({ x: 960, y: 540 });
    expect(toRemote(-5, 9999, box, 1920, 1080)).toEqual({ x: 0, y: 1079 });
  });

  it("converts wheel deltas to notch units (positive = up)", () => {
    expect(wheelUnits(100, 0)).toBe(-120);
    expect(wheelUnits(-100, 0)).toBe(120);
    expect(wheelUnits(3, 1)).toBe(-120);
    expect(wheelUnits(0.2, 0)).toBe(-1);
    expect(wheelUnits(0, 0)).toBe(0);
    expect(wheelUnits(100000, 0)).toBe(-1200);
  });

  it("asks for the pane size in device pixels", () => {
    expect(requestedSize(1000, 600, 1.25)).toEqual({ width: 1250, height: 750, scale: 125 });
    expect(requestedSize(50, 50, 1)).toEqual({ width: 200, height: 200, scale: 100 });
    expect(requestedSize(5120, 2880, 1, true)).toEqual({ width: 3840, height: 2160, scale: 100 });
    expect(requestedSize(5120, 2880, 1)).toEqual({ width: 5120, height: 2880, scale: 100 });
    expect(requestedSize(5120, 2880, 2)).toEqual({ width: 8192, height: 4608, scale: 200 });
  });
});

describe("desktop credentials", () => {
  const rdp = { protocol: "rdp" as const, username: "", password: undefined, desktop: null };
  it("keeps old profiles on TLS and prompts only for effective NLA", () => {
    expect(DEFAULT_DESKTOP.standardRdpSecurity).toBe(false);
    expect(rdpSecurityMode(null)).toBe("nla");
    expect(rdpSecurityMode({ nla: false })).toBe("tls");
    const desktop = { ...DEFAULT_DESKTOP, standardRdpSecurity: true };
    expect(rdpSecurityMode(desktop)).toBe("standard");
    expect(missingDesktopCredentials({ ...rdp, desktop })).toBeNull();
    expect(rdpSecurityMode({ ...desktop, nodeDesktop: true })).toBe("tls");
  });
  it("asks for what NLA needs and nothing else", () => {
    expect(missingDesktopCredentials(rdp)).toEqual({ user: true, password: true });
    expect(missingDesktopCredentials({ ...rdp, username: "alice" })).toEqual({ user: false, password: true });
    expect(missingDesktopCredentials({ ...rdp, username: "alice", password: "pw" })).toBeNull();
    // An empty saved password cannot pass NLA either.
    expect(missingDesktopCredentials({ ...rdp, username: "alice", password: "" })).toEqual({ user: false, password: true });
    expect(missingDesktopCredentials({ ...rdp, username: "alice", credentialHandoff: true })).toBeNull();
  });
  it("leaves the sign-in to the remote computer without NLA, and VNC alone", () => {
    expect(missingDesktopCredentials({ ...rdp, desktop: { ...DEFAULT_DESKTOP, nla: false } })).toBeNull();
    expect(missingDesktopCredentials({ ...rdp, protocol: "vnc" })).toBeNull();
  });
});

describe("desktop toolbar position", () => {
  it("stays on the top edge and defaults to the middle", () => {
    expect(parseToolbarX(null)).toBe(0.5);
    expect(parseToolbarX("")).toBe(0.5);
    expect(parseToolbarX("abc")).toBe(0.5);
    expect(parseToolbarX("0.2")).toBe(0.2);
    expect(parseToolbarX("7")).toBe(1);
    expect(clampToolbarX(-0.3)).toBe(0);
    expect(clampToolbarX(0.75)).toBe(0.75);
  });
});

describe("localInputAllowed", () => {
  it("drops the user's input while an AI agent holds the pane", () => {
    expect(localInputAllowed(undefined, false)).toBe(true);
    expect(localInputAllowed("active", false)).toBe(false);
    expect(localInputAllowed("paused", false)).toBe(true);
    expect(localInputAllowed(undefined, true)).toBe(false);
  });
});

describe("fromRemote", () => {
  it("places a remote pixel in the drawn picture", () => {
    const box = { x: 10, y: 20, w: 640, h: 360 };
    expect(fromRemote(0, 0, box, 1280, 720)).toEqual({ left: 10.25, top: 20.25 });
    expect(fromRemote(1279, 719, box, 1280, 720)).toEqual({ left: 649.75, top: 379.75 });
    expect(fromRemote(5, 5, { x: 0, y: 0, w: 0, h: 0 }, 1280, 720)).toBeNull();
  });

  it("inverts toRemote", () => {
    const box = { x: 0, y: 0, w: 960, h: 540 };
    const p = fromRemote(333, 222, box, 1920, 1080)!;
    expect(toRemote(p.left - box.x, p.top - box.y, box, 1920, 1080)).toEqual({ x: 333, y: 222 });
  });
});
