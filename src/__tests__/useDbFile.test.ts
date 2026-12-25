import { createElement } from "react";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const h = vi.hoisted(() => ({ files: new Map<string, string>(), pick: null as string | null, answer: true, asked: 0 }));
vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (k: string) => k }) }));
vi.mock("../utils/confirm", () => ({ confirmAsk: async () => (h.asked++, h.answer) }));
vi.mock("../services/db", () => ({
  db: {
    readText: async (p: string) => {
      const text = h.files.get(p);
      if (text === undefined) throw new Error("missing");
      return text;
    },
  },
}));
vi.mock("../services/backend", () => ({
  backend: {
    pickFile: async () => h.pick,
    pickSavePath: async () => h.pick,
    writeTextFile: async (p: string, text: string) => void h.files.set(p, text),
  },
}));

import { useDbFile } from "../services/useDbFile";
import { DRAFT_LIMIT, loadDraft, saveDraft, type Draft } from "../utils/dbFile";

const PATH = "C:\\test.sql";
type Editor = ReturnType<typeof useDbFile>;
const open: ReactTestRenderer[] = [];

/** Opens the first query tab of a session, as DbPane does. */
async function openSession(id: string) {
  const out = { ed: null as unknown as Editor, toasts: [] as string[], close: () => {} };
  const initial = loadDraft(id);
  const onChange = (d: Draft) => saveDraft(id, d);
  const onToast = (m: string) => void out.toasts.push(m);
  const Host = () => {
    out.ed = useDbFile({ initial, onChange, onToast, openTitle: "", openExtensions: [], saveTitle: "", defaultName: "q.sql", saveFilter: { name: "SQL", extensions: ["sql"] } });
    return null;
  };
  let root!: ReactTestRenderer;
  await act(async () => void (root = create(createElement(Host))));
  open.push(root);
  out.close = () => act(() => root.unmount());
  return out;
}

describe("useDbFile", () => {
  beforeEach(() => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) });
    h.files = new Map([[PATH, "select 1;\r\n"]]);
    h.pick = PATH;
    h.answer = true;
    h.asked = 0;
  });
  afterEach(() => {
    for (const r of open.splice(0)) act(() => r.unmount());
    vi.unstubAllGlobals();
  });

  it("shows the new content when a connection is reopened after another one saved the file (issue #49)", async () => {
    const a = await openSession("a");
    await act(() => a.ed.openFile());
    const b = await openSession("b");
    await act(() => b.ed.openFile());
    await act(async () => a.ed.setText("select 2;\n"));
    await act(() => a.ed.saveFile());
    b.close();
    const again = await openSession("b");
    expect(again.ed.text).toBe("select 2;\n");
    expect(again.ed.filePath).toBe(PATH);
    expect(h.asked).toBe(0);
    // Save writes to the same file without a dialog.
    h.pick = null;
    await act(async () => again.ed.setText("select 3;\n"));
    await act(() => again.ed.saveFile());
    expect(h.files.get(PATH)).toBe("select 3;\n");
  });

  it("asks before replacing unsaved edits, once", async () => {
    const b = await openSession("b");
    await act(() => b.ed.openFile());
    await act(async () => b.ed.setText("mine"));
    b.close();
    h.files.set(PATH, "theirs");
    h.answer = false;
    const kept = await openSession("b");
    expect([kept.ed.text, h.asked]).toEqual(["mine", 1]);
    kept.close();
    const same = await openSession("b");
    expect([same.ed.text, h.asked]).toEqual(["mine", 1]);
    same.close();
    h.files.set(PATH, "theirs 2");
    h.answer = true;
    const replaced = await openSession("b");
    expect([replaced.ed.text, h.asked]).toEqual(["theirs 2", 2]);
  });

  it("keeps the draft when the file is gone", async () => {
    const b = await openSession("b");
    await act(() => b.ed.openFile());
    b.close();
    h.files.clear();
    const again = await openSession("b");
    expect(again.ed.text).toBe("select 1;\n");
    expect(again.toasts).toHaveLength(1);
  });

  it("restores the whole of a file longer than the stored draft", async () => {
    const long = "x".repeat(DRAFT_LIMIT + 5);
    h.files.set(PATH, long);
    const b = await openSession("b");
    await act(() => b.ed.openFile());
    b.close();
    const again = await openSession("b");
    expect(again.ed.text.length).toBe(long.length);
    expect(again.ed.filePath).toBe(PATH);
  });
});
