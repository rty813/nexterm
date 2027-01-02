import { EditorView } from "@codemirror/view";

/**
 * Caret and search panel colours shared by the CodeMirror editors (SQL / mongosh, API bodies and
 * scripts). CodeMirror is never told whether the app theme is dark, so anything not coloured here
 * keeps its defaults for light editors: a black caret, white inputs and light grey buttons.
 */
export const editorChrome = EditorView.theme({
  // drawSelection() hides the native caret and paints its own, which `caret-color` does not reach.
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--fg-strong)" },
  ".cm-panels": { backgroundColor: "var(--bg-panel)", color: "var(--fg-primary)" },
  ".cm-panels-top": { borderBottom: "1px solid var(--border-subtle)" },
  ".cm-panels-bottom": { borderTop: "1px solid var(--border-subtle)" },
  ".cm-textfield": {
    backgroundColor: "var(--bg-app)",
    border: "1px solid var(--border-strong)",
    borderRadius: "var(--r-xs)",
    color: "var(--fg-strong)",
  },
  ".cm-textfield:focus": { borderColor: "var(--accent)", outline: "none" },
  ".cm-textfield::placeholder": { color: "var(--fg-muted)" },
  ".cm-button": {
    backgroundColor: "var(--bg-hover)",
    backgroundImage: "none",
    border: "1px solid var(--border-strong)",
    borderRadius: "var(--r-xs)",
    color: "var(--fg-strong)",
  },
  ".cm-button:hover": { backgroundColor: "var(--bg-active)" },
  ".cm-button:active": { backgroundColor: "var(--bg-selected)", backgroundImage: "none" },
  ".cm-panel.cm-search [name=close]": { color: "var(--fg-primary)" },
  ".cm-panel.cm-search input[type=checkbox]": { accentColor: "var(--accent)" },
});
