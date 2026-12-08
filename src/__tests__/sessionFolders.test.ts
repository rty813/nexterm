import { describe, expect, it } from "vitest";
import {
  addFolder,
  allGroupPaths,
  dissolveFolders,
  keptFolders,
  moveSession,
  relocateFolders,
  removeFolders,
  reorderFolders,
  setFolderIcon,
  siblingsAfterDrop,
} from "../utils/sessionFolders";
import { buildSessionTree, type SessionTreeNode } from "../utils/sessionTree";
import type { SessionConfig } from "../types/domain";

const s = (id: string, group: string) => ({ id, group, label: id, protocol: "ssh", host: "", username: "" }) as unknown as SessionConfig;
const names = (nodes: SessionTreeNode[]): string[] =>
  nodes.map((n) => (n.kind === "folder" ? `${n.name}[${names(n.children).join(",")}]` : n.session.label));

describe("session tree with folder settings", () => {
  it("shows created empty folders, but not while filtering", () => {
    const sessions = [s("a", "Prod")];
    const folders = { "Prod>Empty": { keep: true }, Lab: { keep: true }, Old: { icon: "star-gold" } };
    expect(names(buildSessionTree(sessions, "", "default", {}, folders))).toEqual(["Lab[]", "Prod[Empty[],a]"]);
    expect(names(buildSessionTree(sessions, "a", "default", {}, folders))).toEqual(["Prod[a]"]);
    const prod = buildSessionTree(sessions, "", "default", {}, folders)[1];
    expect(prod.kind === "folder" && prod.sessionCount).toBe(1);
  });

  it("orders folders by their saved order, the rest by name after them", () => {
    const sessions = [s("a", "A"), s("b", "B"), s("c", "C"), s("d", "D")];
    const folders = { C: { order: 0 }, A: { order: 1 } };
    expect(names(buildSessionTree(sessions, "", "default", {}, folders))).toEqual(["C[c]", "A[a]", "B[b]", "D[d]"]);
    // Sorting by name ignores it.
    expect(names(buildSessionTree(sessions, "", "name", {}, folders))).toEqual(["A[a]", "B[b]", "C[c]", "D[d]"]);
  });
});

describe("folder settings", () => {
  it("adds folders and icons, dropping entries left empty", () => {
    let f = addFolder({}, " A > B ");
    expect(f).toEqual({ "A>B": { keep: true } });
    f = setFolderIcon(f, "A", "server-gold");
    expect(f.A).toEqual({ icon: "server-gold" });
    f = setFolderIcon(f, "A", undefined);
    expect(f.A).toBeUndefined();
    expect(keptFolders(f)).toEqual(["A>B"]);
    expect(allGroupPaths([{ group: "X" }, { group: "" }], f)).toEqual(["X", "A>B"]);
  });

  it("follows a renamed or moved group", () => {
    const f = { A: { icon: "star-gold", order: 2 }, "A>B": { keep: true }, C: { order: 0 } };
    // Rename keeps the place among siblings.
    expect(relocateFolders(f, "A", "Z")).toEqual({ Z: { icon: "star-gold", order: 2 }, "Z>B": { keep: true }, C: { order: 0 } });
    // A new parent: the old position means nothing there.
    expect(relocateFolders(f, "A", "C>A")).toEqual({ "C>A": { icon: "star-gold" }, "C>A>B": { keep: true }, C: { order: 0 } });
    // Merging into an existing folder keeps its settings.
    expect(relocateFolders({ A: { icon: "star-gold", keep: true }, C: { icon: "tag-coral", order: 0 } }, "A", "C")).toEqual({
      C: { icon: "tag-coral", order: 0, keep: true },
    });
    expect(relocateFolders(f, "Q", "R")).toBe(f);
  });

  it("moves subfolders up when dissolving, removes them when deleting", () => {
    const f = { P: { order: 0 }, "P>A": { icon: "tag-coral", order: 1 }, "P>A>X": { keep: true, order: 0 }, Q: { order: 1 } };
    expect(dissolveFolders(f, "P>A")).toEqual({ P: { order: 0 }, "P>X": { keep: true }, Q: { order: 1 } });
    expect(removeFolders(f, "P")).toEqual({ Q: { order: 1 } });
    expect(removeFolders(f, "Z")).toBe(f);
  });

  it("saves the order of a level", () => {
    expect(reorderFolders({ B: { icon: "tag-coral" } }, ["B", "A", "B"])).toEqual({ B: { icon: "tag-coral", order: 0 }, A: { order: 1 } });
  });

  it("works out the level after dropping a folder before or after another", () => {
    expect(siblingsAfterDrop(["A", "B", "C"], "C", "A", false)).toEqual(["C", "A", "B"]);
    expect(siblingsAfterDrop(["A", "B", "C"], "A", "B", true)).toEqual(["B", "A", "C"]);
    // From another level: it comes in under the target's parent.
    expect(siblingsAfterDrop(["P>A", "P>B"], "Q>X", "P>B", false)).toEqual(["P>A", "P>X", "P>B"]);
  });
});

describe("dragging a session", () => {
  const list = [s("a", ""), s("b", "G"), s("c", "G"), s("d", "")];
  const ids = (l: SessionConfig[]) => l.map((x) => `${x.id}:${x.group}`).join(" ");

  it("moves it before or after another, into that one's group", () => {
    expect(ids(moveSession(list, "d", "G", { id: "b", after: false }))).toBe("a: d:G b:G c:G");
    expect(ids(moveSession(list, "a", "", { id: "d", after: true }))).toBe("b:G c:G d: a:");
    expect(ids(moveSession(list, "c", "G", { id: "b", after: false }))).toBe("a: c:G b:G d:");
  });

  it("puts it at the end of a group dropped on", () => {
    expect(ids(moveSession(list, "a", "G"))).toBe("b:G c:G a:G d:");
    expect(ids(moveSession(list, "b", "New"))).toBe("a: c:G d: b:New");
  });

  it("returns the same list when nothing changes", () => {
    expect(moveSession(list, "b", "G")).toBe(list);
    expect(moveSession(list, "b", "G", { id: "b", after: true })).toBe(list);
    expect(moveSession(list, "b", "G", { id: "c", after: false })).toBe(list);
    expect(moveSession(list, "zz", "G")).toBe(list);
  });
});
