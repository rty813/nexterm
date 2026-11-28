// How many rows a table page and an export hold.

/** Preset page sizes; 0 is "all rows". */
export const PAGE_SIZES = [100, 200, 500, 1000, 5000, 10000];

/** Most rows the backend keeps for one page ("all rows" included). */
export const MAX_PAGE_ROWS = 1_000_000;

/** Above this many rows, loading every row asks first. */
export const LARGE_PAGE_ROWS = 100_000;

const PAGE_KEY = "nexterm.db.pageSize";

/** A row count typed by the user: a whole number from 1 up to `max`, otherwise null. */
export function parseRowLimit(text: string, max = Number.MAX_SAFE_INTEGER): number | null {
  const s = text.trim().replace(/[,_\s]/g, "");
  if (!/^\d+$/.test(s)) return null;
  const n = Number(s);
  return n >= 1 && n <= max ? n : null;
}

/** The page size last chosen (shared by every table, kept on this computer). */
export function loadPageSize(storage: Pick<Storage, "getItem"> = localStorage): number {
  const n = Number(storage.getItem(PAGE_KEY));
  return storage.getItem(PAGE_KEY) !== null && Number.isInteger(n) && n >= 0 && n <= MAX_PAGE_ROWS ? n : 200;
}

export function savePageSize(n: number, storage: Pick<Storage, "setItem"> = localStorage): void {
  try {
    storage.setItem(PAGE_KEY, String(n));
  } catch {
    // Storage full or blocked: the choice just is not remembered.
  }
}
