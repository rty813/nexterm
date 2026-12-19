import { describe, expect, it } from "vitest";
import type { NodeDesktopMonitors } from "../services/backend";
import { imageBox, nodePointerAt, NodeInputSequence, toRemote } from "../utils/desktopView";
import { acceptNodeMonitors, canSelectMonitor, monitorPreferenceKey, nodeDesktopSourceSize, preferredMonitor, storedMonitor } from "../utils/nodeMonitors";

const center = { id: 1, primary: true, x: 0, y: 0, width: 1920, height: 1080 };
const triple: NodeDesktopMonitors = {
  instanceId: "desk",
  revision: 20,
  selected: 0,
  monitors: [
    center,
    { ...center, id: 2, primary: false, x: 1920, y: -120 },
    { ...center, id: 3, primary: false, x: -1920 },
  ],
};

describe("Node desktop monitor selection", () => {
  it("uses physical monitor geometry independently of the transmitted canvas size", () => {
    expect(nodeDesktopSourceSize({ ...triple, selected: 2 })).toEqual({ width: 1920, height: 1080 });
    expect(nodeDesktopSourceSize(triple)).toEqual({ width: 5760, height: 1200 });

    const source = nodeDesktopSourceSize({ ...triple, selected: 2 })!;
    const canvas = { width: 1280, height: 720 };
    const box = imageBox(600, 400, source.width, source.height, "actual", 1);
    expect(box).toEqual({ x: 0, y: 0, w: 1920, h: 1080 });
    // The enlarged 1280x720 stream still maps the pane center to the center
    // of the selected physical display.
    expect(toRemote(960, 540, box, canvas.width, canvas.height)).toEqual({ x: 640, y: 360 });
    expect(nodePointerAt({
      instanceId: "desk", epoch: 1, paused: true, remainingMs: 0,
      x: 1279, y: 719, width: canvas.width, height: canvas.height, visible: true,
    }, true, box, canvas.width, canvas.height)).toEqual({ left: 1919.25, top: 1079.25 });
    expect(nodeDesktopSourceSize(triple, 99)).toBeNull();
  });

  it("uses physical order without renumbering displays or mutating the event", () => {
    const layout = acceptNodeMonitors("desk", null, triple)!;
    expect(layout.monitors.map((m) => m.id)).toEqual([3, 1, 2]);
    expect(triple.monitors.map((m) => m.id)).toEqual([1, 2, 3]);
    const vertical = acceptNodeMonitors("desk", layout, {
      ...triple, revision: 21, selected: 17, monitors: [center, { ...center, id: 17, y: -1080, primary: false }],
    })!;
    expect(vertical.monitors.map((m) => m.id)).toEqual([17, 1]);
    expect(vertical.selected).toBe(17);
  });

  it("rejects stale revisions, other panes, unknown displays and invalid coordinates", () => {
    for (const update of [
      { revision: 19 },
      { revision: 20, selected: 3 },
      { revision: 0 },
      { revision: Number.MAX_SAFE_INTEGER + 1 },
      { instanceId: "other" },
      { selected: 5 },
      { monitors: [] },
      { monitors: [center, center] },
      { monitors: [{ ...center, x: NaN }] },
      { monitors: [{ ...center, id: 0 }] },
      { monitors: [{ ...center, width: 0 }] },
    ]) {
      expect(acceptNodeMonitors("desk", triple, { ...triple, revision: 21, ...update })).toBe(triple);
    }
  });

  it("allows a new selection only for a current multi-screen layout", () => {
    expect(canSelectMonitor(null, 20, 2, false)).toBe(false);
    expect(canSelectMonitor(triple, 20, 0, false)).toBe(false);
    expect(canSelectMonitor(triple, 20, 2, false)).toBe(true);
    expect(canSelectMonitor(triple, 19, 2, false)).toBe(false);
    expect(canSelectMonitor(triple, 20, 2, true)).toBe(false);
    expect(canSelectMonitor(triple, 20, 9, false)).toBe(false);
    expect(canSelectMonitor({ ...triple, selected: 3 }, 20, 0, false)).toBe(true);
    const unplugged = acceptNodeMonitors("desk", triple, { ...triple, revision: 21, monitors: [center] });
    expect(unplugged?.monitors).toEqual([center]);
    expect(canSelectMonitor(unplugged, 21, 1, false)).toBe(false);
    expect(acceptNodeMonitors("desk", unplugged, triple)).toBe(unplugged);
  });

  it("remembers quick connects by node and saved profiles independently", () => {
    const a = { node: "127.0.0.1:7590", id: "one", group: "Quick Connect" };
    expect(monitorPreferenceKey(a)).toEqual(monitorPreferenceKey({ ...a, id: "two" }));
    expect(monitorPreferenceKey(a)).not.toEqual(monitorPreferenceKey({ ...a, node: "1234567890" }));
    const saved = { ...a, group: "Lab" };
    expect(monitorPreferenceKey(saved)).not.toEqual(monitorPreferenceKey({ ...saved, id: "two" }));
    expect(monitorPreferenceKey({ id: "local" })).toBeNull();
    expect(storedMonitor("3")).toBe(3);
    expect(storedMonitor("0")).toBe(0);
    expect(storedMonitor("4294967296")).toBeNull();
    expect(storedMonitor("0002")).toBeNull();
    expect(preferredMonitor("3", triple)).toBe(3);
    expect(preferredMonitor("0", triple)).toBe(0);
    expect(preferredMonitor("4", triple)).toBe(1);
    expect(preferredMonitor("2", { ...triple, monitors: [center] })).toBeNull();
    for (const raw of [null, "", "-1", "1.5", "null", "0x10"]) expect(preferredMonitor(raw, triple)).toBeNull();
  });

  it("discards gestures and late paste through same-size switches and overlapping local takeover", () => {
    const input = new NodeInputSequence();
    input.pause(false, 1, "a");
    input.key("ShiftLeft", true, false);
    input.button(0, true);
    const generation = input.generation;
    input.switchMonitor(true);
    expect(input.blocked).toBe(true);
    expect(input.generation).not.toBe(generation);
    expect(input.key("Enter", true, false)).toBe(false);
    expect(input.button(0, true)).toBe(false);
    expect(input.move(0)).toBe(false);
    input.pause(true, 2);
    input.switchMonitor(false);
    expect(input.blocked).toBe(true);
    input.pause(false, 3, "b");
    expect(input.blocked).toBe(false);
    expect(input.key("ShiftLeft", false, false)).toBe(false);
    expect(input.button(0, false)).toBe(false);
    expect(input.move(1)).toBe(false);
    expect(input.stamp).toBe("b");
    input.switchMonitor(true);
    input.pause(true, 4);
    input.pause(false, 5, "c");
    expect(input.blocked).toBe(true);
    input.switchMonitor(false);
    expect(input.blocked).toBe(false);
    expect(input.key("KeyA", true, false)).toBe(true);
  });
});
