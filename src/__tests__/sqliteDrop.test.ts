import { afterEach, describe, expect, it, vi } from "vitest";
import type { SessionConfig } from "../types/domain";
import { askPath, droppedPaths } from "../services/dropPaths";
import { hasSqliteExtension, isSqliteHeader, sortDroppedFiles, sqliteSessionFor, windowsPathKey } from "../utils/sqliteDrop";

const HEADER = "SQLite format 3\0";
const file = (name: string, content: string) => new File([content], name);

describe("recognising SQLite files", () => {
  it("goes by the 16-byte header", () => {
    const bytes = (s: string) => new TextEncoder().encode(s);
    expect(isSqliteHeader(bytes(HEADER))).toBe(true);
    expect(isSqliteHeader(bytes(`${HEADER}more`))).toBe(true);
    expect(isSqliteHeader(bytes("SQLite format 3"))).toBe(false);
    expect(isSqliteHeader(bytes("SQLite format 2\0"))).toBe(false);
    expect(isSqliteHeader(new Uint8Array())).toBe(false);
  });

  it("knows the usual extensions", () => {
    for (const name of ["a.db", "a.SQLITE", "a.b.sqlite3", "a.db3"]) expect(hasSqliteExtension(name)).toBe(true);
    for (const name of ["a.db-wal", "db", "a.dbx", "a.txt"]) expect(hasSqliteExtension(name)).toBe(false);
  });

  it("sorts a drop, whatever the extension", async () => {
    const files = [file("places.dat", `${HEADER}x`), file("empty.db", ""), file("a.txt", "hi"), file("app.db", `${HEADER}x`), file("secret.sqlite", "\u0001\u0002encrypted bytes")];
    const { databases, invalid, rest } = await sortDroppedFiles(files);
    expect(databases.map((f) => f.name)).toEqual(["places.dat", "app.db"]);
    expect(invalid.map((f) => f.name)).toEqual(["empty.db", "secret.sqlite"]);
    expect(rest.map((f) => f.name)).toEqual(["a.txt"]);
  });

  it("does not fail on a file that cannot be read", async () => {
    const locked = (name: string) => ({ name, slice: () => ({ arrayBuffer: () => Promise.reject(new Error("NotReadableError")) }) as unknown as Blob });
    const { databases, invalid, rest } = await sortDroppedFiles([locked("a.db"), locked("a.bin")]);
    expect([databases.length, invalid.length, rest.length]).toEqual([0, 1, 1]);
  });
});

describe("session of a dropped file", () => {
  const saved = (id: string, path: string, over: Partial<SessionConfig> = {}): SessionConfig =>
    ({ id, label: id, group: "", protocol: "database", host: "", port: 0, username: "", authType: "password", term: "", keepAliveSecs: 0, db: { engine: "sqlite", variant: "", database: "", file: path, readOnly: true, tls: null, options: null }, ...over }) as SessionConfig;

  it("compares Windows paths", () => {
    const key = windowsPathKey("C:\\Data\\App.db");
    for (const same of ["c:/data/app.DB", "C:\\Data\\\\App.db", "\\\\?\\C:\\Data\\App.db", " C:\\Data\\x\\..\\.\\App.db ", "C:\\..\\Data\\App.db"]) expect(windowsPathKey(same)).toBe(key);
    expect(windowsPathKey("\\\\?\\UNC\\nas\\share\\a.db")).toBe(windowsPathKey("//NAS/share/a.db"));
    expect(windowsPathKey("\\\\nas\\share\\a.db")).not.toBe(windowsPathKey("nas\\share\\a.db"));
    expect(windowsPathKey("D:\\Data\\App.db")).not.toBe(key);
  });

  it("opens the saved session of the same file", () => {
    const list = [saved("other", "C:\\other.db"), saved("mysql", "", { db: { ...saved("", "").db!, engine: "mysql", file: "C:\\Data\\App.db" } }), saved("mine", "c:/data/app.db")];
    expect(sqliteSessionFor("C:\\Data\\App.db", list, "new")).toBe(list[2]);
  });

  it("otherwise makes an unsaved one that never creates the file", () => {
    const s = sqliteSessionFor("C:\\数据\\100%.db", [saved("other", "C:\\other.db"), saved("blank", "")], "new");
    expect(s).toMatchObject({ id: "new", label: "100%.db", protocol: "database", host: "", port: 0, db: { engine: "sqlite", file: "C:\\数据\\100%.db", readOnly: false, options: null } });
  });
});

describe("asking WebView2 for paths", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });
  const fakeBridge = (reply: (message: { id: number }, files: File[], send: (data: unknown) => void) => void) => {
    const listeners = new Set<(e: MessageEvent) => void>();
    const bridge = {
      addEventListener: (_: "message", l: (e: MessageEvent) => void) => void listeners.add(l),
      removeEventListener: (_: "message", l: (e: MessageEvent) => void) => void listeners.delete(l),
      postMessageWithAdditionalObjects: (m: unknown, files: ArrayLike<unknown>) =>
        reply(m as { id: number }, Array.from(files) as File[], (data) => [...listeners].forEach((l) => l({ data } as MessageEvent))),
    };
    return { bridge, listeners };
  };

  it("matches answers to requests", async () => {
    const waiting: (() => void)[] = [];
    const { bridge, listeners } = fakeBridge((m, files, send) => waiting.push(() => send({ ...m, paths: files.map((f) => `C:\\${f.name}`) })));
    const asked = [askPath(bridge, file("a.db", "")), askPath(bridge, file("b.db", ""))];
    waiting.reverse().forEach((answer) => answer());
    expect(await Promise.all(asked)).toEqual(["C:\\a.db", "C:\\b.db"]);
    expect(listeners.size).toBe(0);
  });

  it("gives no path for a file that is not on the disk, or without an answer", async () => {
    vi.useFakeTimers();
    const refuses = fakeBridge(() => {
      throw new TypeError("additional File object is not a file on the disk");
    });
    expect(await askPath(refuses.bridge, file("virtual.db", ""))).toBeNull();
    const silent = fakeBridge((_m, _files, send) => send({ id: -1, paths: ["C:\\other.db"] }));
    const asked = askPath(silent.bridge, file("a.db", ""));
    await vi.advanceTimersByTimeAsync(5000);
    expect(await asked).toBeNull();
    expect(refuses.listeners.size + silent.listeners.size).toBe(0);
  });

  it("gives no paths outside WebView2", async () => {
    vi.stubGlobal("window", {});
    expect(await droppedPaths([file("a.db", "")])).toEqual([null]);
  });
});
