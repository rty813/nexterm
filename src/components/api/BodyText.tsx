// The text of a response body: a read-only editor, so a click puts a caret in the text, the line it
// is on is marked, the keyboard moves and selects, and Ctrl+F searches. JSON is coloured and folds;
// `openDepth` folds what lies deeper at first (a fold shows how many fields or items it holds).
import React, { useCallback, useEffect, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import { codeFolding, foldEffect, foldedRanges, unfoldAll } from "@codemirror/language";
import { EditorView } from "@codemirror/view";
import { jsonEntryCount, jsonFolds } from "../../utils/apiResponse";
import { CodeEditor } from "./CodeEditor";

/** What the fold button would do: something is folded, all is open, or there is nothing to fold. */
export type FoldState = "folded" | "open" | "none";

function foldAt(view: EditorView, depth: number) {
  const effects = jsonFolds(view.state.doc.toString(), depth).map((r) => foldEffect.of(r));
  if (effects.length) view.dispatch({ effects });
}

export interface BodyTextProps {
  text: string;
  json?: boolean;
  /** JSON: levels open at first (the document itself is level 0); all without it. Applied once. */
  openDepth?: number;
  wrap: boolean;
  /** JSON: told when folds appear or go, whoever made them. */
  onFolds?: (state: FoldState) => void;
  /** Set to a function that opens everything, or with all open folds what lies below the first level. */
  toggleFolds?: React.MutableRefObject<(() => void) | null>;
}

export const BodyText: React.FC<BodyTextProps> = ({ text, json, openDepth, wrap, onFolds, toggleFolds }) => {
  const { t } = useTranslation();
  // The editor's own line ends: other ones would look like a change of the text to it.
  const value = useMemo(() => text.replace(/\r\n?/g, "\n"), [text]);
  const foldable = useMemo(() => Boolean(json) && jsonFolds(value, 1).length > 0, [json, value]);
  const view = useRef<EditorView | null>(null);
  const cb = useRef(onFolds);
  cb.current = onFolds;
  const canFold = useRef(foldable);
  canFold.current = foldable;
  const report = useCallback((v: EditorView) => cb.current?.(foldedRanges(v.state).size ? "folded" : canFold.current ? "open" : "none"), []);
  const extensions = useMemo(
    () =>
      json
        ? [
            EditorView.updateListener.of((u) => {
              if (u.transactions.length) report(u.view);
            }),
            codeFolding({
              preparePlaceholder: (state, range) =>
                t(state.sliceDoc(range.from - 1, range.from) === "[" ? "db.json.items" : "db.json.fields", { count: jsonEntryCount(state.sliceDoc(range.from, range.to)) }),
              placeholderDOM: (_view, onclick, label: string) => {
                const el = document.createElement("span");
                el.className = "cm-foldPlaceholder";
                el.textContent = label;
                el.title = t("api.view.unfold");
                el.onclick = onclick;
                return el;
              },
            }),
          ]
        : undefined,
    [json, t, report]
  );
  const onCreate = useCallback(
    (v: EditorView) => {
      view.current = v;
      if (json && openDepth !== undefined) foldAt(v, openDepth);
    },
    [json, openDepth]
  );
  useEffect(() => {
    if (view.current) report(view.current);
  }, [foldable, report]);
  useEffect(() => {
    if (!toggleFolds) return;
    toggleFolds.current = () => {
      const v = view.current;
      if (v && !unfoldAll(v)) foldAt(v, 1);
    };
    return () => {
      toggleFolds.current = null;
      cb.current?.("none");
    };
  }, [toggleFolds]);
  return <CodeEditor className="api-resp-code" language={json ? "json" : "text"} value={value} readOnly wrap={wrap} extensions={extensions} onCreate={onCreate} />;
};
