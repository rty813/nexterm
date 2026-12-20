// Text selection on touch screens. xterm.js has no touch selection (its rows are
// user-select: none and it only reacts to the mouse), so a long press on the terminal lays a
// plain-text snapshot of the buffer over it, aligned with what was on screen. The browser's own
// selection (handles, magnifier, copy menu) works on that text; the bar adds Copy / Copy all.

const LONG_PRESS_MS = 600;
const MOVE_TOLERANCE = 16;

/**
 * @param {object} o
 * @param {any} o.term xterm.js Terminal
 * @param {HTMLElement} o.wrap scrolling element around the terminal
 * @param {HTMLElement} o.body positioned container the overlay is placed in
 * @param {{copy: string, copyAll: string, done: string, copied: string, failed: string}} o.labels
 */
export function installTouchSelect({ term, wrap, body, labels }) {
  let timer = 0;
  let closeTimer = 0;
  let start = null;
  let overlay = null;
  let lastSelected = "";

  const onSelectionChange = () => {
    const text = selectedText();
    if (text) lastSelected = text;
  };

  // No callout / context menu of the browser on the terminal itself.
  wrap.style.webkitTouchCallout = "none";
  wrap.addEventListener("contextmenu", (ev) => ev.preventDefault());

  const cancel = () => {
    clearTimeout(timer);
    timer = 0;
    start = null;
  };
  wrap.addEventListener(
    "touchstart",
    (ev) => {
      cancel();
      if (ev.touches.length !== 1 || overlay) return;
      const t = ev.touches[0];
      start = { x: t.clientX, y: t.clientY };
      timer = setTimeout(() => {
        const p = start;
        cancel();
        if (p) open(p.x, p.y);
      }, LONG_PRESS_MS);
    },
    { passive: true }
  );
  wrap.addEventListener(
    "touchmove",
    (ev) => {
      if (!start) return;
      const t = ev.touches[0];
      if (ev.touches.length !== 1 || Math.hypot(t.clientX - start.x, t.clientY - start.y) > MOVE_TOLERANCE) cancel();
    },
    { passive: true }
  );
  wrap.addEventListener("touchend", cancel, { passive: true });
  wrap.addEventListener("touchcancel", cancel, { passive: true });
  // While the browser scrolls the wrapper it may stop delivering touchmove (iOS), so the long
  // press timer would fire mid-drag. Any scroll of the wrapper means the finger moved.
  wrap.addEventListener("scroll", cancel, { passive: true });

  // When a program (herdr, tmux, vim...) turns on mouse tracking, xterm.js stops handling touch
  // scrolling, so dragging a finger does nothing. Turn vertical drags into wheel events, which
  // xterm.js then reports to the program like a mouse wheel.
  let lastY = null;
  let carry = 0;
  const tracking = () => term.modes?.mouseTrackingMode && term.modes.mouseTrackingMode !== "none";
  wrap.addEventListener(
    "touchstart",
    (ev) => {
      lastY = ev.touches.length === 1 && tracking() ? ev.touches[0].clientY : null;
      carry = 0;
    },
    { passive: true }
  );
  wrap.addEventListener(
    "touchmove",
    (ev) => {
      if (lastY === null || ev.touches.length !== 1 || overlay) return;
      if (!tracking()) {
        lastY = null;
        return;
      }
      const t = ev.touches[0];
      carry += lastY - t.clientY;
      lastY = t.clientY;
      if (ev.cancelable) ev.preventDefault();
      const cell = cellSize();
      const step = cell ? cell.height : 16;
      const target = term.element?.querySelector(".xterm-screen") || term.element;
      if (!target) return;
      while (Math.abs(carry) >= step) {
        const dir = Math.sign(carry);
        carry -= dir * step;
        target.dispatchEvent(
          new WheelEvent("wheel", {
            bubbles: true,
            cancelable: true,
            clientX: t.clientX,
            clientY: t.clientY,
            deltaY: dir * step,
            deltaMode: 0,
          })
        );
      }
    },
    { passive: false }
  );
  wrap.addEventListener("touchend", () => (lastY = null), { passive: true });
  wrap.addEventListener("touchcancel", () => (lastY = null), { passive: true });

  function cellSize() {
    const cell = term._core?._renderService?.dimensions?.css?.cell;
    return cell?.width ? cell : null;
  }

  function open(x, y) {
    const cell = cellSize();
    if (!cell) return;
    term.blur();
    const fontSize = term.options.fontSize;
    const fontFamily = term.options.fontFamily;
    // The same spacing as xterm's DOM renderer: stretch the font's advance to the cell width.
    const ctx = document.createElement("canvas").getContext("2d");
    ctx.font = `${fontSize}px ${fontFamily}`;
    const spacing = cell.width - ctx.measureText("W").width;

    overlay = document.createElement("div");
    overlay.className = "tsel";
    const scroller = document.createElement("div");
    scroller.className = "tsel-text";
    scroller.style.fontFamily = fontFamily;
    scroller.style.fontSize = `${fontSize}px`;
    scroller.style.letterSpacing = `${spacing}px`;
    scroller.style.lineHeight = `${cell.height}px`;
    const content = document.createElement("div");
    content.className = "tsel-content";
    content.style.minWidth = `${Math.ceil(cell.width * term.cols)}px`;
    const buf = term.buffer.active;
    const frag = document.createDocumentFragment();
    for (let i = 0; i < buf.length; i++) {
      const row = document.createElement("div");
      row.style.height = `${cell.height}px`;
      row.textContent = buf.getLine(i)?.translateToString(true) ?? "";
      frag.append(row);
    }
    content.append(frag);
    scroller.append(content);

    const bar = document.createElement("div");
    bar.className = "tsel-bar";
    const button = (text, cls, onClick) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = cls;
      b.textContent = text;
      // Keep the selection when tapping the bar.
      b.addEventListener("mousedown", (ev) => ev.preventDefault());
      b.addEventListener("click", onClick);
      bar.append(b);
      return b;
    };
    const copyBtn = button(labels.copy, "chip on", () => void copy(selectedText() || lastSelected, copyBtn));
    const allBtn = button(labels.copyAll, "chip", () => void copy(allText(), allBtn));
    button(labels.done, "chip", close);

    overlay.append(scroller, bar);
    body.append(overlay);
    document.addEventListener("selectionchange", onSelectionChange);
    // Same rows and columns in view as the terminal had.
    scroller.scrollTop = buf.viewportY * cell.height + wrap.scrollTop;
    scroller.scrollLeft = wrap.scrollLeft;
    selectWordAt(x, y, content);
    lastSelected = selectedText();
  }

  function selectedText() {
    const sel = window.getSelection();
    if (!sel || sel.isCollapsed || !overlay?.contains(sel.anchorNode)) return "";
    return sel.toString();
  }

  /** The buffer as text, with soft-wrapped rows joined and trailing blank lines dropped. */
  function allText() {
    const buf = term.buffer.active;
    const lines = [];
    for (let i = 0; i < buf.length; i++) {
      const line = buf.getLine(i);
      if (!line) continue;
      const text = line.translateToString(true);
      if (line.isWrapped && lines.length) lines[lines.length - 1] += text;
      else lines.push(text);
    }
    while (lines.length && !lines[lines.length - 1]) lines.pop();
    return lines.join("\n");
  }

  async function copy(text, btn) {
    if (!text) return;
    const ok = await writeClipboard(text);
    btn.textContent = ok ? labels.copied : labels.failed;
    if (ok) {
      clearTimeout(closeTimer);
      closeTimer = setTimeout(close, 600);
    }
  }

  function close() {
    clearTimeout(closeTimer);
    closeTimer = 0;
    lastSelected = "";
    document.removeEventListener("selectionchange", onSelectionChange);
    if (!overlay) return;
    const sel = window.getSelection();
    if (sel && overlay.contains(sel.anchorNode)) sel.removeAllRanges();
    overlay.remove();
    overlay = null;
  }

  return { close, isOpen: () => Boolean(overlay) };
}

/** Selects the run of non-blank characters under the point, like a long press on text does. */
function selectWordAt(x, y, root) {
  let node = null;
  let offset = 0;
  if (document.caretRangeFromPoint) {
    const r = document.caretRangeFromPoint(x, y);
    if (r) [node, offset] = [r.startContainer, r.startOffset];
  } else if (document.caretPositionFromPoint) {
    const p = document.caretPositionFromPoint(x, y);
    if (p) [node, offset] = [p.offsetNode, p.offset];
  }
  if (!node || node.nodeType !== Node.TEXT_NODE || !root.contains(node)) return;
  const text = node.data;
  const blank = (i) => i < 0 || i >= text.length || /\s/.test(text[i]);
  // The caret may sit just after the touched character.
  if (blank(offset) && !blank(offset - 1)) offset--;
  if (blank(offset)) return;
  let a = offset;
  let b = offset + 1;
  while (!blank(a - 1)) a--;
  while (!blank(b)) b++;
  const range = document.createRange();
  range.setStart(node, a);
  range.setEnd(node, b);
  const sel = window.getSelection();
  sel?.removeAllRanges();
  sel?.addRange(range);
}

async function writeClipboard(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // Not a secure context or no permission: the old way, from a temporary textarea.
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.cssText = "position:fixed;top:0;left:0;opacity:0;";
    document.body.append(ta);
    ta.select();
    let ok = false;
    try {
      ok = document.execCommand("copy");
    } catch {
      ok = false;
    }
    ta.remove();
    return ok;
  }
}
