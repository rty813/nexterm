import type { NodeDesktopPointer } from "../services/backend";
import { DEFAULT_DESKTOP, type AiControlMode, type SessionConfig } from "../types/domain";
import { isNodeDesktop } from "./nodeDesktop";
import type { WindowMode } from "./desktopModes";

/**
 * Remote desktop pane logic without the DOM: frame messages from the backend
 * (`src-tauri/src/desktop/frame.rs`), where the picture sits in the pane, and pane
 * coordinates to remote desktop pixels.
 */

export const MSG_RESIZE = 1;
export const MSG_BATCH = 2;
export const MSG_CURSOR = 3;
export const MSG_CURSOR_HIDDEN = 4;
export const MSG_CURSOR_DEFAULT = 5;

/** Pane IDs survive reconnects. Only the new frame channel owns this login's
 * pointer epochs, monitor revisions, acknowledgements and stream statistics. */
export function currentDesktopChannel(channel: number | undefined, event: { channelId?: number }): boolean {
  return channel !== undefined && event.channelId === channel;
}

export interface FrameRect {
  x: number;
  y: number;
  w: number;
  h: number;
  /** Byte offset of the rect's RGBA pixels in the message buffer. */
  offset: number;
}

export type DesktopFrame =
  | { kind: "resize"; width: number; height: number; mediaEpoch?: number }
  | { kind: "batch"; seq: number; rects: FrameRect[] }
  | { kind: "cursor"; hotX: number; hotY: number; width: number; height: number; offset: number }
  | { kind: "cursorHidden" }
  | { kind: "cursorDefault" };

/** A resize only clears the canvas. Report paint once some real pixels have
 * actually been drawn inside it. Empty or fully clipped batches do not count. */
export function paintDesktopRects(
  rects: FrameRect[],
  width: number,
  height: number,
  draw: (rect: FrameRect) => void
): boolean {
  let painted = false;
  for (const r of rects) {
    if (!r.w || !r.h || r.x >= width || r.y >= height) continue;
    draw(r);
    painted = true;
  }
  return painted;
}

/** Decode one frame message; null if malformed (never throws on bad input). */
export function parseFrame(buf: ArrayBuffer): DesktopFrame | null {
  const view = new DataView(buf);
  if (view.byteLength < 1) return null;
  const u16 = (at: number) => view.getUint16(at, true);
  switch (view.getUint8(0)) {
    case MSG_RESIZE: {
      if (view.byteLength !== 5 && view.byteLength !== 13) return null;
      const size = { kind: "resize", width: u16(1), height: u16(3) } as const;
      if (view.byteLength === 5) return size;
      // A Node suspension or resumption also resets the surface at unchanged dimensions.
      const mediaEpoch = Number(view.getBigUint64(5, true));
      return Number.isSafeInteger(mediaEpoch) ? { ...size, mediaEpoch } : null;
    }
    case MSG_BATCH: {
      if (view.byteLength < 7) return null;
      const seq = view.getUint32(1, true);
      const count = u16(5);
      const rects: FrameRect[] = [];
      let at = 7;
      for (let i = 0; i < count; i++) {
        if (at + 8 > view.byteLength) return null;
        const rect = { x: u16(at), y: u16(at + 2), w: u16(at + 4), h: u16(at + 6), offset: at + 8 };
        at = rect.offset + rect.w * rect.h * 4;
        if (at > view.byteLength) return null;
        rects.push(rect);
      }
      return { kind: "batch", seq, rects };
    }
    case MSG_CURSOR: {
      if (view.byteLength < 9) return null;
      const cursor = { kind: "cursor" as const, hotX: u16(1), hotY: u16(3), width: u16(5), height: u16(7), offset: 9 };
      if (9 + cursor.width * cursor.height * 4 > view.byteLength) return null;
      return cursor;
    }
    case MSG_CURSOR_HIDDEN:
      return { kind: "cursorHidden" };
    case MSG_CURSOR_DEFAULT:
      return { kind: "cursorDefault" };
    default:
      return null;
  }
}

export interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}

/**
 * Where the source picture is drawn in a `viewW` x `viewH` pane (CSS pixels).
 * For Node desktop Actual size, source dimensions are the selected monitor's
 * physical size even when the transmitted canvas has been downscaled. Pointer
 * input still maps through that canvas. Dynamic mode also fits proportionally
 * while waiting for a new resolution.
 */
export function imageBox(viewW: number, viewH: number, remoteW: number, remoteH: number, mode: WindowMode, dpr = 1): Box {
  if (remoteW <= 0 || remoteH <= 0 || viewW <= 0 || viewH <= 0) return { x: 0, y: 0, w: 0, h: 0 };
  if (mode === "actual") {
    const ratio = dpr > 0 && Number.isFinite(dpr) ? dpr : 1;
    const w = remoteW / ratio;
    const h = remoteH / ratio;
    return { x: Math.max(0, (viewW - w) / 2), y: Math.max(0, (viewH - h) / 2), w, h };
  }
  const scale = Math.min(viewW / remoteW, viewH / remoteH);
  const w = remoteW * scale;
  const h = remoteH * scale;
  return { x: (viewW - w) / 2, y: (viewH - h) / 2, w, h };
}

/** Place the part of the full-size image under the corresponding point in
 * the pane. Work in device pixels to avoid resampling the canvas on HiDPI.
 * A coordinate at the last addressable edge must reveal the last column. */
export function followPointer(viewW: number, viewH: number, box: Box, x: number, y: number, dpr: number) {
  const ratio = dpr > 0 && Number.isFinite(dpr) ? dpr : 1;
  const shift = (view: number, picture: number, at: number) => {
    if (picture <= view || view <= 0 || !Number.isFinite(at)) return 0;
    const progress = Math.min(1, Math.max(0, at / Math.max(1, view - 1)));
    return -Math.round((picture - view) * ratio * progress) / ratio || 0;
  };
  return { x: shift(viewW, box.w, x), y: shift(viewH, box.h, y) };
}

/** A point relative to the drawn picture (CSS pixels) in remote pixels, clamped to the desktop. */
export function toRemote(px: number, py: number, box: Box, remoteW: number, remoteH: number): { x: number; y: number } {
  if (box.w <= 0 || box.h <= 0) return { x: 0, y: 0 };
  const clamp = (v: number, max: number) => Math.min(Math.max(0, Math.floor(v)), Math.max(0, max - 1));
  return { x: clamp((px * remoteW) / box.w, remoteW), y: clamp((py * remoteH) / box.h, remoteH) };
}

/**
 * Wheel delta (WheelEvent) in 1/120 notch units, positive = away from the user, as RDP and
 * the backend expect. Chromium reports 100 px per notch for a mouse wheel.
 */
/** Desktop toolbar position along the pane's top edge, 0 (left) .. 1 (right). */
export function clampToolbarX(x: number): number {
  return Number.isFinite(x) ? Math.min(1, Math.max(0, x)) : 0.5;
}

/** The stored toolbar position; centered when missing or unreadable. */
export function parseToolbarX(raw: string | null | undefined): number {
  return raw ? clampToolbarX(Number(raw)) : 0.5;
}

export function wheelUnits(delta: number, deltaMode: number): number {
  if (!delta) return 0;
  const notches = deltaMode === 1 ? delta / 3 : deltaMode === 2 ? delta : delta / 100;
  const units = Math.round(-notches * 120);
  if (units === 0) return delta > 0 ? -1 : 1;
  return Math.max(-1200, Math.min(1200, units));
}

/** Desktop size to ask for: the pane in device pixels (the backend rounds it further). */
export function requestedSize(cssW: number, cssH: number, dpr: number, vnc = false): { width: number; height: number; scale: number } {
  const ratio = dpr > 0 && Number.isFinite(dpr) ? dpr : 1;
  const w = Math.max(1, Math.round(cssW * ratio));
  const h = Math.max(1, Math.round(cssH * ratio));
  // Respect both protocol limits without independently clipping just one axis.
  // VNC also caps decoded updates at one 4K framebuffer.
  const factor = Math.min(1, 8192 / Math.max(w, h), vnc ? Math.sqrt(8_294_400 / (w * h)) : 1);
  return {
    width: Math.max(200, Math.floor(w * factor)),
    height: Math.max(200, Math.floor(h * factor)),
    scale: Math.min(500, Math.max(100, Math.round(ratio * 100))),
  };
}

/**
 * What an RDP pane must ask for before connecting. With NLA the credentials go to the server
 * before any session (and logon screen) exists, so a missing user name or password can only
 * fail; without NLA the remote computer shows its own sign-in screen instead. null = nothing.
 */
export function missingDesktopCredentials(
  session: Pick<SessionConfig, "protocol" | "username" | "password" | "desktop" | "credentialHandoff" | "credentialId">
): { user: boolean; password: boolean } | null {
  if (session.protocol !== "rdp" || isNodeDesktop(session)) return null;
  if (!{ ...DEFAULT_DESKTOP, ...(session.desktop ?? {}) }.nla) return null;
  const user = !session.username.trim();
  // A plugin hands its password over at connect time (`credentialHandoff`); a saved credential has one.
  const password = !session.password && !session.credentialHandoff && !session.credentialId;
  return user || password ? { user, password } : null;
}

/**
 * Whether the user's keyboard and mouse go to the remote desktop: not in a view-only
 * session, and not while an MCP agent holds the pane (`"active"`; a paused agent gives the
 * input back). The backend drops them as well (`mcp::user_desktop_allowed`).
 */
export function localInputAllowed(aiMode: AiControlMode | undefined, viewOnly: boolean): boolean {
  return !viewOnly && aiMode !== "active";
}

/** A remote pixel's position in the pane (CSS pixels), for the AI agent's pointer. null before the desktop has a size. */
export function fromRemote(x: number, y: number, box: Box, remoteW: number, remoteH: number): { left: number; top: number } | null {
  if (box.w <= 0 || box.h <= 0 || remoteW <= 0 || remoteH <= 0) return null;
  return { left: box.x + ((x + 0.5) * box.w) / remoteW, top: box.y + ((y + 0.5) * box.h) / remoteH };
}

/** Delayed pointer samples from a previous projection must not move this cursor. */
export function nodePointerAt(
  pointer: NodeDesktopPointer | null,
  viewOnly: boolean,
  box: Box,
  remoteW: number,
  remoteH: number
): { left: number; top: number } | null {
  if (!pointer?.visible || pointer.suspended || (!viewOnly && !pointer.paused)) return null;
  const { x, y, width, height } = pointer;
  if (width !== remoteW || height !== remoteH || x == null || y == null ||
      !Number.isInteger(x) || !Number.isInteger(y) || x < 0 || y < 0 || x >= width || y >= height) return null;
  return fromRemote(x, y, box, remoteW, remoteH);
}

/**
 * A press only belongs to the interval in which the user sent it. A held key
 * can keep auto-repeating past a local takeover, and pointer capture can
 * continue delivering drag and release events. Drop those tails on resume.
 */
export class NodeInputSequence {
  private readonly keys = new Set<string>();
  private buttons = 0;
  private epoch = -1;
  private switching = false;
  private controlPaused = false;
  private currentStamp?: string;
  private frameEpoch = 0;
  private pointerEpoch = 0;
  private unavailable = false;
  generation = 0;

  // Pointer state and image batches travel over two different IPC channels.
  // Hide the picture immediately when either side detects a change, and
  // reveal it only when the latest matching surface is ready on both sides.
  get suspended() {
    return this.unavailable || this.frameEpoch !== this.pointerEpoch;
  }

  get paused() {
    return this.controlPaused || this.suspended;
  }

  get pauseKind(): "desktop" | "input" | null {
    return this.suspended ? "desktop" : this.controlPaused ? "input" : null;
  }

  get stamp() {
    return this.paused ? undefined : this.currentStamp;
  }

  get mediaEpoch() {
    return Math.max(this.pointerEpoch, this.frameEpoch);
  }

  /** A new frame may arrive before the resume event. Paint it offscreen,
   * while dropping any remaining pixels belonging to the previous desktop. */
  get canPaint() {
    return this.frameEpoch % 2 === 0 && (this.frameEpoch > this.pointerEpoch || !this.suspended);
  }

  resize(mediaEpoch = this.frameEpoch): boolean {
    if (mediaEpoch < this.frameEpoch) return false;
    this.frameEpoch = mediaEpoch;
    this.reset();
    return true;
  }

  get blocked() {
    return this.paused || this.switching;
  }

  /** A source change can keep the exact same pixel dimensions. Invalidate
   * held gestures and pending asynchronous paste even without a resize. */
  switchMonitor(active: boolean) {
    if (this.switching !== active) this.reset();
    this.switching = active;
  }

  reset() {
    this.keys.clear();
    this.buttons = 0;
    this.generation++;
  }

  /** Repeated samples at the same epoch only move the cursor or the countdown. */
  pause(paused: boolean, epoch: number, stamp?: string | null, mediaEpoch = 0, suspended = false): boolean {
    if (!Number.isSafeInteger(mediaEpoch) || mediaEpoch < this.mediaEpoch ||
        !Number.isSafeInteger(epoch) || epoch < 0 || epoch < this.epoch) return false;
    const unavailable = suspended || mediaEpoch % 2 === 1;
    if (epoch === this.epoch && (this.controlPaused !== paused || this.unavailable !== unavailable || this.pointerEpoch !== mediaEpoch)) return false;
    if (epoch !== this.epoch && (paused || this.epoch >= 0)) this.reset();
    this.epoch = epoch;
    this.pointerEpoch = mediaEpoch;
    this.unavailable = unavailable;
    this.currentStamp = paused || unavailable ? undefined : stamp ?? undefined;
    this.controlPaused = paused;
    return true;
  }

  key(code: string, down: boolean, repeat: boolean): boolean {
    if (this.blocked) return false;
    if (!down) return this.keys.delete(code);
    if (repeat && !this.keys.has(code)) return false;
    this.keys.add(code);
    return true;
  }

  button(button: number, down: boolean): boolean {
    const mask = [1, 4, 2, 8, 16][button];
    if (this.blocked || !mask || (!down && !(this.buttons & mask))) return false;
    if (down) this.buttons |= mask;
    else this.buttons &= ~mask;
    return true;
  }

  move(buttons: number): boolean {
    return !this.blocked && (buttons & ~this.buttons) === 0;
  }
}
