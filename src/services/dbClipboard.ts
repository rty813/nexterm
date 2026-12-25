import type { GridClipboard } from "../utils/dbGrid";
import { backend } from "./backend";

/** The last single cell copied in this window. Its text goes out unquoted, so line
 * breaks, tabs or quotes in it would otherwise be read as TSV when pasted back. */
let copiedCell: string | undefined;

const lines = (s: string) => s.replace(/\r\n/g, "\n");

/** Marks clipboard content that is still the last copied cell, with its original line breaks.
 * HTML means a later copy (cells go out as text only), such as SQL NULL from another window. */
export function withCopiedCell(data: GridClipboard): GridClipboard {
  return !data.html && copiedCell !== undefined && lines(data.paste) === lines(copiedCell) ? { ...data, cell: copiedCell } : data;
}

/** Only SQL NULLs and a single empty cell need a second clipboard format. */
export async function writeGridClipboard({ paste, html, cell }: GridClipboard): Promise<void> {
  copiedCell = cell;
  if (!html) return backend.writeClipboard(paste);
  await navigator.clipboard.write([new ClipboardItem({
    "text/plain": new Blob([paste], { type: "text/plain" }),
    "text/html": new Blob([html], { type: "text/html" }),
  })]);
}

/** The context menu has no paste event. Read both formats from the same item
 * when text alone is ambiguous. A new copy during the read cancels the paste. */
export async function readGridClipboard(): Promise<GridClipboard> {
  const paste = await backend.readClipboard();
  if (paste && !paste.includes("NULL")) return withCopiedCell({ paste });
  const [item] = await navigator.clipboard.read();
  if (!item) return { paste: "" };
  const read = async (type: string) => item.types.includes(type) ? (await item.getType(type)).text() : "";
  const [text, html] = await Promise.all([read("text/plain"), read("text/html")]);
  if (lines(text) !== lines(paste)) throw new Error("Clipboard changed");
  return withCopiedCell({ paste: text, html });
}
