/** The file behind a query editor. `base` is the fingerprint of the content last read from or written to it. */
export interface DraftFile {
  path: string;
  base: string;
}

/** What a query editor holds. */
export interface Draft {
  text: string;
  file: DraftFile | null;
  /** `text` is only the start of an unedited file that was too long to store: the file has to be read again. */
  partial?: boolean;
}

const DRAFT_KEY = "nexterm.db.drafts";
/** Kept apart from the texts, which older versions read as plain strings. */
const FILE_KEY = "nexterm.db.draftFiles";
export const DRAFT_LIMIT = 200_000;

/** Line endings as the editor keeps them, so that a CRLF file compares equal to its text in the editor. */
export function editorText(text: string): string {
  return text.replace(/\r\n?/g, "\n");
}

/** A short fingerprint of a text (length + FNV-1a), to tell whether a file or a draft changed. */
export function fingerprint(text: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 0x01000193);
  return `${text.length}:${(h >>> 0).toString(36)}`;
}

/**
 * What to do with a draft when its file is read again: "load" the file (the draft has no edits of
 * its own), "keep" the draft (the file is as it was, or equal), or "ask" (both changed).
 */
export function reconcile(text: string, base: string, disk: string): "load" | "keep" | "ask" {
  if (text === disk || fingerprint(disk) === base) return "keep";
  return fingerprint(text) === base ? "load" : "ask";
}

interface StoredFile extends DraftFile {
  /** Fingerprint of the stored text this entry belongs to. */
  text: string;
  partial?: boolean;
}

function readMap<T>(key: string): Record<string, T> {
  return JSON.parse(localStorage.getItem(key) ?? "{}") ?? {};
}

export function loadDraft(sessionId: string): Draft {
  try {
    const text = readMap<string>(DRAFT_KEY)[sessionId] ?? "";
    const f = readMap<StoredFile>(FILE_KEY)[sessionId];
    // The text was replaced without its file (an older version, or a failed write): not that file's text.
    if (!f || f.text !== fingerprint(text)) return { text, file: null };
    return { text, file: { path: f.path, base: f.base }, ...(f.partial ? { partial: true } : {}) };
  } catch {
    return { text: "", file: null };
  }
}

export function saveDraft(sessionId: string, { text, file }: Draft): void {
  try {
    const texts = readMap<string>(DRAFT_KEY);
    const files = readMap<StoredFile>(FILE_KEY);
    const stored = text.trim() ? text.slice(0, DRAFT_LIMIT) : "";
    if (stored) texts[sessionId] = stored;
    else delete texts[sessionId];
    const partial = stored.length < text.length && Boolean(stored);
    // A cut text with edits must not be saved over the whole file later, so it loses its file.
    if (file && stored && !(partial && fingerprint(text) !== file.base)) {
      files[sessionId] = { ...file, text: fingerprint(stored), ...(partial ? { partial } : {}) };
    } else delete files[sessionId];
    localStorage.setItem(DRAFT_KEY, JSON.stringify(texts));
    localStorage.setItem(FILE_KEY, JSON.stringify(files));
  } catch {
    /* drafts are a convenience */
  }
}

/** Where a file-backed editor saves: the file it already has open, otherwise a path picked by the Save dialog. */
export async function savePath(current: string | null | undefined, pick: () => Promise<string | null>): Promise<string | null> {
  return current || (await pick());
}

/** The last segment of a Windows or POSIX path. */
export function fileName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}
