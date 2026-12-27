// SQLite database files dropped on the window: which files they are, and the session to open.
import type { SessionConfig } from "../types/domain";
import { DEFAULT_DB, dbConfigOf, dbFallbackLabel } from "./dbSession";

const HEADER = "SQLite format 3\0";
const EXTENSION = /\.(db|sqlite|sqlite3|db3)$/i;

export function isSqliteHeader(bytes: Uint8Array): boolean {
  return bytes.length >= HEADER.length && [...HEADER].every((c, i) => bytes[i] === c.charCodeAt(0));
}

export function hasSqliteExtension(name: string): boolean {
  return EXTENSION.test(name);
}

/** The parts of a File this needs. */
export type DroppedFile = Pick<File, "name" | "slice">;

export interface SortedDrop<F> {
  databases: F[];
  /** Named like a database, but empty, encrypted, unreadable or something else. */
  invalid: F[];
  /** Everything else, in the order dropped. */
  rest: F[];
}

export async function sortDroppedFiles<F extends DroppedFile>(files: F[]): Promise<SortedDrop<F>> {
  const headers = await Promise.all(
    files.map((f) => f.slice(0, HEADER.length).arrayBuffer().then((b) => new Uint8Array(b), () => new Uint8Array()))
  );
  const out: SortedDrop<F> = { databases: [], invalid: [], rest: [] };
  files.forEach((f, i) => (isSqliteHeader(headers[i]) ? out.databases : hasSqliteExtension(f.name) ? out.invalid : out.rest).push(f));
  return out;
}

/** One spelling per Windows path: backslashes, no `\\?\` prefix, no `.` / `..`, lower case. */
export function windowsPathKey(path: string): string {
  let p = path.trim().replace(/\//g, "\\").replace(/^\\\\\?\\UNC\\/i, "\\\\").replace(/^\\\\\?\\/, "");
  const root = /^\\\\/.test(p) ? "\\\\" : /^\\/.test(p) ? "\\" : "";
  p = p.slice(root.length);
  const parts: string[] = [];
  for (const part of p.split("\\")) {
    if (!part || part === ".") continue;
    // Never above the drive.
    if (part === ".." && parts.length && parts[parts.length - 1] !== "..") {
      if (!/^[a-z]:$/i.test(parts[parts.length - 1])) parts.pop();
    } else parts.push(part);
  }
  return (root + parts.join("\\")).toLowerCase();
}

/** The saved session of this file, or an unsaved one as quick connect makes it. */
export function sqliteSessionFor(path: string, saved: SessionConfig[], id: string): SessionConfig {
  const key = windowsPathKey(path);
  const found = saved.find((s) => {
    if (s.protocol !== "database") return false;
    const db = dbConfigOf(s);
    return db.engine === "sqlite" && Boolean(db.file) && windowsPathKey(db.file) === key;
  });
  if (found) return found;
  // Not through a sqlite:/// URL: a path may contain "%".
  const session: SessionConfig = {
    id,
    label: "",
    group: "Quick Connect",
    protocol: "database",
    host: "",
    port: 0,
    username: "",
    authType: "password",
    term: "xterm-256color",
    keepAliveSecs: 60,
    db: { ...DEFAULT_DB, engine: "sqlite", file: path },
  };
  return { ...session, label: dbFallbackLabel(session) };
}
