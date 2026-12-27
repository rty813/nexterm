import { describe, expect, it } from "vitest";
import { isTitlebarDrag, titlebarHit, type HitTarget } from "../utils/titlebarDrag";

interface Node extends HitTarget {
  value?: string;
}

/** A stand-in for a DOM element; `closest` knows lists of `tag`, `.class` and `tag[attr='value']`. */
function el(tag: string, attrs: Record<string, string> = {}, parent?: Node): Node {
  const matches = (selector: string) => {
    const m = /^([a-z]*)(?:\.([\w-]+))?(?:\[([\w-]+)='([\w-]+)'\])?$/.exec(selector);
    if (!m) throw new Error(`unsupported selector: ${selector}`);
    const [, name, cls, attr, value] = m;
    return (!name || name === tag) && (!cls || (attrs.class ?? "").split(" ").includes(cls)) && (!attr || attrs[attr] === value);
  };
  const node: Node = {
    value: attrs.value,
    closest: (list) => (list.split(", ").some(matches) ? node : parent?.closest(list) ?? null),
  };
  return node;
}

const bar = el("div", { class: "app-titlebar" });
const toolbar = el("header", { class: "top-toolbar" }, bar);
const quick = el("form", { class: "quick-connect-bar" }, toolbar);
const terminal = el("textarea");

describe("titlebarHit", () => {
  it("moves the window at once from blank areas", () => {
    expect(titlebarHit(bar, terminal)).toBe("blank");
    expect(titlebarHit(toolbar, terminal)).toBe("blank");
    expect(titlebarHit(el("div", { class: "titlebar-logo" }, bar), null)).toBe("blank");
    expect(titlebarHit(el("span", { class: "titlebar-title" }, bar), null)).toBe("blank");
  });

  it("waits for a movement on buttons, their icons and the quick connect bar", () => {
    const button = el("button", { class: "icon-btn" }, toolbar);
    expect(titlebarHit(button, terminal)).toBe("press");
    expect(titlebarHit(el("path", {}, el("svg", {}, button)), terminal)).toBe("press");
    expect(titlebarHit(button, button)).toBe("press");
    expect(titlebarHit(quick, terminal)).toBe("press");
    expect(titlebarHit(el("span", { class: "quick-prefix" }, quick), terminal)).toBe("press");
    expect(titlebarHit(el("div", { role: "button" }, bar), null)).toBe("press");
  });

  it("selects text only in an input that already had the focus and has text", () => {
    const filled = el("input", { type: "text", value: "root@host" }, quick);
    const empty = el("input", { type: "text", value: "" }, quick);
    expect(titlebarHit(filled, terminal)).toBe("press");
    expect(titlebarHit(filled, null)).toBe("press");
    expect(titlebarHit(filled, filled)).toBe("none");
    expect(titlebarHit(empty, empty)).toBe("press");
    // The button next to the focused input still moves the window.
    expect(titlebarHit(el("button", { class: "quick-go-btn" }, quick), filled)).toBe("press");
  });

  it("leaves the window buttons alone", () => {
    const controls = el("div", { class: "titlebar-controls" }, bar);
    expect(titlebarHit(controls, null)).toBe("controls");
    expect(titlebarHit(el("svg", {}, el("button", { class: "titlebar-btn" }, controls)), null)).toBe("controls");
  });

  it("leaves elements with their own mouse behaviour alone", () => {
    for (const own of [
      el("select", {}, toolbar),
      el("input", { type: "range" }, toolbar),
      el("button", { draggable: "true" }, toolbar),
      el("button", { role: "tab" }, toolbar),
      el("div", { role: "separator" }, bar),
      el("button", { class: "context-menu-item" }, el("div", { class: "context-menu" }, bar)),
      el("button", {}, el("dialog", {}, bar)),
      el("button", {}, el("div", { class: "no-drag" }, bar)),
    ]) {
      expect(titlebarHit(own, null)).toBe("none");
    }
  });
});

describe("isTitlebarDrag", () => {
  const from = { x: 100, y: 20 };
  it("ignores a small wobble while clicking", () => {
    expect(isTitlebarDrag(from, from)).toBe(false);
    expect(isTitlebarDrag(from, { x: 103, y: 23 })).toBe(false);
  });
  it("counts the distance in any direction", () => {
    expect(isTitlebarDrag(from, { x: 105, y: 20 })).toBe(true);
    expect(isTitlebarDrag(from, { x: 100, y: 14 })).toBe(true);
    expect(isTitlebarDrag(from, { x: 96, y: 16 })).toBe(true);
  });
});
