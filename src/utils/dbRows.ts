// How many rows a query fetches, and how the fetched rows are paged on screen.

/** Rows one query reads (0 is "all rows", up to MAX_FETCH_ROWS). */
export const FETCH_SIZES = [100, 500, 1000, 5000, 10000, 50000, 100000];

/** Rows shown per page of what was fetched. */
export const PAGE_SIZES = [100, 200, 500, 1000, 2000, 5000];

/** Most rows the backend keeps for one query ("all rows" included). */
export const MAX_FETCH_ROWS = 1_000_000;

/** Above this many rows, fetching every row asks first. */
export const LARGE_FETCH_ROWS = 100_000;

const FETCH_KEY = "nexterm.db.fetchSize";
const PAGE_KEY = "nexterm.db.displayPage";

/** A row count typed by the user: a whole number from 1 up to `max`, otherwise null. */
export function parseRowLimit(text: string, max = Number.MAX_SAFE_INTEGER): number | null {
  const s = text.trim().replace(/[,_\s]/g, "");
  if (!/^\d+$/.test(s)) return null;
  const n = Number(s);
  return n >= 1 && n <= max ? n : null;
}

type Get = Pick<Storage, "getItem">;
type Set = Pick<Storage, "setItem">;

function loadNumber(key: string, fallback: number, max: number, storage: Get): number {
  const raw = storage.getItem(key);
  const n = Number(raw);
  return raw !== null && Number.isInteger(n) && n >= 1 && n <= max ? n : fallback;
}

function save(key: string, n: number, storage: Set) {
  try {
    storage.setItem(key, String(n));
  } catch {
    // Storage full or blocked: the choice just is not remembered.
  }
}

/** Rows fetched per query, as last chosen ("all rows" is never remembered). */
export const loadFetchSize = (storage: Get = localStorage) => loadNumber(FETCH_KEY, 1000, MAX_FETCH_ROWS, storage);
export const saveFetchSize = (n: number, storage: Set = localStorage) => n > 0 && save(FETCH_KEY, n, storage);
/** Rows per page on screen, as last chosen. */
export const loadDisplayPage = (storage: Get = localStorage) => loadNumber(PAGE_KEY, 1000, 100_000, storage);
export const saveDisplayPage = (n: number, storage: Set = localStorage) => save(PAGE_KEY, n, storage);

/** Pages of `total` rows (at least one). */
export function pageCount(total: number, pageSize: number): number {
  return Math.max(1, Math.ceil(total / Math.max(1, pageSize)));
}

/** First row and row count of page `page` (clamped to the pages there are). */
export function pageSlice(page: number, pageSize: number, total: number): { page: number; start: number; count: number } {
  const p = Math.min(Math.max(0, page), pageCount(total, pageSize) - 1);
  const start = p * pageSize;
  return { page: p, start, count: Math.max(0, Math.min(pageSize, total - start)) };
}
