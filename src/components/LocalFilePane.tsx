import React, { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { SyncLocalDirectory } from "./SftpSync";
import {
  ArrowUp,
  ArrowUpFromLine,
  ChevronRight,
  Download,
  FileImage,
  FileText,
  Folder,
  FolderOpen,
  HardDrive,
  Home,
  Loader2,
  Monitor,
  Music,
  RefreshCw,
  Video,
} from "lucide-react";
import { backend } from "../services/backend";
import { fmtSize, fmtTime, isDirLike, sortEntries, type RemoteEntry } from "../utils/sftpPaths";
import { EntryIcon } from "./FileExplorer";

/** Drag payload of local rows: dropped on the remote list, they upload. */
export const LOCAL_DRAG = "application/x-nexterm-local-rows";
/** Drag payload of remote rows: dropped on the local list, they download. */
export const REMOTE_DRAG = "application/x-nexterm-remote-rows";

export interface LocalDragItem {
  name: string;
  path: string;
  isDir: boolean;
}

const LAST_DIR_KEY = "nexterm.explorer.localDir";

/** The folder above `path` ("" = the drive list / root). */
export function localParent(path: string): string {
  const p = path.replace(/[\\/]+$/, "");
  const i = Math.max(p.lastIndexOf("\\"), p.lastIndexOf("/"));
  if (i < 0) return "";
  const parent = p.slice(0, i);
  if (!parent) return "/";
  // Windows: "C:" → "C:\" (drive root)
  if (/^[A-Za-z]:$/.test(parent)) return `${parent}\\`;
  return parent;
}

// ---- local folder tree -------------------------------------------------------

type TreeChildren = Map<string, RemoteEntry[] | null | string>;

interface TreeNodeProps {
  path: string;
  name: string;
  depth: number;
  cwd: string;
  expanded: Set<string>;
  children: TreeChildren;
  onToggle: (p: string) => void;
  onOpen: (p: string) => void;
  icon?: React.ReactNode;
}

const LocalTreeNode: React.FC<TreeNodeProps> = ({ path, name, depth, cwd, expanded, children, onToggle, onOpen, icon }) => {
  const { t } = useTranslation();
  const open = expanded.has(path);
  const kids = children.get(path);
  const list = Array.isArray(kids) ? sortEntries(kids.filter(isDirLike), "name", false) : [];
  const leaf = Array.isArray(kids) && list.length === 0;
  return (
    <>
      <div
        className={`fx-tree-row ${cwd === path ? "current" : ""}`}
        style={{ paddingLeft: 4 + depth * 14 }}
        title={path || t("explorer.drives")}
        onClick={() => onOpen(path)}
        onDoubleClick={() => onToggle(path)}
      >
        <button
          type="button"
          className={`fx-tree-twisty ${open ? "open" : ""} ${leaf ? "leaf" : ""}`}
          tabIndex={-1}
          onClick={(e) => {
            e.stopPropagation();
            onToggle(path);
          }}
        >
          {kids === null && open ? <Loader2 size={11} className="spin" /> : <ChevronRight size={12} />}
        </button>
        {icon ?? (open && !leaf ? <FolderOpen size={14} className="fx-tree-ico" /> : <Folder size={14} className="fx-tree-ico" />)}
        <span className="fx-tree-name">{name}</span>
      </div>
      {open && typeof kids === "string" && (
        <div className="fx-tree-error" style={{ paddingLeft: 22 + (depth + 1) * 14 }} title={kids}>
          {t("explorer.treeError")}
        </div>
      )}
      {open && list.map((k) => (
        <LocalTreeNode
          key={k.path}
          path={k.path}
          name={k.name}
          depth={depth + 1}
          cwd={cwd}
          expanded={expanded}
          children={children}
          onToggle={onToggle}
          onOpen={onOpen}
        />
      ))}
    </>
  );
};

// ---- known dir icons ---------------------------------------------------------

const KNOWN_ICON: Record<string, React.ReactNode> = {
  desktop: <Monitor size={14} className="fx-tree-ico" />,
  documents: <FileText size={14} className="fx-tree-ico" />,
  downloads: <Download size={14} className="fx-tree-ico" />,
  pictures: <FileImage size={14} className="fx-tree-ico" />,
  music: <Music size={14} className="fx-tree-ico" />,
  videos: <Video size={14} className="fx-tree-ico" />,
  home: <Home size={14} className="fx-tree-ico home" />,
};

// ---- main component ----------------------------------------------------------

interface Props {
  fallbackDir: string;
  connected: boolean;
  onUpload: (paths: string[]) => void;
  onDownloadDrop: (items: LocalDragItem[], dir: string) => void;
  onError: (e: unknown) => void;
}

export const LocalFilePane: React.FC<Props> = ({ fallbackDir, connected, onUpload, onDownloadDrop, onError }) => {
  const { t } = useTranslation();

  // Current directory and its listing
  const [cwd, setCwd] = useState<string | null>(null);
  const [entries, setEntries] = useState<RemoteEntry[]>([]);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [address, setAddress] = useState("");
  const [dropOver, setDropOver] = useState(false);
  const anchor = useRef<string | null>(null);
  const token = useRef(0);

  // Nav pane
  const [knownDirs, setKnownDirs] = useState<{ key: string; path: string }[]>([]);
  // Tree state: maps folder path → its direct subfolder entries (null=loading, string=error)
  const [treeChildren, setTreeChildren] = useState<TreeChildren>(new Map());
  const [treeExpanded, setTreeExpanded] = useState<Set<string>>(new Set());
  const treeChildrenRef = useRef(treeChildren);
  treeChildrenRef.current = treeChildren;
  const treePending = useRef(new Set<string>());

  const syncDir = React.useContext(SyncLocalDirectory);
  useEffect(() => {
    if (!syncDir) return;
    syncDir.current = cwd ?? "";
    return () => { syncDir.current = ""; };
  }, [cwd, syncDir]);

  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;

  // Load a directory listing into the main file list
  const load = useCallback(async (path: string, fallbackToDrives = false) => {
    const mine = ++token.current;
    try {
      const r = await backend.localListDir(path);
      if (mine !== token.current) return;
      setCwd(r.path);
      setAddress(r.path);
      setSelected(new Set());
      setEntries(
        [...r.entries].sort(
          (a, b) =>
            Number(b.kind === "dir") - Number(a.kind === "dir") ||
            a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" })
        )
      );
      try { localStorage.setItem(LAST_DIR_KEY, r.path); } catch { /* ok */ }
      // Also populate the tree for this folder (avoids a second round-trip).
      setTreeChildren((m) => new Map(m).set(r.path, r.entries.filter(isDirLike)));
    } catch (e) {
      if (mine !== token.current) return;
      if (fallbackToDrives) {
        void load("");
      } else {
        onErrorRef.current(e);
      }
    }
  }, []);

  // Fetch subfolders for the tree
  const treeFetch = useCallback((path: string) => {
    if (treePending.current.has(path) || treeChildrenRef.current.has(path)) return;
    treePending.current.add(path);
    setTreeChildren((m) => new Map(m).set(path, null));
    backend.localListDir(path)
      .then((r) => setTreeChildren((m) => new Map(m).set(path, r.entries.filter(isDirLike))))
      .catch((e) => setTreeChildren((m) => new Map(m).set(path, String(e))))
      .finally(() => treePending.current.delete(path));
  }, []);

  const treeToggle = (path: string) => {
    const open = treeExpanded.has(path);
    setTreeExpanded((s) => {
      const next = new Set(s);
      if (open) next.delete(path);
      else next.add(path);
      return next;
    });
    if (!open) treeFetch(path);
  };

  // Auto-expand tree down to cwd
  useEffect(() => {
    if (!cwd) return;
    // Build the chain of ancestor paths
    const chain: string[] = [];
    let p = localParent(cwd);
    while (p && p !== chain[chain.length - 1]) {
      chain.push(p);
      if (p === "" || p === "/" || /^[A-Za-z]:\\$/.test(p)) break;
      p = localParent(p);
    }
    setTreeExpanded((s) => {
      if (chain.every((x) => s.has(x))) return s;
      const next = new Set([...s, ...chain]);
      for (const x of chain) treeFetch(x);
      return next;
    });
    // For drive root listing, also auto-expand "" entry
    if (/^[A-Za-z]:\\$/.test(cwd) || cwd === "/") {
      setTreeExpanded((s) => { const n = new Set(s); n.add(""); return n; });
      treeFetch("");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [cwd]);

  // Seed the tree root on first render
  useEffect(() => {
    treeFetch("");
    backend.localKnownDirs().then(setKnownDirs).catch(() => setKnownDirs([]));
    let last = "";
    try { last = localStorage.getItem(LAST_DIR_KEY) ?? ""; } catch { /* ok */ }
    void load(last || fallbackDir || "", true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // ---- selection helpers
  const chosen = entries.filter((e) => selected.has(e.path));

  const click = (e: React.MouseEvent, entry: RemoteEntry) => {
    const from = anchor.current ? entries.findIndex((x) => x.path === anchor.current) : -1;
    if (e.shiftKey && from >= 0) {
      const to = entries.findIndex((x) => x.path === entry.path);
      setSelected(new Set(entries.slice(Math.min(from, to), Math.max(from, to) + 1).map((x) => x.path)));
      return;
    }
    anchor.current = entry.path;
    if (e.ctrlKey || e.metaKey) {
      setSelected((s) => { const n = new Set(s); if (!n.delete(entry.path)) n.add(entry.path); return n; });
    } else {
      setSelected(new Set([entry.path]));
    }
  };

  const openEntry = (entry: RemoteEntry) => {
    if (entry.kind === "dir") void load(entry.path);
    else void backend.openLocalPath(entry.path).catch((e) => onErrorRef.current(e));
  };

  // ---- drag
  const dragStart = (ev: React.DragEvent, entry: RemoteEntry) => {
    const rows = selected.has(entry.path) ? chosen : [entry];
    const items: LocalDragItem[] = rows.map((r) => ({ name: r.name, path: r.path, isDir: r.kind === "dir" }));
    ev.dataTransfer.setData(LOCAL_DRAG, JSON.stringify(items));
    ev.dataTransfer.effectAllowed = "copy";
  };

  const canDrop = (ev: React.DragEvent) => Boolean(cwd) && ev.dataTransfer.types.includes(REMOTE_DRAG);

  // ---- drives for the tree root
  const isWin = typeof navigator !== "undefined" && /windows/i.test(navigator.userAgent);
  const driveEntries = Array.isArray(treeChildren.get("")) ? (treeChildren.get("") as RemoteEntry[]) : [];

  return (
    <div className="fx-local">
      {/* toolbar */}
      <div className="fx-local-bar">
        <span className="fx-local-title">{t("explorer.local")}</span>
        <button type="button" className="fx-btn" title={t("sftp.up")} disabled={!cwd || cwd === ""} onClick={() => void load(localParent(cwd ?? ""))}>
          <ArrowUp size={14} />
        </button>
        <button type="button" className="fx-btn" title={t("sftp.refresh")} onClick={() => cwd !== null && void load(cwd)}>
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
        <button
          type="button"
          className="fx-cmd"
          title={t("explorer.uploadSelected")}
          disabled={!connected || !chosen.length}
          onClick={() => onUpload(chosen.map((x) => x.path))}
        >
          <ArrowUpFromLine size={14} /> {t("explorer.uploadShort")}
        </button>
      </div>

      {/* body: nav + file list */}
      <div className="fx-local-body">
        {/* nav pane */}
        <nav className="fx-local-nav">
          {/* Known dirs */}
          {knownDirs.length > 0 && (
            <div className="fx-nav-group">
              {knownDirs.map((kd) => (
                <button
                  key={kd.path}
                  type="button"
                  className={`fx-nav-item ${cwd === kd.path ? "current" : ""}`}
                  title={kd.path}
                  onClick={() => void load(kd.path)}
                >
                  {KNOWN_ICON[kd.key] ?? <Folder size={14} className="fx-tree-ico" />}
                  <span>{t(`explorer.knownDir.${kd.key}`, { defaultValue: kd.key })}</span>
                </button>
              ))}
            </div>
          )}

          {/* Drive tree */}
          <div className="fx-nav-title static">
            <HardDrive size={12} style={{ marginRight: 4 }} />
            {t("explorer.drives")}
          </div>
          <div className="fx-tree">
            {isWin ? (
              <>
                {driveEntries.map((drive) => (
                  <LocalTreeNode
                    key={drive.path}
                    path={drive.path}
                    name={drive.name}
                    depth={0}
                    cwd={cwd ?? ""}
                    expanded={treeExpanded}
                    children={treeChildren}
                    onToggle={treeToggle}
                    onOpen={(p) => void load(p)}
                    icon={<HardDrive size={14} className="fx-tree-ico root" />}
                  />
                ))}
                {treeChildren.get("") === null && (
                  <div className="fx-tree-row" style={{ paddingLeft: 18 }}>
                    <Loader2 size={11} className="spin" />
                  </div>
                )}
              </>
            ) : (
              <LocalTreeNode
                path="/"
                name="/"
                depth={0}
                cwd={cwd ?? ""}
                expanded={treeExpanded}
                children={treeChildren}
                onToggle={treeToggle}
                onOpen={(p) => void load(p)}
                icon={<HardDrive size={14} className="fx-tree-ico root" />}
              />
            )}
          </div>
        </nav>

        {/* splitter between nav and file list (fixed, not resizable for now) */}
        <div className="fx-local-navsplit" />

        {/* file list */}
        <div
          className={`fx-local-list ${dropOver ? "drop-over" : ""}`}
          onDragOver={(e) => {
            if (!canDrop(e)) return;
            e.preventDefault();
            e.dataTransfer.dropEffect = "copy";
            setDropOver(true);
          }}
          onDragLeave={() => setDropOver(false)}
          onDrop={(e) => {
            setDropOver(false);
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
              draggable={Boolean(cwd)}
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
          {cwd !== null && !entries.length && cwd !== "" && (
            <div className="fx-local-empty">{t("explorer.emptyFolder")}</div>
          )}
        </div>
      </div>
    </div>
  );
};
