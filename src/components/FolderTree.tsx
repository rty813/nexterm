import React, { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronRight, Folder, FolderOpen, HardDrive, Home, Loader2 } from "lucide-react";
import { backend } from "../services/backend";
import { crumbs, isDirLike, sortEntries, type RemoteEntry } from "../utils/sftpPaths";

/** Subfolders of each listed folder (null while loading, an error text when it failed). */
type Children = Map<string, RemoteEntry[] | null | string>;

interface Props {
  paneId: string;
  /** Root's label (the server). */
  rootLabel: string;
  cwd: string;
  home: string;
  showHidden: boolean;
  /** Folder listing already on screen: used instead of listing it again. */
  current: { path: string; entries: RemoteEntry[] } | null;
  /** Bumped by refreshes and changes: drop cached listings. */
  version: number;
  onOpen: (path: string) => void;
  dropProps: (dir: string) => Record<string, unknown>;
  dropOver: string | null;
  onContextMenu: (e: React.MouseEvent, path: string) => void;
}

/**
 * The folder tree of the explorer's navigation pane: lazily lists each expanded folder,
 * opens the branch down to the current folder by itself, and highlights it.
 */
export const FolderTree: React.FC<Props> = ({ paneId, rootLabel, cwd, home, showHidden, current, version, onOpen, dropProps, dropOver, onContextMenu }) => {
  const { t } = useTranslation();
  const [children, setChildren] = useState<Children>(new Map());
  const [expanded, setExpanded] = useState<Set<string>>(new Set(["/"]));
  const pending = useRef(new Set<string>());
  const childrenRef = useRef(children);
  childrenRef.current = children;

  const setDirs = (path: string, value: RemoteEntry[] | null | string) => setChildren((m) => new Map(m).set(path, value));

  const fetch = useCallback(
    (path: string) => {
      if (pending.current.has(path) || childrenRef.current.has(path)) return;
      pending.current.add(path);
      setDirs(path, null);
      backend
        .sftpList(paneId, path)
        .then((l) => setDirs(path, l.entries.filter(isDirLike)))
        .catch((e) => setDirs(path, String(e)))
        .finally(() => pending.current.delete(path));
    },
    [paneId]
  );

  // A refresh, a new folder or a move: forget what was listed (expanded branches list again).
  useEffect(() => {
    setChildren(new Map());
    pending.current.clear();
  }, [version, paneId]);

  // The folder on screen: its subfolders come from the main listing.
  useEffect(() => {
    if (current) setDirs(current.path, current.entries.filter(isDirLike));
  }, [current]);

  // Open the branch down to the current folder.
  useEffect(() => {
    if (!cwd) return;
    const chain = crumbs(cwd).map((c) => c.path);
    setExpanded((s) => (chain.every((p) => s.has(p)) ? s : new Set([...s, ...chain])));
  }, [cwd]);

  // List every expanded folder that is not listed yet.
  useEffect(() => {
    for (const p of expanded) if (!children.has(p)) fetch(p);
  }, [expanded, children, fetch]);

  const toggle = (path: string) =>
    setExpanded((s) => {
      const next = new Set(s);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });

  // Keep the current folder in view.
  const rootRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    rootRef.current?.querySelector(".fx-tree-row.current")?.scrollIntoView({ block: "nearest" });
  }, [cwd, children]);

  const node = (path: string, name: string, depth: number, icon?: React.ReactNode): React.ReactNode => {
    const open = expanded.has(path);
    const kids = children.get(path);
    const list = Array.isArray(kids) ? sortEntries(kids.filter((k) => showHidden || !k.name.startsWith(".")), "name", false) : [];
    // Leaf once listed with no subfolders.
    const leaf = Array.isArray(kids) && list.length === 0;
    return (
      <React.Fragment key={path}>
        <div
          className={`fx-tree-row ${cwd === path ? "current" : ""} ${dropOver === path ? "drop" : ""} ${name.startsWith(".") ? "dim" : ""}`}
          style={{ paddingLeft: 4 + depth * 14 }}
          title={path}
          onClick={() => onOpen(path)}
          onDoubleClick={() => toggle(path)}
          onContextMenu={(e) => onContextMenu(e, path)}
          {...dropProps(path)}
        >
          <button
            type="button"
            className={`fx-tree-twisty ${open ? "open" : ""} ${leaf ? "leaf" : ""}`}
            tabIndex={-1}
            onClick={(e) => {
              e.stopPropagation();
              toggle(path);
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
        {open && list.map((k) => node(k.path, k.name, depth + 1))}
      </React.Fragment>
    );
  };

  return (
    <div className="fx-tree" ref={rootRef}>
      {home && home !== "/" && (
        <div
          className={`fx-tree-row ${cwd === home ? "current" : ""} ${dropOver === home ? "drop" : ""}`}
          style={{ paddingLeft: 4 }}
          title={home}
          onClick={() => onOpen(home)}
          onContextMenu={(e) => onContextMenu(e, home)}
          {...dropProps(home)}
        >
          <span className="fx-tree-twisty leaf" />
          <Home size={14} className="fx-tree-ico home" />
          <span className="fx-tree-name">{t("sftp.home")}</span>
        </div>
      )}
      {node("/", rootLabel, 0, <HardDrive size={14} className="fx-tree-ico root" />)}
    </div>
  );
};
