import { afterEach, describe, expect, it, vi } from "vitest";
import { listenDesktopBuffers } from "../services/desktopBuffers";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

function note(type: number, ...values: number[]) {
  const buf = new ArrayBuffer(1 + values.length * 4);
  const view = new DataView(buf);
  view.setUint8(0, type);
  values.forEach((v, i) => view.setUint32(i * 4 + 1, v, true));
  return buf;
}

function setup() {
  const releaseBuffer = vi.fn();
  const webview = Object.assign(new EventTarget(), { releaseBuffer });
  const browser = Object.assign(new EventTarget(), { chrome: { webview } });
  vi.stubGlobal("window", browser);
  const controller = new AbortController();
  const render = vi.fn<(frame: ArrayBuffer) => void>();
  const channel = { id: 12, onmessage: (buf: ArrayBuffer) => render(buf) };
  invoke.mockResolvedValue(true);
  const close = listenDesktopBuffers("pane", channel, controller.signal);
  expect(close).toBeTypeOf("function");
  function create(id: number, channelId = 12) {
    const buf = new ArrayBuffer(2048);
    new Uint8Array(buf).set([2, 4, 0, 0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 1, 0, 8, 9, 10, 255]);
    webview.dispatchEvent(Object.assign(new Event("sharedbufferreceived"), {
      additionalData: { kind: "nexterm-desktop", channelId, bufferId: id },
      getBuffer: () => buf,
    }));
    return buf;
  }
  return { releaseBuffer, controller, render, channel, create, browser };
}

afterEach(() => {
  vi.unstubAllGlobals();
  invoke.mockReset();
});

describe("WebView2 desktop buffer delivery", () => {
  it("preserves ordinary batches before registration and ignores another pane", () => {
    const { channel, render, create, controller } = setup();
    create(4, 17);
    expect(invoke).not.toHaveBeenCalled();
    const resize = note(1, 4);
    channel.onmessage(resize);
    const pixels = create(5);
    expect(invoke).toHaveBeenCalledWith("desktop_buffer_ready", { instanceId: "pane", channelId: 12, bufferId: 5 });
    expect(render).toHaveBeenCalledExactlyOnceWith(resize);
    channel.onmessage(note(6, 4, 5));
    expect(render.mock.calls[1][0]).toBe(pixels);
    controller.abort();
  });

  it("never accepts stale contents or acknowledges a following delta before an ordered recovery", () => {
    const { channel, render, create, releaseBuffer, controller } = setup();
    const pixels = create(5);
    channel.onmessage(note(6, 10, 5));
    expect(invoke).toHaveBeenLastCalledWith("desktop_buffer_lost", { instanceId: "pane", channelId: 12, bufferId: 5, seq: 10 });
    channel.onmessage(note(2, 11));
    expect(render).not.toHaveBeenCalled();
    channel.onmessage(note(7, 5));
    expect(releaseBuffer).toHaveBeenCalledExactlyOnceWith(pixels);
    const replacement = note(2, 12);
    channel.onmessage(replacement);
    expect(render).toHaveBeenCalledExactlyOnceWith(replacement);
    controller.abort();
  });

  it.each(["abort", "pagehide"])("releases both slots and stops deliveries on %s", (reason) => {
    const { channel, create, render, controller, releaseBuffer, browser } = setup();
    create(8);
    create(9);
    if (reason === "abort") controller.abort();
    else browser.dispatchEvent(new Event("pagehide"));
    controller.abort();
    create(10);
    channel.onmessage(note(6, 4, 8));
    expect(releaseBuffer).toHaveBeenCalledTimes(2);
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(render).not.toHaveBeenCalled();
  });

  it("releases a rejected or late registration and retires no other slot", async () => {
    const { create, releaseBuffer, channel, render, controller } = setup();
    invoke.mockResolvedValueOnce(false);
    const late = create(1);
    const active = create(2);
    await Promise.resolve();
    expect(releaseBuffer).toHaveBeenCalledExactlyOnceWith(late);
    channel.onmessage(note(6, 4, 2));
    expect(render.mock.calls[0][0]).toBe(active);
    controller.abort();
  });

  it("leaves an ordinary channel alone when shared buffers are unavailable", () => {
    vi.stubGlobal("window", {});
    const render = vi.fn();
    const channel = { id: 1, onmessage: render };
    expect(listenDesktopBuffers("pane", channel, new AbortController().signal)).toBeUndefined();
    expect(channel.onmessage).toBe(render);
  });
});
