import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { backend } from "./backend";
import { db } from "./db";
import { confirmAsk } from "../utils/confirm";
import { editorText, fingerprint, reconcile, savePath, type Draft, type DraftFile } from "../utils/dbFile";

interface Options {
  /** Read once, on mount. */
  initial: Draft;
  onChange: (draft: Draft) => void;
  onToast: (msg: string) => void;
  openTitle: string;
  openExtensions: string[];
  saveTitle: string;
  defaultName: string;
  saveFilter: { name: string; extensions: string[] };
}

/** The text of a query editor and the file it was opened from or saved to (SQL editor, MongoDB shell). */
export function useDbFile({ initial, onChange, onToast, openTitle, openExtensions, saveTitle, defaultName, saveFilter }: Options) {
  const { t } = useTranslation();
  const [text, setText] = useState(initial.text);
  /** Plain Save writes back to it without asking. */
  const [file, setFile] = useState<DraftFile | null>(initial.partial ? null : initial.file);
  const now = useRef({ text, file });
  now.current = { text, file };

  useEffect(() => onChange({ text, file }), [text, file, onChange]);

  // A restored draft: another editor (or program) may have changed its file since.
  useEffect(() => {
    const from = initial.file;
    if (!from) return;
    let alive = true;
    // Not when the user opened or saved a file (or, for a cut text, typed) in the meantime.
    const current = () => alive && (initial.partial ? !now.current.file && now.current.text === initial.text : now.current.file === from);
    void (async () => {
      let disk: string;
      try {
        disk = editorText(await db.readText(from.path));
      } catch (e) {
        // Moved or deleted: the draft stays as it is.
        if (alive) onToast(String(e));
        return;
      }
      if (!current()) return;
      let action = initial.partial ? "load" : reconcile(now.current.text, from.base, disk);
      if (action === "ask") {
        action = (await confirmAsk(t("db.file.changed", { path: from.path }))) ? "load" : "keep";
        if (!current()) return;
      }
      if (action === "load") setText(disk);
      setFile({ path: from.path, base: fingerprint(disk) });
    })();
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const openFile = async () => {
    const path = await backend.pickFile(openTitle, openExtensions);
    if (!path) return;
    try {
      const content = editorText(await db.readText(path));
      setText(content);
      setFile({ path, base: fingerprint(content) });
    } catch (e) {
      onToast(String(e));
    }
  };

  const writeTo = async (path: string | null) => {
    if (!path) return;
    const content = now.current.text;
    try {
      await backend.writeTextFile(path, content);
      setFile({ path, base: fingerprint(content) });
      onToast(t("db.file.saved", { path }));
    } catch (e) {
      onToast(String(e));
    }
  };

  const saveFile = async () => writeTo(await savePath(file?.path, () => backend.pickSavePath(saveTitle, defaultName, [saveFilter])));
  const saveAsFile = async () => writeTo(await backend.pickSavePath(t("db.file.saveAs"), file?.path ?? defaultName, [saveFilter]));

  return { text, setText, filePath: file?.path ?? null, openFile, saveFile, saveAsFile };
}
