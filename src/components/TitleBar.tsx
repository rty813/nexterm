import React, { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Copy, Minus, Pin, Square, X } from "lucide-react";
import { isTauriRuntime } from "../services/backend";
import { isTitlebarDrag, titlebarHit } from "../utils/titlebarDrag";

/** When the user last started dragging the window by our title bar (for docking). */
let titleDragAt = 0;
export const titleDragStartedRecently = (ms = 3000) => Date.now() - titleDragAt < ms;

/**
 * Follow a press on a button or input of the title bar until the button is released: `onDrag`
 * runs once if the pointer moves far enough, and the press then has no other effect (no click,
 * focus and selection as before). Returns a function that stops following.
 */
function followPress(down: PointerEvent, onDrag: () => void): () => void {
  const focused = document.activeElement;
  const input = (down.target as Element).closest("input");
  const selection = input && ([input.selectionStart, input.selectionEnd, input.selectionDirection ?? undefined] as const);
  let dragging = false;

  const undoPress = () => {
    if (input && selection && selection[0] !== null) input.setSelectionRange(...selection);
    const active = document.activeElement;
    if (active === focused || !(active instanceof HTMLElement)) return;
    if (focused instanceof HTMLElement && focused !== document.body && focused.isConnected) focused.focus({ preventScroll: true });
    else active.blur();
  };
  const onMove = (e: PointerEvent) => {
    // Released where we could not see it: outside the window, or while Windows moved it.
    if (e.buttons !== 1) return stop();
    if (dragging || !isTitlebarDrag({ x: down.clientX, y: down.clientY }, { x: e.clientX, y: e.clientY })) return;
    dragging = true;
    undoPress();
    onDrag();
  };
  const onUp = () => {
    if (!dragging) return stop();
    // The click, if there is one, follows in the same task.
    window.setTimeout(stop);
  };
  const onClick = (e: MouseEvent) => {
    // detail 0: the keyboard or a script, not this press.
    if (!dragging || e.detail === 0) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    stop();
  };
  // Starting the move can blur the page while a click may still follow: once dragging, the next
  // pointer event ends it instead.
  const onBlur = () => {
    if (!dragging) stop();
  };
  // Text left selected in the input would start a native drag of that text.
  const onDragStart = (e: DragEvent) => e.preventDefault();

  const stop = () => {
    window.removeEventListener("pointermove", onMove, true);
    window.removeEventListener("pointerup", onUp, true);
    window.removeEventListener("pointercancel", stop, true);
    window.removeEventListener("pointerdown", stop, true);
    window.removeEventListener("click", onClick, true);
    window.removeEventListener("dragstart", onDragStart, true);
    window.removeEventListener("blur", onBlur);
  };
  window.addEventListener("pointermove", onMove, true);
  window.addEventListener("pointerup", onUp, true);
  window.addEventListener("pointercancel", stop, true);
  window.addEventListener("pointerdown", stop, true);
  window.addEventListener("click", onClick, true);
  window.addEventListener("dragstart", onDragStart, true);
  window.addEventListener("blur", onBlur);
  return stop;
}

/**
 * Our own window title bar (the native frame is off): drag to move (also from its buttons and
 * inputs, see utils/titlebarDrag.ts), double-click to maximize, and pin (always on top) / minimize / maximize / close buttons. `children`
 * (the toolbar) sit in it.
 */
export const TitleBar: React.FC<{
  title: string;
  children?: React.ReactNode;
  status?: React.ReactNode;
  /** Always on top (settings.alwaysOnTop); the pin button shows when onTogglePin is given. */
  pinned?: boolean;
  onTogglePin?: () => void;
}> = ({ title, children, status, pinned = false, onTogglePin }) => {
  const { t } = useTranslation();
  const [maximized, setMaximized] = useState(false);
  const desktop = isTauriRuntime();

  useEffect(() => {
    if (!desktop) return;
    let un: (() => void) | undefined;
    void import("@tauri-apps/api/window").then(async ({ getCurrentWindow }) => {
      const win = getCurrentWindow();
      setMaximized(await win.isMaximized());
      un = await win.onResized(() => void win.isMaximized().then(setMaximized));
    });
    return () => un?.();
  }, [desktop]);

  const withWindow = (fn: (w: import("@tauri-apps/api/window").Window) => Promise<unknown>) => {
    if (!desktop) return;
    void import("@tauri-apps/api/window").then(({ getCurrentWindow }) => fn(getCurrentWindow()).catch(() => undefined));
  };

  /**
   * Maximize / restore without losing the terminal's keyboard focus: clicking a button
   * moves DOM focus to it, and the native resize can leave WebView2 without keyboard
   * focus. Remember what had focus, then give native + DOM focus back.
   */
  const toggleMaximize = () => {
    const active = document.activeElement;
    const prev = active instanceof HTMLElement && active !== document.body ? active : null;
    withWindow(async (w) => {
      await w.toggleMaximize();
      await w.setFocus().catch(() => undefined);
      const refocus = () => {
        if (prev?.isConnected) prev.focus({ preventScroll: true });
      };
      refocus();
      // The resize settles a frame or two later and can take focus away again.
      requestAnimationFrame(() => requestAnimationFrame(refocus));
      setTimeout(refocus, 150);
    });
  };

  const startDragging = () => {
    titleDragAt = Date.now();
    withWindow((w) => w.startDragging());
  };

  const stopPress = useRef<() => void>();
  useEffect(() => () => stopPress.current?.(), []);

  /** null: the event came through a React portal, from outside the bar. */
  const hitOf = (e: React.MouseEvent) =>
    e.currentTarget.contains(e.target as Node) ? titlebarHit(e.target as Element, document.activeElement) : null;

  // Buttons and inputs. Not mousedown: a disabled button does not get one.
  const onPointerDown = (e: React.PointerEvent) => {
    if (!desktop || e.button !== 0 || e.pointerType !== "mouse" || hitOf(e) !== "press") return;
    stopPress.current?.();
    stopPress.current = followPress(e.nativeEvent, startDragging);
  };

  const onMouseDown = (e: React.MouseEvent) => {
    if (e.button !== 0) return;
    const hit = hitOf(e);
    // Window control buttons: keep DOM focus where it is (in the terminal).
    if (hit === "controls") e.preventDefault();
    if (hit !== "blank") return;
    e.preventDefault();
    if (e.detail === 2) {
      toggleMaximize();
      return;
    }
    startDragging();
  };

  return (
    <div className="app-titlebar" onPointerDown={onPointerDown} onMouseDown={onMouseDown} onContextMenu={(e) => e.preventDefault()}>
      <div className="titlebar-logo">&gt;_</div>
      <div className="titlebar-content">{children ?? <span className="titlebar-title">{title}</span>}</div>
      {status}
      {desktop && (
        <div className="titlebar-controls">
          {onTogglePin && (
            <button
              type="button"
              className={`titlebar-btn titlebar-pin ${pinned ? "active" : ""}`}
              title={pinned ? t("titlebar.unpin") : t("titlebar.pin")}
              aria-pressed={pinned}
              onClick={onTogglePin}
            >
              <Pin size={13} fill={pinned ? "currentColor" : "none"} style={pinned ? undefined : { transform: "rotate(45deg)" }} />
            </button>
          )}
          <button type="button" className="titlebar-btn" title={t("titlebar.minimize")} onClick={() => withWindow((w) => w.minimize())}>
            <Minus size={14} />
          </button>
          <button
            type="button"
            className="titlebar-btn"
            title={maximized ? t("titlebar.restore") : t("titlebar.maximize")}
            onClick={toggleMaximize}
          >
            {maximized ? <Copy size={12} style={{ transform: "scaleX(-1)" }} /> : <Square size={12} />}
          </button>
          <button type="button" className="titlebar-btn titlebar-close" title={t("titlebar.close")} onClick={() => withWindow((w) => w.close())}>
            <X size={15} />
          </button>
        </div>
      )}
    </div>
  );
};
