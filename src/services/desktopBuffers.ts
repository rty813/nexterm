import { invoke, type Channel } from "@tauri-apps/api/core";

interface BufferEvent {
  additionalData?: { kind?: string; channelId?: number; bufferId?: number };
  getBuffer(): ArrayBuffer;
}

interface WebView2 {
  addEventListener(type: "sharedbufferreceived", fn: (event: BufferEvent) => void): void;
  removeEventListener(type: "sharedbufferreceived", fn: (event: BufferEvent) => void): void;
  releaseBuffer(buffer: ArrayBuffer): void;
}

/** Keep the Tauri channel as the single source of frame ordering. WebView2
 * only delivers empty, read-only slots here. The producer can fill a slot
 * after registration, and can reuse it only after the normal canvas ACK. */
export function listenDesktopBuffers(
  instanceId: string,
  channel: Pick<Channel<ArrayBuffer>, "id" | "onmessage">,
  signal?: AbortSignal,
): (() => void) | undefined {
  if (!signal || signal.aborted || typeof window === "undefined") return;
  const webview = (window as Window & { chrome?: { webview?: WebView2 } }).chrome?.webview;
  if (!webview || typeof webview.releaseBuffer !== "function") return;
  const channelId = channel.id;
  const deliver = channel.onmessage;
  const slots = new Map<number, ArrayBuffer>();
  let recovering: number | undefined;
  const release = (id: number) => {
    const buf = slots.get(id);
    if (!buf) return;
    slots.delete(id);
    try { webview.releaseBuffer(buf); } catch { /* Renderer already closed. */ }
  };
  const receive = (event: BufferEvent) => {
    const data = event.additionalData;
    if (data?.kind !== "nexterm-desktop" || data.channelId !== channelId) return;
    const bufferId = data.bufferId;
    if (bufferId === undefined || !Number.isInteger(bufferId) || slots.has(bufferId)) return;
    try {
      slots.set(bufferId, event.getBuffer());
    } catch { return; } // The native side keeps sending ordinary batches until ready.
    void invoke<boolean>("desktop_buffer_ready", { instanceId, channelId, bufferId })
      .then((ok) => { if (!ok) release(bufferId); })
      .catch(() => release(bufferId));
  };
  try {
    webview.addEventListener("sharedbufferreceived", receive);
  } catch { return; }
  channel.onmessage = (message) => {
    const type = new Uint8Array(message, 0, Math.min(1, message.byteLength))[0];
    if (type === 7 && message.byteLength === 5) {
      const id = new DataView(message).getUint32(1, true);
      if (recovering === id) recovering = undefined;
      release(id);
      return;
    }
    // An ACK of a later delta would implicitly acknowledge the failed batch.
    // Wait for the ordered retirement before drawing the replacement surface.
    if (type === 1) recovering = undefined;
    if (recovering !== undefined && (type === 2 || type === 6)) return;
    if (type !== 6 || message.byteLength !== 9) return deliver(message);
    const note = new DataView(message);
    const seq = note.getUint32(1, true);
    const bufferId = note.getUint32(5, true);
    const buf = slots.get(bufferId);
    if (buf && buf.byteLength >= 7) {
      const header = new DataView(buf);
      if (header.getUint8(0) === 2 && header.getUint32(1, true) === seq) {
        try { return deliver(buf); } catch { /* Recover through the raw channel. */ }
      }
    }
    // Never acknowledge a lost frame. The host will retire both slots and
    // send a complete current picture over the original transport.
    recovering = bufferId;
    void invoke("desktop_buffer_lost", { instanceId, channelId, bufferId, seq }).catch(() => undefined);
  };
  const close = () => {
    channel.onmessage = () => {};
    signal.removeEventListener("abort", close);
    window.removeEventListener("pagehide", close);
    webview.removeEventListener("sharedbufferreceived", receive);
    for (const id of slots.keys()) release(id);
  };
  signal.addEventListener("abort", close, { once: true });
  window.addEventListener("pagehide", close, { once: true });
  return close;
}
