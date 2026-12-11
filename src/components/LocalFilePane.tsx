import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowUp, ArrowUpFromLine, HardDrive, RefreshCw } from "lucide-react";
import { backend } from "../services/backend";
import { fmtSize, fmtTime, type RemoteEntry } from "../utils/sftpPaths";
import { EntryIcon } from "./FileExplorer";

/** Drag payload of local rows (JSON `LocalDragItem[]`): dropped on the remote list, they upload. */
export const LOCAL_DRAG = "application/x-nexterm-local-rows";
/** Drag payload of remote rows (JSON `LocalDragItem[]`): dropped on the local list, they download. */
export const REMOTE_DRAG = "application/x-nexterm-remote-rows";

export interface LocalDragItem {
  name: string;
  path: string;
  isDir: boolean;
}

const LAST_DIR_KEY = "nexterm.explorer.localDir";

/** The folder above `path` ("" = the drive list). */
export function localParent(path: string): string {
  const p = path.replace(/[\\/]+$/, "");
  const i = Math.max(p.lastIndexOf("\\"), p.lastIndexOf("/"));
  if (i < 0) return "";
  const parent = p.slice(0, i);
  if (!parent) return "/";
  return /^[A-Za-z]:$/.test(parent) ? `${parent}\\` : parent;
}

interface Props {
  /** Folder to show first when none was remembered. */
  fallbackDir: string;
  connected: boolean;
  onUpload: (paths: string[]) => void;
  onDownloadDrop: (items: LocalDragItem[], dir: string) => void;
  onError: (e: unknown) => void;
}

/** The computer's side of the two-pane file manager: a plain folder list that sends files across by drag or button. */
export const LocalFilePane: React.FC<Props> = ({ fallbackDir, connected, onUpload, onDownloadDrop, onError }) => {
  const { t } = useTranslation();
  const [cwd, setCwd] = useState<string | null>(null);
  const [entries, setEntries] = useState<RemoteEntry[]>([]);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [address, setAddress] = useState("");
  const [over, setOver] = useState(false);
  const anchor = useRef<string | null>(null);
  const token = useRef(0);
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;

  const load = useCallback(async (path: string, fallbackToDrives = false) => {
    const mine = ++token.current;
    try {
      const r = await backend.localListDir(path);
      if (mine !== token.current) return;
      setCwd(r.path);
      setAddress(r.path);
      setSelected(new Set());
      // Folders first, then by name.
      setEntries(
        [...r.entries].sort(
          (a, b) => Number(b.kind === "dir") - Number(a.kind === "dir") || a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" })
        )
      );
      try {
        localStorage.setItem(LAST_DIR_KEY, r.path);
      } catch {
        /* storage unavailable */
      }
    } catch (e) {
      if (mine !== token.current) return;
      // The remembered folder is gone: show the drives instead of an empty pane.
      if (fallbackToDrives) void load("");
      else onErrorRef.current(e);
    }
  }, []);

  useEffect(() => {
    let last = "";
    try {
      last = localStorage.getItem(LAST_DIR_KEY) ?? "";
    } catch {
      /* storage unavailable */
    }
    void load(last || fallbackDir || "", true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const chosen = useMemo(() => entries.filter((e) => selected.has(e.path)), [entries, selected]);

  const click = (e: React.MouseEvent, entry: RemoteEntry) => {
    const from = anchor.current ? entries.findIndex((x) => x.path === anchor.current) : -1;
    if (e.shiftKey && from >= 0) {
      const to = entries.findIndex((x) => x.path === entry.path);
      setSelected(new Set(entries.slice(Math.min(from, to), Math.max(from, to) + 1).map((x) => x.path)));
      return;
    }
    anchor.current = entry.path;
    if (e.ctrlKey || e.metaKey) {
      setSelected((s) => {
        const n = new Set(s);
        if (!n.delete(entry.path)) n.add(entry.path);
        return n;
      });
    } else setSelected(new Set([entry.path]));
  };

  const openEntry = (entry: RemoteEntry) => {
    if (entry.kind === "dir") void load(entry.path);
    else void backend.openLocalPath(entry.path).catch((e) => onErrorRef.current(e));
  };

  const dragStart = (ev: React.DragEvent, entry: RemoteEntry) => {
    const rows = selected.has(entry.path) ? chosen : [entry];
    const items: LocalDragItem[] = rows.map((r) => ({ name: r.name, path: r.path, isDir: r.kind === "dir" }));
    ev.dataTransfer.setData(LOCAL_DRAG, JSON.stringify(items));
    ev.dataTransfer.effectAllowed = "copy";
  };

  const canDrop = (ev: React.DragEvent) => Boolean(cwd) && ev.dataTransfer.types.includes(REMOTE_DRAG);

  return (
    <div className="fx-local">
      <div className="fx-local-bar">
        <span className="fx-local-title">{t("explorer.local")}</span>
        <button type="button" className="fx-btn" title={t("sftp.up")} disabled={cwd === ""} onClick={() => void load(localParent(cwd ?? ""))}>
          <ArrowUp size={14} />
        </button>
        <button type="button" className="fx-btn" title={t("explorer.drives")} onClick={() => void load("")}>
          <HardDrive size={14} />
        </button>
        <button type="button" className="fx-btn" title={t("sftp.refresh")} onClick={() => void load(cwd ?? "")}>
          <RefreshCw size={14} />
        </button>
        <input
          className="fx-local-address mono"
          value={address}
          spellCheck={false}
          placeholder={t("explorer.drives")}
          onChange={(e) => setAddress(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void load(address.trim());
            if (e.key === "Escape") setAddress(cwd ?? "");
          }}
          onFocus={(e) => e.currentTarget.select()}
        />
        <button type="button" className="fx-cmd" title={t("explorer.uploadSelected")} disabled={!connected || !chosen.length} onClick={() => onUpload(chosen.map((x) => x.path))}>
          <ArrowUpFromLine size={14} /> {t("explorer.uploadShort")}
        </button>
      </div>
      <div
        className={`fx-local-list ${over ? "drop-over" : ""}`}
        onDragOver={(e) => {
          if (!canDrop(e)) return;
          e.preventDefault();
          e.dataTransfer.dropEffect = "copy";
          setOver(true);
        }}
        onDragLeave={() => setOver(false)}
        onDrop={(e) => {
          setOver(false);
          if (!canDrop(e)) return;
          e.preventDefault();
          const raw = e.dataTransfer.getData(REMOTE_DRAG);
          if (raw && cwd) onDownloadDrop(JSON.parse(raw) as LocalDragItem[], cwd);
        }}
        onClick={(e) => e.target === e.currentTarget && setSelected(new Set())}
      >
        {entries.map((entry) => (
          <div
            key={entry.path}
            className={`fx-local-row ${selected.has(entry.path) ? "selected" : ""}`}
            draggable={cwd !== ""}
            onDragStart={(ev) => dragStart(ev, entry)}
            onClick={(e) => click(e, entry)}
            onDoubleClick={() => openEntry(entry)}
            title={entry.path}
          >
            <EntryIcon entry={entry} size={15} />
            <span className="fx-local-name">{entry.name}</span>
            <span className="fx-local-meta">{entry.kind === "dir" ? "" : fmtSize(entry.size)}</span>
            <span className="fx-local-meta fx-local-time">{fmtTime(entry.mtime)}</span>
          </div>
        ))}
        {cwd !== null && !entries.length && <div className="fx-local-empty">{t("explorer.emptyFolder")}</div>}
      </div>
    </div>
  );
};
