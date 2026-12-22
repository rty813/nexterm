import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { GripHorizontal, KeyRound, EyeOff, Maximize2, Minimize2, MonitorPause, MousePointer2, Pin, PinOff, RotateCw, Unplug } from "lucide-react";
import { backend, type DesktopInput, type DesktopStats, type McpDesktopPointer, type NodeDesktopPointer } from "../services/backend";
import { isWaitingForOwner, nodeStore, useNodeStore } from "../services/nodes";
import { isNodeAuthRequired, nodeLabel, stripNodeErrorCode } from "../utils/nodes";
import { desktopConnectionSession, isNodeDesktop, nodeInputReady } from "../utils/nodeDesktop";
import { initialWindowMode, supportsDynamicResize, type WindowMode } from "../utils/desktopModes";
import { DesktopActions, DesktopViewMenu, DesktopVolume } from "./DesktopActions";
import { DesktopStream, useDesktopOverlay } from "./DesktopStream";
import { CanvasRate, parsePlayback, preference } from "../utils/desktopMetrics";
import "../styles/desktop.css";
import { monitorPreferenceKey, nodeDesktopSourceSize, storedMonitor } from "../utils/nodeMonitors";
import { NodeMonitorControl, useNodeMonitors } from "./NodeMonitorControl";
import { DEFAULT_DESKTOP, type DesktopConfig, type TerminalLeafNode } from "../types/domain";
import {
  clampToolbarX,
  currentDesktopChannel,
  followPointer,
  fromRemote,
  imageBox,
  localInputAllowed,
  missingDesktopCredentials,
  NodeInputSequence,
  nodePointerAt,
  paintDesktopRects,
  parseFrame,
  parseToolbarX,
  requestedSize,
  toRemote,
  wheelUnits,
  type Box,
} from "../utils/desktopView";
import { AiControlBanner } from "./AiControlBanner";
import { RdpDriveControl } from "./RdpDriveControl";
import type { PaneApi, PaneExtras, ReconnectCredentials } from "./TerminalPane";

interface DesktopPaneProps {
  leaf: TerminalLeafNode;
  visible: boolean;
  isActive: boolean;
  fullscreen: boolean;
  windowFullscreen: boolean;
  onFullscreenPane: (paneId: string | null) => void;
  extras: PaneExtras;
  onActivate: (paneId: string) => void;
  onReconnectPane: (paneId: string, creds?: ReconnectCredentials, rdpQuality?: DesktopConfig["quality"]) => void;
}

const noop = () => {};

/** Toolbar position and pin state, shared by all desktop panes on this computer. */
const TOOLBAR_X_KEY = "nexterm.desktop.toolbarX";
const TOOLBAR_PINNED_KEY = "nexterm.desktop.toolbarPinned";

/** Cursor image as a CSS `cursor` value (browsers ignore cursors over 128 px). */
function cursorCss(rgba: Uint8ClampedArray<ArrayBuffer>, width: number, height: number, hotX: number, hotY: number): string {
  if (width > 128 || height > 128) return "default";
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d");
  if (!ctx) return "default";
  ctx.putImageData(new ImageData(rgba, width, height), 0, 0);
  return `url(${canvas.toDataURL("image/png")}) ${hotX} ${hotY}, default`;
}

/** Keep frequent hardware-pointer updates out of the main pane's render loop. */
function NodePointer({ paneId, viewOnly, shown, box, remote, onPause }: {
  paneId: string;
  viewOnly: boolean;
  shown: boolean;
  box: Box;
  remote: { w: number; h: number };
  onPause: (pointer: NodeDesktopPointer) => boolean;
}) {
  const { t } = useTranslation();
  const [pointer, setPointer] = useState<NodeDesktopPointer | null>(null);
  useEffect(() => {
    let active = true;
    const un = backend.onNodeDesktopPointer((next) => {
      if (!active || next.instanceId !== paneId) return;
      if (onPause(next)) setPointer(next);
    });
    return () => { active = false; void un.then((f) => f()); };
  }, [paneId, onPause]);
  if (!shown || !pointer) return null;
  const at = nodePointerAt(pointer, viewOnly, box, remote.w, remote.h);
  const seconds = Math.ceil(Math.max(0, pointer.remainingMs) / 1000);
  return (
    <>
      {at && (
        <div className="desktop-node-pointer" aria-hidden style={{ left: box.x, top: box.y, width: box.w, height: box.h }}>
          <MousePointer2 size={22} strokeWidth={1.6} style={{
            left: at.left - box.x, top: at.top - box.y,
            transform: `scale(${at.left + 20 > box.x + box.w ? -1 : 1}, ${at.top + 20 > box.y + box.h ? -1 : 1})`,
          }} />
        </div>
      )}
      {!viewOnly && pointer.paused && (
        <div className="desktop-node-pause">
          <div role="status">
            <MousePointer2 size={15} aria-hidden />
            <span>{t(seconds ? "nodes.desktop.interrupted" : "nodes.desktop.resuming")}</span>
            {seconds > 0 && <span aria-hidden>{t("nodes.desktop.idleDelay", { seconds })}</span>}
          </div>
        </div>
      )}
    </>
  );
}

/**
 * An RDP / VNC pane: the backend runs the protocol (`src-tauri/src/desktop/`) and sends the
 * changed parts of the remote screen; this draws them on a canvas the size of the remote
 * desktop (scaled by CSS) and returns keyboard and mouse input.
 */
export const DesktopPane: React.FC<DesktopPaneProps> = ({
  leaf, visible, isActive, fullscreen, windowFullscreen, onFullscreenPane, extras, onActivate, onReconnectPane,
}) => {
  const { t } = useTranslation();
  const paneId = leaf.paneId;
  // Pane settings edit the next connection. Keep the active target, permissions and
  // credentials together until the next attempt (keyed by reconnectCount).
  const [session] = useState(() => desktopConnectionSession(leaf.session));
  const shared = isNodeDesktop(session);
  const desktop = { ...DEFAULT_DESKTOP, ...session.desktop };
  const isVnc = session.protocol === "vnc";
  const kind = shared ? "node" : isVnc ? "vnc" : "rdp";
  const [stats, setStats] = useState<DesktopStats | null>(null);
  const channel = useRef<number>();
  const display = useDesktopOverlay();
  const [canvasRate] = useState(() => new CanvasRate());
  const [message, setMessage] = useState<{ text: string } | null>(null);
  const notice = useCallback((text: string) => setMessage({ text }), []);
  useEffect(() => {
    if (!message) return;
    const timeout = window.setTimeout(() => setMessage(null), 3500);
    return () => window.clearTimeout(timeout);
  }, [message]);
  useEffect(() => {
    let active = true;
    const un = backend.onDesktopStats((stats) => {
      if (active && currentDesktopChannel(channel.current, stats) && stats.instanceId === paneId && (stats.protocol ?? "node") === kind) setStats(stats);
    });
    return () => { active = false; void un.then((f) => f()); };
  }, [kind, paneId]);
  const [sequence] = useState(() => new NodeInputSequence());
  const [pause, setPause] = useState(sequence.pauseKind);
  const paused = pause !== null;
  const suspended = pause === "desktop";
  const inputIssue = useRef<NodeDesktopPointer["inputIssue"]>();
  const [granted, setGranted] = useState(false);
  const onPause = useCallback((next: NodeDesktopPointer) => {
    if (!currentDesktopChannel(channel.current, next)) return false;
    // Close the input gate before React has a chance to paint the banner. Only
    // an explicit resume from the node, never a UI countdown, opens it again.
    const previous = sequence.pauseKind;
    if (!sequence.pause(next.paused, next.epoch, next.inputStamp, next.mediaEpoch, next.suspended)) return false;
    if (previous !== sequence.pauseKind) setPause(sequence.pauseKind);
    setGranted(Boolean(sequence.stamp));
    const issue = sequence.stamp ? next.inputIssue : undefined;
    if (issue && issue !== inputIssue.current) {
      notice(t(issue === "higherPrivilege" ? "nodes.desktop.higherPrivilege" : "nodes.desktop.rejectedInput"));
    }
    inputIssue.current = issue;
    return true;
  }, [sequence, notice, t]);
  const viewOnly = (shared || isVnc) && (desktop.viewOnly || Boolean(leaf.session.desktop?.viewOnly));
  // A control request may be downgraded. Receiving the grant or a resize alone
  // must never capture local Windows shortcuts or send input into a blank canvas.
  const [painted, setPainted] = useState(false);
  const [connectError, setConnectError] = useState("");
  const hasPixels = useRef(false);
  // An MCP agent holding the pane: the user's keyboard and mouse wait until it is paused or
  // taken back (the backend drops them too, and freezes the remote desktop size).
  const aiControl = extras.aiControls[paneId];
  const aiHeld = aiControl?.mode === "active";
  const switchingMonitor = useCallback((waiting: boolean) => {
    // Close synchronously even before React commits. A confirmation may be
    // delivered before the switch command's own promise resolves.
    sequence.switchMonitor(waiting);
  }, [sequence]);
  const monitorKey = shared ? monitorPreferenceKey(session) : null;
  const monitors = useNodeMonitors(
    paneId, shared && leaf.status === "connected" && !connectError, aiHeld || suspended, switchingMonitor, monitorKey, channel,
  );
  const switching = monitors.pending !== null;
  const inputAllowed = localInputAllowed(aiControl?.mode, viewOnly) &&
    (!shared || (visible && granted && !connectError && !switching && nodeInputReady(leaf.status === "connected", stats?.viewOnly, painted, paused)));
  const maySend = useRef(false);
  useLayoutEffect(() => {
    maySend.current = inputAllowed;
    return () => {
      maySend.current = false;
      // A tab may become hidden before its DOM blur can release held keys.
      if (shared) {
        sequence.reset();
        if (inputAllowed && hasPixels.current && !sequence.paused) backend.desktopInput(paneId, [{ type: "releaseAll" }], sequence.stamp);
      }
    };
  }, [inputAllowed, shared, paneId, sequence]);
  /** The agent's mouse (remote pixels), shown while it holds the pane; `seq` restarts the click ripple. */
  const [aiPointer, setAiPointer] = useState<(McpDesktopPointer & { seq: number }) | null>(null);
  const hasAiControl = Boolean(aiControl);
  useEffect(() => {
    if (!hasAiControl) {
      setAiPointer(null);
      return;
    }
    let seq = 0;
    const un = backend.onMcpDesktopPointer((p) => {
      if (p.instanceId === paneId) setAiPointer({ ...p, seq: ++seq });
    });
    return () => void un.then((f) => f());
  }, [paneId, hasAiControl]);
  // A new connection or desktop size: the old position means nothing.
  useEffect(() => setAiPointer(null), [leaf.reconnectCount]);

  const containerRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [remote, setRemote] = useState<{ w: number; h: number }>({ w: 0, h: 0 });
  const [view, setView] = useState(() => ({ w: 0, h: 0, dpr: window.devicePixelRatio || 1 }));
  const dynamic = supportsDynamicResize(kind, viewOnly, stats?.protocol === "vnc" && stats.dynamicResize === true);
  const [mode, setMode] = useState<WindowMode>(() => initialWindowMode(kind, desktop));
  const scale = kind === "rdp" ? "dynamic" : mode === "dynamic" && !dynamic ? "fit" : mode;
  useEffect(() => {
    // A VNC refusal, a legacy layout or a multi-screen layout ends follow
    // mode. A later capability change must not silently opt the user back in.
    if (mode !== scale) setMode(scale);
  }, [mode, scale]);
  const [cursor, setCursor] = useState("default");
  const [focused, setFocused] = useState(false);

  // ---- credentials: NLA signs in before the session exists, so ask before connecting.
  const isRdp = session.protocol === "rdp";
  const [authOpen, setAuthOpen] = useState(() => missingDesktopCredentials(session) !== null);
  /** Only the user name is missing: the password comes from a saved credential. */
  const asksPassword = !(session.credentialId && !session.username.trim());
  const [userInput, setUserInput] = useState(session.username);
  const [passwordInput, setPasswordInput] = useState("");
  const [remember, setRemember] = useState(true);
  const submitAuth = (e: React.FormEvent) => {
    e.preventDefault();
    if (!userInput.trim() || (asksPassword && isRdp && desktop.nla && !passwordInput)) return;
    setAuthOpen(false);
    setPasswordInput("");
    onReconnectPane(paneId, { username: userInput.trim(), password: asksPassword ? passwordInput : undefined, remember });
  };

  const dpr = view.dpr;
  const nativeSource = shared && scale === "actual"
    ? nodeDesktopSourceSize(monitors.layout, monitors.pending ?? undefined)
    : null;
  const box = imageBox(view.w, view.h, nativeSource?.width ?? remote.w, nativeSource?.height ?? remote.h, scale, dpr);

  // Move the picture and remote pointers together, without re-rendering the
  // toolbar or introducing a frame of latency on each mouse move.
  const pan = useCallback((x: number, y: number) => {
    const pane = containerRef.current;
    if (!pane) return { x: 0, y: 0 };
    const offset = scale === "actual" ? followPointer(view.w, view.h, box, x, y, dpr) : { x: 0, y: 0 };
    pane.style.setProperty("--desk-pan-x", offset.x + "px");
    pane.style.setProperty("--desk-pan-y", offset.y + "px");
    return offset;
  }, [scale, view.w, view.h, box.w, box.h, dpr]);

  useLayoutEffect(() => { pan(view.w / 2, view.h / 2); }, [pan, view.w, view.h, remote]);

  // ---- frames from the backend
  const onFrame = useCallback(
    (buf: ArrayBuffer) => {
      const frame = parseFrame(buf);
      const canvas = canvasRef.current;
      if (!frame || !canvas) return;
      switch (frame.kind) {
        case "resize":
          if (shared) {
            // Close the synchronous gate before React commits the resize.
            if (!sequence.resize(frame.mediaEpoch)) return;
            setGranted(Boolean(sequence.stamp));
            setPause(sequence.pauseKind);
            if (frame.mediaEpoch !== undefined) setCursor("default");
            if (maySend.current && hasPixels.current && !sequence.paused) backend.desktopInput(paneId, [{ type: "releaseAll" }], sequence.stamp);
          }
          setPainted(false);
          canvasRate.reset();
          hasPixels.current = false;
          canvas.width = frame.width;
          canvas.height = frame.height;
          setRemote({ w: frame.width, h: frame.height });
          setAiPointer(null);
          break;
        case "batch": {
          const ctx = canvas.getContext("2d", { alpha: false });
          const drew = ctx && (!shared || sequence.canPaint) && paintDesktopRects(frame.rects, canvas.width, canvas.height, (r) => {
            const pixels = new Uint8ClampedArray(buf, r.offset, r.w * r.h * 4);
            ctx.putImageData(new ImageData(pixels, r.w, r.h), r.x, r.y);
          });
          if (drew) canvasRate.drawn();
          if (drew && !hasPixels.current) {
            hasPixels.current = true;
            setPainted(true);
          }
          // A discarded pre-lock batch also needs an ACK to release its flow-control slot.
          if (channel.current !== undefined) backend.desktopAck(paneId, channel.current, frame.seq);
          break;
        }
        case "cursor":
          setCursor(cursorCss(new Uint8ClampedArray(buf, frame.offset, frame.width * frame.height * 4), frame.width, frame.height, frame.hotX, frame.hotY));
          break;
        case "cursorHidden":
          setCursor("none");
          break;
        case "cursorDefault":
          setCursor("default");
          break;
      }
    },
    [paneId, shared, sequence, canvasRate]
  );

  const { nodes, status } = useNodeStore();
  const error = connectError || leaf.statusMessage;
  const needsNodeLogin = Boolean(session.node && (connectError || leaf.status === "error") && isNodeAuthRequired(error));
  // A node login is separate from the target RDP server's login.
  const asked = useRef(false);
  useEffect(() => {
    if (!needsNodeLogin || !session.node || asked.current) return;
    asked.current = true;
    nodeStore.requestAuth(session.node, paneId, () => onReconnectPane(paneId), error);
  }, [needsNodeLogin, session.node, paneId, onReconnectPane, error]);

  const audioKey = "nexterm.desktop.playback." + JSON.stringify([kind, session.node, session.host, session.port,
    session.group === "Quick Connect" ? null : session.id]);

  // ---- connect (again on every reconnect)
  useEffect(() => {
    if (authOpen) {
      // Reconfiguring a shared desktop as a normal RDP login can leave the old
      // stream alive behind this prompt, as desktopConnect hasn't run yet.
      if (leaf.reconnectCount) void backend.desktopDisconnect(paneId).catch(() => undefined);
      return;
    }
    const el = containerRef.current;
    const w = el?.clientWidth || 1280;
    const h = el?.clientHeight || 800;
    const size = requestedSize(w, h, window.devicePixelRatio || 1);
    const frames = new AbortController();
    let current = true;
    setConnectError("");
    // Strict Mode sets the effect up twice on mount. Only the surviving attempt
    // may ask the owner for a new desktop grant.
    queueMicrotask(() => {
      if (!current) return;
      // Restore mute before the first sound packet, even if the toolbar
      // has not mounted or the node has not reported its first stats yet.
      const playback = parsePlayback(preference(audioKey));
      const preferred = monitorKey ? storedMonitor(preference(monitorKey)) : null;
      void backend.desktopConnect(paneId, session, size.width, size.height, size.scale, (buf) => {
        // A closing connection may still deliver a cursor/resize/batch (and stale ACKs).
        if (current) onFrame(buf);
      }, playback.muted ? 0 : playback.level, preferred, (id) => { channel.current = id; }, frames.signal).catch((err) => {
        if (current) {
          setConnectError(String(err));
          // A synchronous validation failure can also precede replacement.
          if (leaf.reconnectCount) void backend.desktopDisconnect(paneId).catch(() => undefined);
        }
      });
    });
    // The app owns the disconnect.
    return () => { current = false; channel.current = undefined; frames.abort(); };
  }, [paneId, session, authOpen, onFrame, leaf.reconnectCount, audioKey, monitorKey]);

  // Always track local geometry, including moving a window between DPI scales.
  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    const measure = () => {
      const w = el.clientWidth;
      const h = el.clientHeight;
      if (!w || !h) return;
      const ratio = window.devicePixelRatio || 1;
      setView((old) => old.w === w && old.h === h && old.dpr === ratio ? old : { w, h, dpr: ratio });
    };
    const media = window.matchMedia(`(resolution: ${dpr}dppx)`);
    media.addEventListener("change", measure);
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    measure();
    return () => {
      media.removeEventListener("change", measure);
      observer.disconnect();
    };
  }, [dpr, visible]);

  const following = useRef(false);
  useLayoutEffect(() => {
    if (shared) return;
    if (scale !== "dynamic") {
      // Revoke a pending request even if the pane was hidden or held.
      if (following.current) backend.desktopResize(paneId, null);
      following.current = false;
    } else if (visible && !connectError && leaf.status === "connected" && view.w && view.h) {
      following.current = true;
      backend.desktopResize(paneId, requestedSize(view.w, view.h, view.dpr, isVnc));
    }
  }, [paneId, shared, isVnc, scale, visible, connectError, leaf.status, view]);

  // ---- input
  const send = useCallback((events: DesktopInput[]) => {
    if (inputAllowed && maySend.current && (!shared || (hasPixels.current && !sequence.blocked && sequence.stamp))) backend.desktopInput(paneId, events, shared ? sequence.stamp : undefined);
  }, [paneId, inputAllowed, shared, sequence]);

  const remotePoint = useCallback((e: { clientX: number; clientY: number }) => {
    const canvas = canvasRef.current;
    if (!canvas) return { x: 0, y: 0 };
    const rect = canvas.getBoundingClientRect();
    return toRemote(e.clientX - rect.left, e.clientY - rect.top, { x: 0, y: 0, w: rect.width, h: rect.height }, canvas.width, canvas.height);
  }, []);

  const onPointerMove = (e: React.PointerEvent) => {
    // Panning is local, including while viewing a read-only desktop.
    if (scale === "actual" && containerRef.current) {
      const rect = containerRef.current.getBoundingClientRect();
      const x = e.clientX - rect.left;
      const y = e.clientY - rect.top;
      const offset = pan(x, y);
      if (!shared || sequence.move(e.buttons)) {
        send([{ type: "move", ...toRemote(x - box.x - offset.x, y - box.y - offset.y, box, remote.w, remote.h) }]);
      }
      return;
    }
    if (shared && !sequence.move(e.buttons)) return;
    send([{ type: "move", ...remotePoint(e) }]);
  };

  const onPointerButton = (down: boolean) => (e: React.PointerEvent) => {
    if (down) {
      containerRef.current?.focus({ preventScroll: true });
      onActivate(paneId);
    }
    if (shared && (!inputAllowed || !maySend.current || !hasPixels.current || !sequence.button(e.button, down))) {
      if (down && !viewOnly && stats?.viewOnly) notice(t("nodes.desktop.viewOnly"));
      e.preventDefault();
      return;
    }
    if (down) {
      // Capture is best-effort (WebView2 can cancel it during a native fullscreen
      // transition); failure must not prevent the actual button event.
      try { e.currentTarget.setPointerCapture(e.pointerId); } catch { /* no active pointer */ }
    }
    const p = remotePoint(e);
    send([{ type: "button", x: p.x, y: p.y, button: e.button, down }]);
    e.preventDefault();
  };

  // Wheel needs a non-passive listener to stop the page from scrolling.
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const p = remotePoint(e);
      const dy = wheelUnits(e.deltaY, e.deltaMode);
      const dx = -wheelUnits(e.deltaX, e.deltaMode);
      if (dx || dy) send([{ type: "wheel", x: p.x, y: p.y, dx, dy }]);
    };
    canvas.addEventListener("wheel", onWheel, { passive: false });
    return () => canvas.removeEventListener("wheel", onWheel);
  }, [send, remotePoint]);

  const acceptsKeys = visible && isActive && inputAllowed && !authOpen && leaf.status === "connected";
  const onKey = (down: boolean) => (e: React.KeyboardEvent) => {
    // Toolbar buttons and credential fields keep their local keyboard semantics.
    if (e.target !== e.currentTarget) return;
    if (shared && sequence.blocked) {
      e.preventDefault();
      e.stopPropagation();
      return;
    }
    if (!acceptsKeys) return;
    // A local input method is composing: its result is typed on the remote side through
    // the remote's own input method instead.
    if (down && (e.nativeEvent.isComposing || e.key === "Process")) return;
    e.preventDefault();
    e.stopPropagation();
    if (shared && (!maySend.current || !hasPixels.current || !sequence.key(e.code || e.key, down, e.repeat))) return;
    send([{ type: "key", code: e.code, key: e.key, down }]);
  };

  const offerLocalClipboard = useCallback(() => {
    if (isVnc && desktop.clipboard && !viewOnly) {
      void backend.readClipboard().then((text) => text && send([{ type: "clipboard", text }]));
    }
  }, [isVnc, desktop.clipboard, viewOnly, send]);

  const onFocus = (e: React.FocusEvent) => {
    if (e.target !== e.currentTarget) return;
    setFocused(true);
    offerLocalClipboard();
  };

  // Re-offer the local clipboard when switching back to the app window while this VNC pane is
  // already active (DOM focus may already sit on containerRef, so `onFocus` would not re-fire).
  useEffect(() => {
    if (!isVnc || !desktop.clipboard || viewOnly || !visible || !isActive || leaf.status !== "connected") return;
    offerLocalClipboard();
    const onWinFocus = () => offerLocalClipboard();
    window.addEventListener("focus", onWinFocus);
    return () => window.removeEventListener("focus", onWinFocus);
  }, [isVnc, desktop.clipboard, viewOnly, visible, isActive, leaf.status, offerLocalClipboard]);

  const releaseInput = useCallback(() => {
    if (shared) sequence.reset();
    send([{ type: "releaseAll" }]);
  }, [send, shared, sequence]);

  useEffect(() => {
    if (!shared || !focused || !inputAllowed) return;
    window.addEventListener("blur", releaseInput);
    return () => window.removeEventListener("blur", releaseInput);
  }, [shared, focused, inputAllowed, releaseInput]);

  const onBlur = (e: React.FocusEvent) => {
    if (e.target !== e.currentTarget) return;
    setFocused(false);
    releaseInput();
  };

  // Windows key combinations (Win+X, Alt+Tab, ...) never reach the page: while the pane has
  // focus the backend takes them with a keyboard hook and sends them to the session.
  const captureKeys =
    focused &&
    acceptsKeys &&
    (desktop.windowsKeys === "remote" || (desktop.windowsKeys === "fullscreen" && windowFullscreen));
  useEffect(() => {
    if (!captureKeys) return;
    backend.desktopCaptureKeys(paneId, true);
    return () => backend.desktopCaptureKeys(paneId, false);
  }, [captureKeys, paneId, leaf.reconnectCount]);

  // VNC server clipboard -> local clipboard.
  useEffect(() => {
    if (!isVnc || !desktop.clipboard) return;
    const un = backend.onDesktopClipboard((p) => {
      if (p.instanceId === paneId) void backend.writeClipboard(p.text);
    });
    return () => void un.then((f) => f());
  }, [paneId, isVnc, desktop.clipboard]);

  // Focus follows the active pane, like terminals.
  useEffect(() => {
    if (isActive && visible && !authOpen) containerRef.current?.focus({ preventScroll: true });
  }, [isActive, visible, authOpen]);

  // The app's pane commands (focus, paste, sync input) reach this pane too.
  useEffect(() => {
    const typeText = (text: string) => send([{ type: "text", text }]);
    const api: PaneApi = {
      copy: noop,
      paste: () => {
        if (!inputAllowed || sequence.blocked) return;
        const generation = sequence.generation;
        void backend.readClipboard().then((text) => {
          if (text && sequence.generation === generation) typeText(text);
        });
      },
      selectAll: noop,
      clear: noop,
      find: noop,
      focus: () => containerRef.current?.focus(),
      toggleTimestamps: noop,
      reset: noop,
      clearScrollback: noop,
      saveToFile: noop,
      pasteText: typeText,
      foldAll: noop,
      unfoldAll: noop,
      sendText: typeText,
      onekey: () => undefined,
    };
    extras.registerTerminal(paneId, api);
    return () => extras.registerTerminal(paneId, null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [paneId, send, inputAllowed, sequence]);

  // ---- toolbar: collapsed to a small tab on the top edge (hover expands it, a click pins it),
  // and it can be dragged sideways off whatever it covers on the remote screen.
  const [barX, setBarX] = useState(() => parseToolbarX(localStorage.getItem(TOOLBAR_X_KEY)));
  const [barPinned, setBarPinned] = useState(() => localStorage.getItem(TOOLBAR_PINNED_KEY) === "1");
  const [barDragging, setBarDragging] = useState(false);
  const barDrag = useRef<{ startX: number; startFrac: number; moved: boolean } | null>(null);
  /** The click that ends a drag is not a pin toggle. */
  const barDragged = useRef(false);

  const setPinned = (pinned: boolean) => {
    setBarPinned(pinned);
    localStorage.setItem(TOOLBAR_PINNED_KEY, pinned ? "1" : "0");
  };

  const onHandleDown = (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    barDrag.current = { startX: e.clientX, startFrac: barX, moved: false };
    barDragged.current = false;
  };
  const onHandleMove = (e: React.PointerEvent) => {
    const d = barDrag.current;
    const width = containerRef.current?.clientWidth;
    if (!d || !width) return;
    const dx = e.clientX - d.startX;
    if (!d.moved && Math.abs(dx) < 4) return;
    if (!d.moved) setBarDragging(true);
    d.moved = true;
    setBarX(clampToolbarX(d.startFrac + dx / width));
  };
  const onHandleUp = () => {
    const d = barDrag.current;
    barDrag.current = null;
    if (!d?.moved) return;
    barDragged.current = true;
    setBarDragging(false);
    localStorage.setItem(TOOLBAR_X_KEY, String(barX));
  };
  const onHandleClick = () => {
    if (barDragged.current) {
      barDragged.current = false;
      return;
    }
    setPinned(!barPinned);
  };

  const toggleFullscreen = () => {
    onActivate(paneId);
    onFullscreenPane(fullscreen ? null : paneId);
    containerRef.current?.focus({ preventScroll: true });
  };

  const failed = Boolean(connectError) || leaf.status === "disconnected" || leaf.status === "error";
  const waitingForPicture = shared && !painted && leaf.status === "connected";
  const connecting = !failed && !authOpen && !suspended && (waitingForPicture || (leaf.status === "connecting" && remote.w === 0));
  const waiting = session.node && isWaitingForOwner(status[session.node]);
  const sharedTarget = shared && session.node ? nodeLabel(session.node, nodes) : "";
  const live = leaf.status === "connected" && !failed;
  const available = live && !suspended;
  const nodeStats = shared && stats && !("sentKbps" in stats) ? stats : null;
  const privacy = nodeStats?.privacy === true;
  const canListen = !isVnc && desktop.audio === "local" && (!shared || nodeStats?.audio === true);

  return (
    <div
      ref={containerRef}
      className={`desktop-pane ${scale === "actual" ? "desktop-actual" : ""} ${aiHeld ? "pane-ai-held" : ""}`}
      tabIndex={0}
      data-desktop-input={acceptsKeys ? "" : undefined}
      data-desktop-paused={!failed && (suspended || ((paused || switching) && !viewOnly && !stats?.viewOnly)) ? "" : undefined}
      onKeyDown={onKey(true)}
      onKeyUp={onKey(false)}
      onFocus={onFocus}
      onBlur={onBlur}
      onMouseDown={() => onActivate(paneId)}
      onContextMenu={(e) => e.preventDefault()}
    >
      <canvas
        ref={canvasRef}
        className="desktop-canvas"
        width={0}
        height={0}
        style={{
          left: box.x,
          top: box.y,
          width: box.w || undefined,
          height: box.h || undefined,
          cursor: !inputAllowed ? "default" : cursor,
          visibility: remote.w && (!shared || (painted && available)) ? "visible" : "hidden",
        }}
        onPointerMove={onPointerMove}
        onPointerDown={onPointerButton(true)}
        onPointerUp={onPointerButton(false)}
        onPointerCancel={releaseInput}
        onLostPointerCapture={(e) => { if (e.buttons) releaseInput(); }}
      />

      {shared && (
        <NodePointer paneId={paneId} shown={visible && painted && !switching && available} onPause={onPause}
          viewOnly={viewOnly || stats?.viewOnly === true} box={box} remote={remote} />
      )}
      {shared && visible && available && (switching || monitors.error) && (
        <div className="desktop-node-pause desktop-monitor-status">
          <div role={monitors.error ? "alert" : "status"}>
            {monitors.error || t("nodes.desktop.switchMonitor")}
          </div>
        </div>
      )}

      {live && <DesktopStream {...display} canvasRate={canvasRate} visible={visible && painted && !switching && !suspended} stats={stats} remote={remote} />}
      {available && privacy && (
        <div className="desk-privacy" role="status"><EyeOff size={13} />{t("nodes.desktop.privacy")}</div>
      )}
      {available && message && <div className="desk-notice" role="status">{message.text}</div>}
      {live && suspended && (
        <div className="desktop-suspended" role="status">
          <MonitorPause size={32} strokeWidth={1.5} aria-hidden />
          <strong>{t("nodes.desktop.suspended")}</strong>
          <span>{t("nodes.desktop.waitingForDesktop")}</span>
        </div>
      )}

      <div className="desktop-tools-anchor">
        <div
          className={`desktop-toolbar-wrap${barPinned ? " pinned" : ""}${barDragging ? " dragging" : ""}`}
          style={{
            "--bar-x": `${barX * 100}%`,
            "--bar-frac": barX,
            "--bar-space": `max(0px, ${view.h - 56}px - var(--hud-height, 0px))`,
          } as React.CSSProperties}
          onMouseDown={(e) => {
            // Mouse-operated toolbar controls should not silently disarm the Win-key hook.
            // Tabbing to the buttons still gives them normal keyboard focus.
            if (document.activeElement === containerRef.current) e.preventDefault();
            e.stopPropagation();
          }}
        >
          <div className="desktop-toolbar" role="toolbar" aria-label={t("nodes.desktop.controls")}>
            {/* Protocol-specific controls precede the shared toolbar actions. */}
            {kind === "rdp" && available && (
              <RdpDriveControl key={paneId + ":" + leaf.reconnectCount} pane={paneId} extras={extras}
                visible={visible} active={isActive} held={aiHeld} />
            )}
            {shared && available && monitors.layout && monitors.layout.monitors.length > 1 && (
              <NodeMonitorControl layout={monitors.layout} pending={monitors.pending} visible={visible}
                held={aiHeld} select={monitors.select} />
            )}
            {live && (
              <DesktopViewMenu pane={paneId} visible={visible} suspended={suspended} kind={kind} initialQuality={desktop.quality}
                dynamic={dynamic} scale={scale} change={setMode} {...display}
                onRdpReconnect={(quality) => onReconnectPane(paneId, undefined, quality)}
                canReconnect={!aiHeld && !isNodeDesktop(leaf.session) && session.host === leaf.session.host && session.port === leaf.session.port && session.node === leaf.session.node} />
            )}
            {live && canListen && <DesktopVolume pane={paneId} visible={visible} suspended={suspended} storageKey={audioKey} notice={notice} />}
            {available && (
              <DesktopActions pane={paneId} target={sharedTarget || session.label} visible={visible}
                canControl={inputAllowed && painted && (!shared || Boolean(sequence.stamp))}
                shared={shared} actions={nodeStats?.actions === true} privacy={privacy}
                viewOnly={viewOnly || stats?.viewOnly === true} canCapture={painted && !switching}
                sequence={sequence} send={send} canvas={canvasRef} notice={notice} />
            )}
            <button type="button" className="btn-ghost btn-xs" title={fullscreen ? t("desktop.exitFullscreen") : t("desktop.fullscreen")} onClick={toggleFullscreen}>
              {fullscreen ? <Minimize2 size={15} /> : <Maximize2 size={15} />}
            </button>
            {!(live && suspended) && (
              <button type="button" className="btn-ghost btn-xs" title={t("pane.reconnect")} onClick={() => onReconnectPane(paneId)}>
                <RotateCw size={15} />
              </button>
            )}
            {live && (
              <button type="button" className="btn-ghost btn-xs" title={t("menu.disconnect")} aria-label={t("menu.disconnect")}
                disabled={leaf.locked} onClick={() => extras.onDisconnect(paneId)}>
                <Unplug size={15} />
              </button>
            )}
            <button
              type="button"
              className="btn-ghost btn-xs"
              title={barPinned ? t("desktop.unpinToolbar") : t("desktop.pinToolbar")}
              onClick={() => setPinned(!barPinned)}
            >
              {barPinned ? <PinOff size={15} /> : <Pin size={15} />}
            </button>
          </div>
          <button
            type="button"
            className="desktop-toolbar-handle"
            title={t("desktop.toolbarHandle")}
            onPointerDown={onHandleDown}
            onPointerMove={onHandleMove}
            onPointerUp={onHandleUp}
            onPointerCancel={onHandleUp}
            onClick={onHandleClick}
          >
            <GripHorizontal size={12} />
          </button>
        </div>
      </div>

      {aiControl && aiPointer && !paused && !switching && (() => {
        const at = fromRemote(aiPointer.x, aiPointer.y, box, remote.w, remote.h);
        if (!at) return null;
        return (
          <div className="desktop-ai-pointer" style={{ left: at.left, top: at.top }} aria-hidden>
            {aiPointer.click && aiPointer.click !== "drag" && (
              <span key={aiPointer.seq} className={`desktop-ai-ripple ripple-${aiPointer.click}`} />
            )}
            <svg width="16" height="22" viewBox="0 0 16 22">
              <path d="M1 1 L1 17 L5 13 L8 20 L11 19 L8 12 L14 12 Z" />
            </svg>
          </div>
        );
      })()}

      {aiControl && (
        <div className="desktop-ai-banner">
          <AiControlBanner control={aiControl} onControl={(mode) => extras.onAiControl(leaf, mode)} />
        </div>
      )}

      {connecting && !switching && (
        <div className="desktop-status">
          {waitingForPicture ? t("nodes.desktop.waitingForPicture")
            : waiting ? t("nodes.dialog.waitingOwner")
            : shared ? t("nodes.desktop.requesting", { name: sharedTarget })
            : t("desktop.connecting", { target: `${session.host}:${session.port}` })}
        </div>
      )}

      {authOpen && (
        <div className="pane-auth-overlay" onMouseDown={(e) => e.stopPropagation()}>
          <form className="pane-auth-card" onSubmit={submitAuth}>
            <div className="pane-auth-header">
              <KeyRound size={16} />
              <span>
                {t("desktop.authTitle")} — {session.host}
                {session.port && session.port !== 3389 ? `:${session.port}` : ""}
              </span>
            </div>
            <input
              type="text"
              className="text-input"
              autoFocus={!userInput.trim()}
              placeholder={t("desktop.userPlaceholder")}
              value={userInput}
              onChange={(e) => setUserInput(e.target.value)}
              required
            />
            {asksPassword && (
              <input
                type="password"
                className="text-input"
                autoFocus={Boolean(userInput.trim())}
                placeholder={t("desktop.passwordPlaceholder")}
                value={passwordInput}
                onChange={(e) => setPasswordInput(e.target.value)}
                required={desktop.nla}
              />
            )}
            <p className="adv-hint">{t("desktop.authHint")}</p>
            <div className="pane-auth-footer">
              <label className="checkbox-row">
                <input type="checkbox" checked={remember} onChange={(e) => setRemember(e.target.checked)} />
                <span>{t(asksPassword ? "pane.rememberPwd" : "pane.rememberUser")}</span>
              </label>
              <button type="submit" className="btn-primary btn-sm">
                {t("pane.connectNow")}
              </button>
            </div>
          </form>
        </div>
      )}

      {failed && !authOpen && (
        <div className="pane-disconnect-banner">
          <span>
            {leaf.status === "error" || connectError ? t("pane.connFailed") : t("pane.sessionEnded")}
            {error ? `: ${stripNodeErrorCode(error)}` : ""}
          </span>
          <div className="banner-actions">
            {isRdp && !shared && !desktop.standardRdpSecurity && !needsNodeLogin && (
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => {
                  setUserInput(session.username);
                  setAuthOpen(true);
                }}
              >
                {t("desktop.enterCredentials")}
              </button>
            )}
            <button type="button" className="btn-primary btn-xs" onClick={() => onReconnectPane(paneId)}>
              <RotateCw size={12} /> {t("pane.reconnect")}
            </button>
          </div>
        </div>
      )}
    </div>
  );
};
