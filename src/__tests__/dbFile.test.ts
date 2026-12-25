import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DRAFT_LIMIT, editorText, fileName, fingerprint, loadDraft, reconcile, saveDraft, savePath } from "../utils/dbFile";

describe("SQL editor file save", () => {
  it("reuses the open file's path instead of asking again", async () => {
    let asked = 0;
    const pick = async () => {
      asked++;
      return "D:\\other.sql";
    };
    expect(await savePath("C:\\work\\query.sql", pick)).toBe("C:\\work\\query.sql");
    expect(asked).toBe(0);
  });

  it("asks for a path only when the file is not saved yet", async () => {
    const picked = await savePath(null, async () => "C:\\work\\new.sql");
    expect(picked).toBe("C:\\work\\new.sql");
    expect(await savePath("", async () => "C:\\work\\new.sql")).toBe("C:\\work\\new.sql");
  });

  it("stays unsaved when the dialog is cancelled", async () => {
    expect(await savePath(null, async () => null)).toBeNull();
  });

  it("names the file from a Windows or POSIX path", () => {
    expect(fileName("C:\\work\\query.sql")).toBe("query.sql");
    expect(fileName("/home/me/query.sql")).toBe("query.sql");
    expect(fileName("query.sql")).toBe("query.sql");
  });
});

describe("query drafts and their files", () => {
  const store = new Map<string, string>();
  beforeEach(() => {
    store.clear();
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
    });
  });
  afterEach(() => vi.unstubAllGlobals());

  const path = "C:\\work\\test.sql";
  const at = (text: string) => ({ path, base: fingerprint(text) });

  it("remembers the file a draft belongs to", () => {
    saveDraft("b", { text: "select 1", file: at("select 1") });
    expect(loadDraft("b")).toEqual({ text: "select 1", file: at("select 1") });
    saveDraft("b", { text: "select 2", file: null });
    expect(loadDraft("b")).toEqual({ text: "select 2", file: null });
    saveDraft("b", { text: " ", file: at("") });
    expect(loadDraft("b")).toEqual({ text: "", file: null });
  });

  it("reloads a file changed in another connection (issue #49)", () => {
    saveDraft("b", { text: "select 1", file: at("select 1") });
    const d = loadDraft("b");
    expect(reconcile(d.text, d.file!.base, "select 1, 2")).toBe("load");
  });

  it("keeps unsaved edits, and asks when the file changed too", () => {
    saveDraft("b", { text: "select 1 -- mine", file: at("select 1") });
    const d = loadDraft("b");
    expect(reconcile(d.text, d.file!.base, "select 1")).toBe("keep");
    expect(reconcile(d.text, d.file!.base, "select 1 -- mine")).toBe("keep");
    expect(reconcile(d.text, d.file!.base, "select 2")).toBe("ask");
  });

  it("does not take CRLF line endings for a change", () => {
    expect(editorText("a\r\nb\rc\n")).toBe("a\nb\nc\n");
    expect(reconcile("a\nb", fingerprint("a\nb"), editorText("a\r\nb"))).toBe("keep");
  });

  it("reads drafts of older versions, and drops the file when only the text was replaced", () => {
    store.set("nexterm.db.drafts", JSON.stringify({ b: "select 1" }));
    expect(loadDraft("b")).toEqual({ text: "select 1", file: null });
    saveDraft("b", { text: "select 1", file: at("select 1") });
    store.set("nexterm.db.drafts", JSON.stringify({ b: "from an older version" }));
    expect(loadDraft("b")).toEqual({ text: "from an older version", file: null });
  });

  it("never links a cut, edited text to its file", () => {
    const long = "x".repeat(DRAFT_LIMIT + 10);
    saveDraft("b", { text: long, file: at(long) });
    expect(loadDraft("b")).toMatchObject({ partial: true, file: at(long) });
    saveDraft("b", { text: `${long}y`, file: at(long) });
    expect(loadDraft("b").file).toBeNull();
    expect(loadDraft("b").partial).toBeUndefined();
  });
});
