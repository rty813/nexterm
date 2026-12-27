/** How far (CSS px) the pointer moves on a title bar button or input before the window follows it. */
export const TITLEBAR_DRAG_THRESHOLD = 5;

/**
 * What the left mouse button does on an element of the title bar:
 * - `blank`: move the window at once, double-click maximizes;
 * - `press`: a click / focus, unless the pointer moves past the threshold: then the window moves;
 * - `controls`: pin / minimize / maximize / close: a click only, without taking the DOM focus;
 * - `none`: the element handles the mouse on its own.
 */
export type TitlebarHit = "blank" | "press" | "controls" | "none";

/** The part of a DOM element used here. */
export interface HitTarget {
  closest(selector: string): unknown;
}

const CONTROLS = ".titlebar-controls";

/** Elements that use a drag themselves, or belong to a popup rather than to the bar. */
const OWN_MOUSE = [
  "select",
  "textarea",
  "a",
  "input[type='range']",
  "[contenteditable='true']",
  "[draggable='true']",
  "[role='tab']",
  "[role='slider']",
  "[role='separator']",
  "[role='menu']",
  "[role='listbox']",
  "[role='dialog']",
  "dialog",
  ".context-menu",
  ".no-drag",
].join(", ");

const PRESSABLE = "button, input, [role='button'], .quick-connect-bar";

/**
 * `focused` is the element that had the focus before the press: dragging in a text field the user
 * is already editing selects its text.
 */
export function titlebarHit(target: HitTarget, focused: unknown): TitlebarHit {
  if (target.closest(CONTROLS)) return "controls";
  if (target.closest(OWN_MOUSE)) return "none";
  const input = target.closest("input") as { value?: string } | null;
  if (input && input === focused && input.value) return "none";
  return target.closest(PRESSABLE) ? "press" : "blank";
}

/** The pointer has moved far enough from where it was pressed to be a drag. */
export function isTitlebarDrag(from: { x: number; y: number }, to: { x: number; y: number }): boolean {
  return Math.hypot(to.x - from.x, to.y - from.y) >= TITLEBAR_DRAG_THRESHOLD;
}
