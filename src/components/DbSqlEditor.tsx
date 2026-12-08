import React, { useEffect, useRef } from "react";
import { EditorState, Compartment, StateEffect, StateField, type Extension } from "@codemirror/state";
import { Decoration, EditorView, keymap, lineNumbers, highlightActiveLine, drawSelection, placeholder as cmPlaceholder, type DecorationSet } from "@codemirror/view";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { bracketMatching, indentOnInput, syntaxHighlighting, defaultHighlightStyle, HighlightStyle } from "@codemirror/language";
import { autocompletion, closeBrackets, closeBracketsKeymap, completionKeymap, type CompletionContext, type CompletionResult } from "@codemirror/autocomplete";
import { javascript, javascriptLanguage } from "@codemirror/lang-javascript";
import { COLLECTION_METHODS, CURSOR_METHODS, DB_METHODS } from "../utils/mongoShell";
import { highlightSelectionMatches, searchKeymap } from "@codemirror/search";
import { MSSQL, MariaSQL, MySQL, PostgreSQL, SQLite, StandardSQL, sql, type SQLDialect } from "@codemirror/lang-sql";
import { json } from "@codemirror/lang-json";
import { tags } from "@lezer/highlight";

export type EditorLanguage = "mysql" | "mariadb" | "postgres" | "sqlite" | "sqlserver" | "clickhouse" | "sql" | "json" | "mongo";

const QUERY_OPERATORS = [
  "$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$nin", "$and", "$or", "$nor", "$not", "$exists", "$type", "$regex", "$options",
  "$elemMatch", "$size", "$all", "$expr", "$text", "$search", "$set", "$unset", "$inc", "$push", "$pull", "$addToSet", "$pop", "$rename",
  "$currentDate", "$min", "$max", "$mul", "$setOnInsert", "$match", "$group", "$project", "$sort", "$limit", "$skip", "$unwind", "$lookup",
  "$count", "$addFields", "$facet", "$bucket", "$sum", "$avg", "$first", "$last", "$push", "$dateToString", "$toString", "$toDate",
];

/** mongosh completion: collections and methods after `db.`, methods after a collection or a call, operators after `$`. */
function mongoCompletion(collections: string[]) {
  return (ctx: CompletionContext): CompletionResult | null => {
    const op = ctx.matchBefore(/\$\w*/);
    if (op) return { from: op.from, options: [...new Set(QUERY_OPERATORS)].map((label) => ({ label, type: "keyword" })), validFor: /^\$\w*$/ };
    const word = ctx.matchBefore(/[\w$]*/);
    const from = word ? word.from : ctx.pos;
    const before = ctx.state.sliceDoc(Math.max(0, from - 200), from);
    if (/(^|[^\w$.])db\.$/.test(before)) {
      return {
        from,
        options: [...collections.map((label) => ({ label, type: "class" })), ...DB_METHODS.map((label) => ({ label, type: "method", apply: `${label}(` }))],
        validFor: /^[\w$]*$/,
      };
    }
    if (/db\.([\w$]+|getCollection\([^)]*\)|\[[^\]]*\])\.$/.test(before)) {
      return { from, options: COLLECTION_METHODS.map((label) => ({ label, type: "method", apply: `${label}(` })), validFor: /^[\w$]*$/ };
    }
    if (/\)\s*\.$/.test(before)) {
      return { from, options: CURSOR_METHODS.map((label) => ({ label, type: "method", apply: `${label}(` })), validFor: /^[\w$]*$/ };
    }
    if (word && word.from < word.to && /(^|[\s;])$/.test(before)) {
      return { from, options: ["db", "use", "show dbs", "show collections"].map((label) => ({ label, type: "keyword" })) };
    }
    return null;
  };
}

function dialect(lang: EditorLanguage): SQLDialect {
  switch (lang) {
    case "mysql":
    case "clickhouse":
      return MySQL;
    case "mariadb":
      return MariaSQL;
    case "postgres":
      return PostgreSQL;
    case "sqlite":
      return SQLite;
    case "sqlserver":
      return MSSQL;
    default:
      return StandardSQL;
  }
}

/** Colours from the app theme (CSS variables), so the editor follows light / dark themes. */
const highlight = HighlightStyle.define([
  { tag: tags.keyword, color: "var(--term-blue, #4e8cff)", fontWeight: "600" },
  { tag: [tags.string, tags.special(tags.string)], color: "var(--success, #3fa66b)" },
  { tag: [tags.number, tags.bool, tags.null], color: "var(--term-magenta, #c678dd)" },
  { tag: [tags.comment, tags.lineComment, tags.blockComment], color: "var(--fg-muted)", fontStyle: "italic" },
  { tag: [tags.typeName, tags.className], color: "var(--warning, #d19a66)" },
  { tag: tags.operator, color: "var(--fg-strong)" },
  { tag: tags.propertyName, color: "var(--fg-primary)" },
]);

const theme = EditorView.theme({
  // --db-editor-bg / --db-gutter-bg / --db-selection-bg are only set under a terminal background image (db.css).
  "&": { height: "100%", fontSize: "13px", backgroundColor: "var(--db-editor-bg, var(--bg-base))", color: "var(--fg-primary)" },
  ".cm-scroller": { fontFamily: "var(--font-mono)", lineHeight: "1.5" },
  ".cm-content": { caretColor: "var(--fg-strong)" },
  ".cm-gutters": { backgroundColor: "var(--db-gutter-bg, var(--bg-panel))", color: "var(--fg-muted)", borderRight: "1px solid var(--border-subtle)" },
  ".cm-activeLine": { backgroundColor: "var(--bg-hover)" },
  ".cm-activeLineGutter": { backgroundColor: "var(--bg-hover)" },
  "&.cm-focused .cm-selectionBackground, .cm-selectionBackground, ::selection": { backgroundColor: "var(--db-selection-bg, var(--bg-selected)) !important" },
  ".cm-tooltip": { backgroundColor: "var(--bg-elevated)", border: "1px solid var(--border-strong)", color: "var(--fg-primary)" },
  ".cm-tooltip-autocomplete > ul > li[aria-selected]": { backgroundColor: "var(--accent)", color: "#fff" },
  ".cm-placeholder": { color: "var(--fg-muted)" },
  ".cm-panels": { backgroundColor: "var(--bg-panel)", color: "var(--fg-primary)" },
});

/** The statement running or failing, marked in the text. */
const setMarkEffect = StateEffect.define<{ from: number; to: number; error?: boolean } | null>();
const markField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(deco, tr) {
    let next = deco.map(tr.changes);
    for (const e of tr.effects) {
      if (!e.is(setMarkEffect)) continue;
      const m = e.value;
      const len = tr.state.doc.length;
      next = m && m.from < m.to && m.to <= len
        ? Decoration.set([Decoration.mark({ class: m.error ? "cm-db-error" : "cm-db-running" }).range(m.from, m.to)])
        : Decoration.none;
    }
    return next;
  },
  provide: (f) => EditorView.decorations.from(f),
});

export interface SqlEditorHandle {
  view: EditorView | null;
}

interface DbSqlEditorProps {
  value: string;
  onChange: (text: string) => void;
  language: EditorLanguage;
  /** Completion namespace (`utils/dbDialect.completionSchema`). */
  schema?: Record<string, unknown>;
  defaultSchema?: string;
  placeholder?: string;
  /** Ctrl+Enter / F5 / Ctrl+Shift+Enter. */
  onRun?: (all: boolean) => void;
  onFormat?: () => void;
  handle?: React.MutableRefObject<SqlEditorHandle>;
  readOnly?: boolean;
  /** UTF-16 range to mark (the statement running or failing). */
  mark?: { from: number; to: number; error?: boolean } | null;
  autoFocus?: boolean;
}

/** A CodeMirror 6 editor for SQL or JSON. */
export const DbSqlEditor: React.FC<DbSqlEditorProps> = ({
  value, onChange, language, schema, defaultSchema, placeholder, onRun, onFormat, handle, readOnly, mark, autoFocus,
}) => {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const langSlot = useRef(new Compartment());
  const roSlot = useRef(new Compartment());
  const cb = useRef({ onChange, onRun, onFormat });
  cb.current = { onChange, onRun, onFormat };

  const langExtension = (): Extension =>
    language === "json"
      ? json()
      : language === "mongo"
        ? [javascript(), javascriptLanguage.data.of({ autocomplete: mongoCompletion(((schema as { collections?: string[] } | undefined)?.collections) ?? []) })]
        : sql({ dialect: dialect(language), schema: schema as never, defaultSchema, upperCaseKeywords: true });

  useEffect(() => {
    if (!host.current) return;
    const run = (all: boolean) => () => {
      cb.current.onRun?.(all);
      return true;
    };
    const state = EditorState.create({
      doc: value,
      extensions: [
        lineNumbers(),
        history(),
        drawSelection(),
        highlightActiveLine(),
        indentOnInput(),
        bracketMatching(),
        closeBrackets(),
        highlightSelectionMatches(),
        autocompletion({ activateOnTyping: true, maxRenderedOptions: 200 }),
        syntaxHighlighting(highlight),
        syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
        keymap.of([
          { key: "Mod-Enter", run: run(false) },
          { key: "F5", run: run(true) },
          { key: "Shift-Mod-Enter", run: run(true) },
          { key: "Shift-Alt-f", run: () => (cb.current.onFormat?.(), true) },
          ...closeBracketsKeymap,
          ...completionKeymap,
          ...searchKeymap,
          ...historyKeymap,
          ...defaultKeymap,
          indentWithTab,
        ]),
        theme,
        markField,
        EditorView.lineWrapping,
        cmPlaceholder(placeholder ?? ""),
        langSlot.current.of(langExtension()),
        roSlot.current.of(EditorState.readOnly.of(Boolean(readOnly))),
        EditorView.updateListener.of((u) => {
          if (u.docChanged) cb.current.onChange(u.state.doc.toString());
        }),
      ],
    });
    const v = new EditorView({ state, parent: host.current });
    view.current = v;
    if (handle) handle.current.view = v;
    if (autoFocus) v.focus();
    return () => {
      v.destroy();
      view.current = null;
      if (handle) handle.current.view = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Language or schema changed (tables loaded, database switched).
  useEffect(() => {
    view.current?.dispatch({ effects: langSlot.current.reconfigure(langExtension()) });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [language, schema, defaultSchema]);

  useEffect(() => {
    view.current?.dispatch({ effects: roSlot.current.reconfigure(EditorState.readOnly.of(Boolean(readOnly))) });
  }, [readOnly]);

  useEffect(() => {
    view.current?.dispatch({ effects: setMarkEffect.of(mark ?? null) });
  }, [mark?.from, mark?.to, mark?.error]);

  // Text replaced from outside (history, format, open file).
  useEffect(() => {
    const v = view.current;
    if (v && v.state.doc.toString() !== value) {
      v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: value } });
    }
  }, [value]);

  // The editor is contenteditable: the app's shortcut handler leaves its keys alone.
  return <div ref={host} className="db-editor-cm" />;
};

/** The selected text, or the statement around the cursor (from `ranges`), or everything. */
export function textToRun(v: EditorView | null, ranges: { start: number; end: number }[], all: boolean): { text: string; offset: number } {
  if (!v) return { text: "", offset: 0 };
  const doc = v.state.doc.toString();
  if (all) return { text: doc, offset: 0 };
  const sel = v.state.selection.main;
  if (!sel.empty) return { text: doc.slice(sel.from, sel.to), offset: sel.from };
  const pos = sel.head;
  const hit = ranges.find((r) => pos >= r.start && pos <= r.end) ?? [...ranges].reverse().find((r) => r.end <= pos) ?? ranges[0];
  if (!hit) return { text: doc, offset: 0 };
  return { text: doc.slice(hit.start, hit.end), offset: hit.start };
}
