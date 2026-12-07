import React, { useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowDownUp,
  ChevronDown,
  ChevronRight,
  Columns2,
  Copy,
  Edit2,
  Folder,
  History,
  KeyRound,
  LayoutList,
  Play,
  Plus,
  Save,
  Search,
  Trash2,
  X,
} from "lucide-react";
import {
  buildSessionTree,
  groupNameError,
  remapGroupPath,
  renamedGroupPath,
  type SessionSortMode,
  type SessionTreeNode,
  type SessionUsage,
} from "../utils/sessionTree";
import type { SessionConfig } from "../types/domain";
import { ProtocolBadge } from "./ProtocolBadge";
import { NodeMark } from "./NodeMark";
import { sessionTargetSummary } from "../utils/sessionSummary";
import { compactMenu, useContextMenu } from "./ContextMenu";
import { SESSION_MIME } from "./TabBar";
import { PluginSessionSources } from "./PluginSessions";
import { AdbDeviceSource } from "./AdbDevices";
import { plugins } from "../plugins/platform";

/** Tabs of a saved session open in this window: how many, and the best status among them. */
export interface SessionOpenState {
  count: number;
  status: "connected" | "connecting" | "error" | "disconnected";
}

interface SessionSidebarProps {
  sessions: SessionConfig[];
  selectedSessionId: string | null;
  onSelectSession: (id: string) => void;
  /** Open a new connection of the session. */
  onOpenSession: (session: SessionConfig) => void;
  /** Bring up the session's open tab. */
  onFocusSession: (session: SessionConfig) => void;
  onFocusPluginSession: (key: string) => boolean;
  openState: Record<string, SessionOpenState>;
  /** Saved sessions, most recently opened first. */
  recentIds: string[];
  quickHistory: string[];
  onQuickConnect: (raw: string) => void;
  /** Open the session editor prefilled from a quick connect address, to save it as a new session. */
  onSaveQuickConnect: (raw: string) => void;
  /** Drop an address from the quick connect history. */
  onForgetQuickConnect: (raw: string) => void;
  recentOpen: boolean;
  onToggleRecent: () => void;
  onOpenInSplit: (session: SessionConfig) => void;
  onCreateSession: () => void;
  onEditSession: (session: SessionConfig) => void;
  /** Open the session form prefilled with `session`, as a new session (ADB devices). */
  onNewSessionFrom?: (session: SessionConfig) => void;
  /** Mirror the screen of a device in the ADB device list. */
  onAdbMirror?: (serial: string, label: string) => void;
  onDuplicateSession: (session: SessionConfig) => void;
  onDeleteSession: (session: SessionConfig) => void;
  onOpenManager: () => void;
  onOpenCredentials: () => void;
  sortMode: SessionSortMode;
  usage: SessionUsage;
  onChangeSort: (mode: SessionSortMode) => void;
  /** Show action buttons when hovering over a session row (default true). */
  showHoverActions?: boolean;
  /** Group menu: new session in the group. */
  onNewSessionInGroup?: (group: string) => void;
  /** Rename: move group `from` (with its subgroups) to `to`; false when it did not happen. */
  onRelocateGroup?: (from: string, to: string) => Promise<boolean>;
  /** Group menu: pick another parent for the group. */
  onMoveGroup?: (group: string) => void;
  /** Group menu: drop the group, its sessions and subgroups move up one level. */
  onDissolveGroup?: (group: string) => void;
  /** Group menu: delete the group with its sessions. */
  onDeleteGroup?: (group: string) => void;
}

const SORT_MODES: SessionSortMode[] = ["default", "name", "recent", "frequent"];

export const SessionSidebar: React.FC<SessionSidebarProps> = ({
  sessions,
  selectedSessionId,
  onSelectSession,
  onOpenSession,
  onFocusSession,
  onFocusPluginSession,
  openState,
  recentIds,
  quickHistory,
  onQuickConnect,
  onSaveQuickConnect,
  onForgetQuickConnect,
  recentOpen,
  onToggleRecent,
  onOpenInSplit,
  onCreateSession,
  onEditSession,
  onNewSessionFrom,
  onAdbMirror,
  onDuplicateSession,
  onDeleteSession,
  onOpenManager,
  onOpenCredentials,
  sortMode,
  usage,
  onChangeSort,
  showHoverActions = true,
  onNewSessionInGroup,
  onRelocateGroup,
  onMoveGroup,
  onDissolveGroup,
  onDeleteGroup,
}) => {
  const { t } = useTranslation();
  const openMenu = useContextMenu();
  const [filter, setFilter] = useState("");
  const [collapsedPaths, setCollapsedPaths] = useState<Record<string, boolean>>({});
  /** The group being renamed in place, and the typed name. */
  const [renaming, setRenaming] = useState<{ path: string; name: string } | null>(null);
  const renameError = renaming ? groupNameError(renaming.name) : null;

  // Enter, then the blur caused by a merge question, must not rename twice.
  const committing = useRef(false);
  const commitRename = async () => {
    if (!renaming || !onRelocateGroup || committing.current) return;
    const { path, name } = renaming;
    if (groupNameError(name)) return;
    const to = renamedGroupPath(path, name);
    committing.current = true;
    let done = to === path;
    try {
      if (!done) done = await onRelocateGroup(path, to);
    } finally {
      committing.current = false;
    }
    if (done) {
      setRenaming(null);
      // Keep the folders folded as they were.
      if (to !== path) {
        setCollapsedPaths((prev) =>
          Object.fromEntries(Object.entries(prev).map(([key, value]) => [remapGroupPath(key, path, to), value]))
        );
      }
    }
  };

  const tree = useMemo(
    () => buildSessionTree(sessions, filter, sortMode, usage),
    [sessions, filter, sortMode, usage]
  );

  const recent = useMemo(
    () =>
      recentIds
        .slice(0, 5)
        .map((id) => sessions.find((s) => s.id === id))
        .filter((s): s is SessionConfig => Boolean(s)),
    [recentIds, sessions]
  );

  const toggleFolder = (fullPath: string) => {
    setCollapsedPaths((prev) => ({
      ...prev,
      [fullPath]: !prev[fullPath],
    }));
  };

  const renderNode = (node: SessionTreeNode, depth: number): React.ReactNode => {
    if (node.kind === "folder") {
      const isCollapsed = Boolean(collapsedPaths[node.fullPath]) && !filter.trim();
      const isRenaming = renaming?.path === node.fullPath;
      const startRename = () => onRelocateGroup && setRenaming({ path: node.fullPath, name: node.name });
      return (
        <div key={`folder-${node.fullPath}`} className="tree-folder-block">
          <div
            className="tree-folder-row"
            style={{ paddingLeft: `${8 + depth * 14}px` }}
            tabIndex={0}
            title={node.fullPath.split(">").join(" › ")}
            onClick={() => !isRenaming && toggleFolder(node.fullPath)}
            onKeyDown={(e) => {
              if (isRenaming || e.target !== e.currentTarget) return;
              if (e.key === "F2") {
                e.preventDefault();
                startRename();
              } else if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                toggleFolder(node.fullPath);
              }
            }}
            onContextMenu={(e) => {
              if (isRenaming) return;
              const path = node.fullPath;
              openMenu(
                e,
                compactMenu([
                  onNewSessionInGroup && { label: t("sidebar.group.newSession"), onClick: () => onNewSessionInGroup(path) },
                  { type: "separator" },
                  onRelocateGroup && { label: t("sidebar.group.rename"), shortcut: "F2", onClick: startRename },
                  onMoveGroup && { label: t("sidebar.group.move"), onClick: () => onMoveGroup(path) },
                  onDissolveGroup && { label: t("sidebar.group.dissolve"), onClick: () => onDissolveGroup(path) },
                  onDeleteGroup && { label: t("sidebar.group.delete"), danger: true, onClick: () => onDeleteGroup(path) },
                  { type: "separator" },
                  { label: t("sidebar.manager"), onClick: onOpenManager },
                ])
              );
            }}
          >
            {isCollapsed ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
            <Folder size={13} className="folder-icon" />
            {isRenaming ? (
              <input
                autoFocus
                className={`folder-rename-input ${renameError ? "invalid" : ""}`}
                value={renaming.name}
                title={renameError ? t(`sidebar.group.error.${renameError}`) : t("sidebar.group.renameHint")}
                onFocus={(e) => e.currentTarget.select()}
                onClick={(e) => e.stopPropagation()}
                onChange={(e) => setRenaming({ path: node.fullPath, name: e.target.value })}
                onKeyDown={(e) => {
                  e.stopPropagation();
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void commitRename();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    setRenaming(null);
                  }
                }}
                onBlur={() => {
                  // Leaving the field with a valid name keeps it, like Explorer; an invalid one is dropped.
                  if (groupNameError(renaming.name)) setRenaming(null);
                  else void commitRename();
                }}
              />
            ) : (
              <span className="folder-name">{node.name}</span>
            )}
            <span className="folder-badge">{node.sessionCount}</span>
          </div>
          {!isCollapsed && (
            <div className="tree-folder-children">
              {node.children.map((child) => renderNode(child, depth + 1))}
            </div>
          )}
        </div>
      );
    }

    return renderSession(node.session, depth, node.session.id);
  };

  /** Double-click / Enter / Play: switch to the open tab if there is one; Ctrl opens another. */
  const activate = (s: SessionConfig, forceNew: boolean) => {
    if (!forceNew && openState[s.id]) onFocusSession(s);
    else onOpenSession(s);
  };

  const renderSession = (s: SessionConfig, depth: number, key: string): React.ReactNode => {
    const isSelected = s.id === selectedSessionId;
    const open = openState[s.id];
    const subtext = sessionTargetSummary(s);
    const used = usage[s.id];
    const usedText = used
      ? t("sidebar.usedInfo", { count: used.count, time: new Date(used.lastUsed).toLocaleString() })
      : t("sidebar.neverUsed");

    return (
      <div
        key={key}
        className={`tree-session-row ${isSelected ? "selected" : ""} ${open ? "is-open" : ""}`}
        style={{ paddingLeft: `${14 + depth * 14}px` }}
        tabIndex={0}
        draggable
        onDragStart={(e) => {
          e.dataTransfer.setData(SESSION_MIME, s.id);
          e.dataTransfer.effectAllowed = "copy";
        }}
        onClick={() => onSelectSession(s.id)}
        onDoubleClick={(e) => activate(s, e.ctrlKey || e.metaKey)}
        onKeyDown={(e) => {
          if (e.key === "Enter") activate(s, e.ctrlKey || e.metaKey);
        }}
        onContextMenu={(e) => {
          onSelectSession(s.id);
          openMenu(e, [
            ...(open ? [{ label: t("sidebar.switchToTab"), onClick: () => onFocusSession(s) }] : []),
            { label: open ? t("sidebar.connectAnother") : t("sidebar.connectTab"), onClick: () => onOpenSession(s) },
            { label: t("sidebar.openSplit"), onClick: () => onOpenInSplit(s) },
            { type: "separator" },
            { label: t("sidebar.edit"), onClick: () => onEditSession(s) },
            { label: t("sidebar.duplicate"), onClick: () => onDuplicateSession(s) },
            { label: t("sidebar.delete"), danger: true, onClick: () => onDeleteSession(s) },
            { type: "separator" },
            { label: t("sidebar.manager"), onClick: onOpenManager },
          ]);
        }}
        title={`${open ? t("sidebar.openHint", { count: open.count }) : t("sidebar.doubleClickHint")} (${subtext})\n${usedText}`}
      >
        <span className="session-icon">
          <ProtocolBadge protocol={s.protocol} db={s.db} size={13} />
          {open && <span className={`session-open-dot status-${open.status}`} />}
          {s.node && <NodeMark node={s.node} corner="top" />}
        </span>
        <div className="session-row-text">
          <span className="session-row-label">{s.label}</span>
          <span className="session-row-sub">{subtext}</span>
        </div>
        {showHoverActions && (
          <div className="session-row-actions" onClick={(e) => e.stopPropagation()}>
            <button
              type="button"
              className="icon-btn-xs"
              title={open ? t("sidebar.switchToTabHint") : t("sidebar.connectTab")}
              onClick={(e) => activate(s, e.ctrlKey || e.metaKey)}
            >
              <Play size={11} />
            </button>
            <button
              type="button"
              className="icon-btn-xs"
              title={t("sidebar.openSplit")}
              onClick={() => onOpenInSplit(s)}
            >
              <Columns2 size={11} />
            </button>
            <button
              type="button"
              className="icon-btn-xs"
              title={t("sidebar.edit")}
              onClick={() => onEditSession(s)}
            >
              <Edit2 size={11} />
            </button>
            <button
              type="button"
              className="icon-btn-xs"
              title={t("sidebar.duplicate")}
              onClick={() => onDuplicateSession(s)}
            >
              <Copy size={11} />
            </button>
            <button
              type="button"
              className="icon-btn-xs danger-hover"
              title={t("sidebar.delete")}
              onClick={() => onDeleteSession(s)}
            >
              <Trash2 size={11} />
            </button>
          </div>
        )}
      </div>
    );
  };

  return (
    <aside className={`session-sidebar${showHoverActions ? "" : " no-hover-actions"}`}>
      <div className="sidebar-header">
        <span className="sidebar-title">
          {t("sidebar.title")} ({sessions.length + plugins.sessionSources().reduce((total, source) => total + source.catalog.items.length, 0)})
        </span>
        <button
          type="button"
          className={`icon-btn-xs ${sortMode !== "default" ? "active" : ""}`}
          title={`${t("sidebar.sortBy")}：${t(`sidebar.sort.${sortMode}`)}`}
          onClick={(e) =>
            openMenu(
              e,
              SORT_MODES.map((m) => ({ label: t(`sidebar.sort.${m}`), checked: sortMode === m, onClick: () => onChangeSort(m) }))
            )
          }
        >
          <ArrowDownUp size={13} />
        </button>
        <button
          type="button"
          className="icon-btn-xs"
          onClick={onOpenManager}
          title={t("sidebar.manager")}
        >
          <LayoutList size={13} />
        </button>
        <button
          type="button"
          className="icon-btn-xs"
          onClick={onOpenCredentials}
          title={t("credentials.title")}
        >
          <KeyRound size={13} />
        </button>
        <button
          type="button"
          className="btn-primary btn-xs"
          onClick={onCreateSession}
          title={t("toolbar.newSession")}
        >
          <Plus size={12} /> {t("sidebar.newBtn")}
        </button>
      </div>

      <div className="sidebar-search">
        <Search size={13} className="muted-icon" />
        <input
          type="text"
          placeholder={t("sidebar.searchPlaceholder")}
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
        />
      </div>

      <div className="sidebar-tree">
        {!filter.trim() && (recent.length > 0 || quickHistory.length > 0) && (
          <div className="tree-folder-block sidebar-recent">
            <div className="tree-folder-row" style={{ paddingLeft: "8px" }} onClick={onToggleRecent}>
              {recentOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
              <History size={13} className="recent-icon" />
              <span className="folder-name">{t("sidebar.recent")}</span>
            </div>
            {recentOpen && (
              <div className="tree-folder-children">
                {recent.map((s) => renderSession(s, 1, `recent-${s.id}`))}
                {quickHistory.slice(0, 3).map((raw) => (
                  <div
                    key={`qh-${raw}`}
                    className="tree-session-row quick-history-row"
                    style={{ paddingLeft: "28px" }}
                    tabIndex={0}
                    title={t("sidebar.quickHistoryHint")}
                    onDoubleClick={() => onQuickConnect(raw)}
                    onKeyDown={(e) => e.key === "Enter" && onQuickConnect(raw)}
                    onContextMenu={(e) =>
                      openMenu(e, [
                        { label: t("sidebar.connectTab"), onClick: () => onQuickConnect(raw) },
                        { type: "separator" },
                        { label: t("sidebar.saveQuick"), onClick: () => onSaveQuickConnect(raw) },
                        { label: t("sidebar.forgetQuick"), danger: true, onClick: () => onForgetQuickConnect(raw) },
                      ])
                    }
                  >
                    <span className="session-icon">
                      <History size={13} className="muted-icon" />
                    </span>
                    <div className="session-row-text">
                      <span className="session-row-label mono">{raw}</span>
                      <span className="session-row-sub">{t("sidebar.quickConnected")}</span>
                    </div>
                    {showHoverActions && (
                      <div className="session-row-actions" onClick={(e) => e.stopPropagation()}>
                        <button type="button" className="icon-btn-xs" title={t("sidebar.connectTab")} onClick={() => onQuickConnect(raw)}>
                          <Play size={11} />
                        </button>
                        <button type="button" className="icon-btn-xs" title={t("sidebar.saveQuick")} onClick={() => onSaveQuickConnect(raw)}>
                          <Save size={11} />
                        </button>
                        <button type="button" className="icon-btn-xs danger-hover" title={t("sidebar.forgetQuick")} onClick={() => onForgetQuickConnect(raw)}>
                          <X size={11} />
                        </button>
                      </div>
                    )}
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
        {tree.length === 0 && !plugins.sessionSources().length ? (
          <div className="sidebar-empty">{t("sidebar.empty")}</div>
        ) : (
          tree.map((node) => renderNode(node, 0))
        )}
        <AdbDeviceSource filter={filter} sessions={sessions} onOpen={onOpenSession} onSave={(s) => (onNewSessionFrom ?? onEditSession)(s)} onMirror={onAdbMirror} />
        <PluginSessionSources filter={filter} selectedId={selectedSessionId} onSelect={onSelectSession} openState={openState} onFocus={onFocusPluginSession} />
      </div>

    </aside>
  );
};
