// What the SQL editor runs for each run command, EXPLAIN per engine, and case changes.
// Pure functions over the document text so they can be tested without CodeMirror.
import type { DbEngine } from "../types/domain";

/** statement: selection or the statement at the cursor; line: whole lines under the cursor or selection;
 * toCursor: from the start through the statement at the cursor; all: the whole document. */
export type RunMode = "statement" | "line" | "toCursor" | "all";

export interface Range {
  start: number;
  end: number;
}

export interface RunText {
  text: string;
  /** Where `text` starts in the document (for marking the running statement). */
  offset: number;
}

/** The statement containing `pos`, else the last one before it, else the first. */
export function statementAtPos(ranges: Range[], pos: number): Range | undefined {
  return ranges.find((r) => pos >= r.start && pos <= r.end) ?? [...ranges].reverse().find((r) => r.end <= pos) ?? ranges[0];
}

/** The lines touched by `from..to`, without the final line break. A selection ending at the
 * start of a line (a full-line selection) does not take that line. */
export function lineRange(doc: string, from: number, to: number): Range {
  const lo = Math.max(0, Math.min(from, to, doc.length));
  let hi = Math.max(0, Math.min(Math.max(from, to), doc.length));
  if (hi > lo && (doc[hi - 1] === "\n")) hi -= 1;
  const start = doc.lastIndexOf("\n", lo - 1) + 1;
  let end = doc.indexOf("\n", hi);
  if (end < 0) end = doc.length;
  if (end > start && doc[end - 1] === "\r") end -= 1;
  return { start, end };
}

/** The text a run command executes. `ranges` are the statements of the whole document
 * (unused for `line` and `all`); `sel` is the main selection. */
export function runText(doc: string, sel: { from: number; to: number; head: number }, ranges: Range[], mode: RunMode): RunText {
  switch (mode) {
    case "all":
      return { text: doc, offset: 0 };
    case "line": {
      const r = lineRange(doc, sel.from, sel.to);
      return { text: doc.slice(r.start, r.end), offset: r.start };
    }
    case "toCursor": {
      const hit = statementAtPos(ranges, sel.head);
      return { text: doc.slice(0, hit ? hit.end : doc.length), offset: 0 };
    }
    default: {
      if (sel.from !== sel.to) return { text: doc.slice(sel.from, sel.to), offset: sel.from };
      const hit = statementAtPos(ranges, sel.head);
      if (!hit) return { text: doc, offset: 0 };
      return { text: doc.slice(hit.start, hit.end), offset: hit.start };
    }
  }
}

/** Whether the engine gets an "explain plan" command. */
export function canExplain(engine: DbEngine): boolean {
  return engine === "mysql" || engine === "postgres" || engine === "sqlite" || engine === "clickhouse";
}

/** `sql` (one statement) prefixed for a plan, or null when the engine has no plain EXPLAIN. */
export function explainSql(engine: DbEngine, sql: string): string | null {
  if (!canExplain(engine)) return null;
  const body = sql.trim().replace(/;\s*$/, "").trimEnd();
  if (!body) return null;
  if (/^explain\b/i.test(body)) return body;
  return engine === "sqlite" ? `EXPLAIN QUERY PLAN ${body}` : `EXPLAIN ${body}`;
}

export type CaseMode = "upper" | "lower";

/** The selected text in upper or lower case. */
export function changeCase(text: string, mode: CaseMode): string {
  return mode === "upper" ? text.toUpperCase() : text.toLowerCase();
}
