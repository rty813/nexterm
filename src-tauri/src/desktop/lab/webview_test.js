// The page is embedded by webview_test.rs. No network, app scripts or desktop input.
(() => {
  const { invoke, transformCallback, unregisterCallback } = window.__TAURI_INTERNALS__;
  const webview = window.chrome.webview;
  const canvas = document.querySelector("canvas");
  const ctx = canvas.getContext("2d", { alpha: false });
  const slots = new Map(), pending = new Map();
  const arrivals = [], draws = [], putMs = [], surfaces = [];
  let started, lastSeq = 0, coalesced = 0, raf = null;
  let raw = 0, shared = 0, posted = 0, retired = 0;
  let next = 0, end = null, finished = false, channelId;
  const require = (ok, message) => { if (!ok) throw new Error(message); };
  function report(data) {
    if (finished) return;
    finished = true;
    void invoke("lab_report", { data });
  }
  const fail = err => report({ error: String(err?.message || err) });
  window.addEventListener("error", event => fail(event.error ?? event.message));
  window.addEventListener("unhandledrejection", event => fail(event.reason));

  function release(id) {
    const buffer = slots.get(id);
    if (!buffer) return;
    slots.delete(id);
    webview.releaseBuffer(buffer);
    retired++;
  }
  webview.addEventListener("sharedbufferreceived", event => {
    const meta = event.additionalData;
    require(meta.kind === "nexterm-desktop" && meta.channelId === channelId, "unexpected buffer owner");
    const id = meta.bufferId;
    require(!slots.has(id), "duplicate buffer");
    slots.set(id, event.getBuffer());
    posted++;
    // A resize can retire a slot between the native post and this callback.
    invoke("lab_buffer_ready", { bufferId: id }).then(ok => { if (!ok) release(id); }).catch(fail);
  });

  function deliver(message) {
    const now = performance.now();
    const header = new DataView(message);
    const type = header.getUint8(0);
    if (type === 1) {
      canvas.width = header.getUint16(1, true);
      canvas.height = header.getUint16(3, true);
      surfaces.push([canvas.width, canvas.height]);
      return;
    }
    if (type === 7) return release(header.getUint32(1, true));
    if (type >= 3 && type <= 5) return;
    require(type === 2 || type === 6, "unknown channel message");
    const seq = header.getUint32(1, true);
    require(seq === lastSeq + 1, "missing or reordered frame " + seq + " after " + lastSeq);
    lastSeq = seq;
    const buffer = type === 6 ? slots.get(header.getUint32(5, true)) : message;
    require(buffer, "frame references an unregistered slot");
    const data = new DataView(buffer);
    require(data.getUint8(0) === 2 && data.getUint32(1, true) === seq, "stale slot content");
    if (type === 6) shared++;
    else raw++;
    started ??= now;
    arrivals.push(now - started);
    const count = data.getUint16(5, true);
    require(count > 0 && count <= 24, "invalid rectangle count");
    let offset = 7;
    const begin = performance.now();
    for (let i = 0; i < count; i++) {
      const x = data.getUint16(offset, true), y = data.getUint16(offset + 2, true);
      const w = data.getUint16(offset + 4, true), h = data.getUint16(offset + 6, true);
      require(w && h && x + w <= canvas.width && y + h <= canvas.height, "rectangle outside canvas");
      offset += 8;
      const rgba = new Uint8ClampedArray(buffer, offset, w * h * 4);
      ctx.putImageData(new ImageData(rgba, w, h), x, y);
      offset += rgba.byteLength;
    }
    putMs.push(performance.now() - begin);
    if (raf === null) {
      raf = requestAnimationFrame(() => { raf = null; draws.push(performance.now() - started); });
    } else coalesced++;
    // Never access a mapped slot again after its cumulative ACK.
    invoke("lab_ack", { seq }).catch(fail);
  }

  function summarize() {
    try {
      // Read pixels just once, after timing, to avoid changing GPU readback behavior.
      const pixels = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
      const nonBlack = pixels.some((v, i) => (i & 3) !== 3 && v !== 0);
      report({
        raw, shared, posted, retired, liveSlots: slots.size, nonBlack,
        coalesced, pendingDraw: raf !== null, lastSeq, surfaces,
        canvas: [canvas.width, canvas.height], viewport: [innerWidth, innerHeight],
        scale: devicePixelRatio, visibility: document.visibilityState,
        arrivals, draws, putMs,
      });
    } catch (err) { fail(err); }
  }
  // Match @tauri-apps/api Channel: fetch for a large message can complete
  // after a later inline resize, retirement, mapped frame or end marker.
  channelId = transformCallback(event => {
    if (finished) return;
    try {
      const index = event.index;
      require(index >= next && !pending.has(index), "duplicate channel index");
      if ("end" in event) end = index;
      else pending.set(index, event.message);
      while (pending.has(next)) {
        const message = pending.get(next);
        pending.delete(next++);
        deliver(message);
      }
      if (next === end) {
        unregisterCallback(channelId);
        if (raf === null) summarize();
        else {
          const timer = setTimeout(summarize, 500);
          requestAnimationFrame(() => { clearTimeout(timer); summarize(); });
        }
      }
    } catch (err) { fail(err); }
  });
  invoke("lab_open", { channel: "__CHANNEL__:" + channelId }).catch(fail);
})();
