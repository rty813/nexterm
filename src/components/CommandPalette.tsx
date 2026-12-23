import React, { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowRight, Command, History, Search, SquareTerminal } from "lucide-react";
import type { ProtocolType, SessionConfig } from "../types/domain";
import { rankPaletteItems, type PaletteEntry } from "../utils/commandPalette";
import { looksLikeAddress, parseQuickConnectInput } from "../utils/quickConnect";
import { apiQuickInput } from "../utils/apiLinks";
import { nodeStore } from "../services/nodes";
import { sessionTargetSummary } from "../utils/sessionSummary";
import { ProtocolBadge } from "./ProtocolBadge";
import { useGitBashFound } from "../hooks/useGitBash";

export interface PaletteTab {
  paneId: string;
  title: string;
  protocol: ProtocolType;
  detail: string;
}

/** A session listed by a plugin's session source (e.g. a bastion host). */
export interface PalettePluginSession {
  pluginId: string;
  sourceId: string;
  itemId: string;
  label: string;
  /** Source title, group and description, shown dimmed. */
  detail: string;
  /** Searched besides the label. */
  keywords: string[];
}

export interface PaletteAction {
  id: string;
  label: string;
  shortcut?: string;
}

interface CommandPaletteProps {
  actions: PaletteAction[];
  sessions: SessionConfig[];
  /** Sessions from plugin session sources; listed only while searching. */
  pluginSessions: PalettePluginSession[];
  /** Saved session ids, most recently used first. */
  recentSessionIds: string[];
  tabs: PaletteTab[];
  quickHistory: string[];
  onRunAction: (id: string) => void;
  onOpenSession: (session: SessionConfig) => void;
  onOpenPluginSession: (session: PalettePluginSession) => void;
  onFocusTab: (paneId: string) => void;
  onOpenShell: (protocol: ProtocolType) => void;
  onQuickConnect: (raw: string) => void;
  /** `ran`: an item was run (it takes the focus); otherwise the palette was dismissed. */
  onClose: (ran: boolean) => void;
}

interface Item extends PaletteEntry {
  key: string;
  detail?: string;
  shortcut?: string;
  icon: React.ReactNode;
  run: () => void;
}

const SHELLS: ProtocolType[] = ["powershell", "cmd", "wsl", "gitbash"];

/**
 * One box for everything: switch to an open tab, open a saved session, start a shell,
 * connect to an address typed as in quick connect, or run any command. Typing ">"
 * first lists commands only.
 */
export const CommandPalette: React.FC<CommandPaletteProps> = ({
  actions,
  sessions,
  pluginSessions,
  recentSessionIds,
  tabs,
  quickHistory,
  onRunAction,
  onOpenSession,
  onOpenPluginSession,
  onFocusTab,
  onOpenShell,
  onQuickConnect,
  onClose,
}) => {
  const { t } = useTranslation();
  const gitBashFound = useGitBashFound();
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const listRef = useRef<HTMLDivElement | null>(null);

  const { items, best } = useMemo(() => {
    const commandsOnly = query.startsWith(">");
    const q = (commandsOnly ? query.slice(1) : query).trim();
    const out: Item[] = [];
    const done = (fn: () => void) => () => {
      onClose(true);
      fn();
    };

    if (!commandsOnly) {
      // An address typed as in the quick connect bar, or a URL / curl command for the API workbench.
      if ((looksLikeAddress(q) && parseQuickConnectInput(q, nodeStore.nodes)) || apiQuickInput(q, nodeStore.nodes)) {
        out.push({
          key: "connect",
          section: "connect",
          label: t("palette.connectTo", { target: q }),
          icon: <ArrowRight size={14} />,
          run: done(() => onQuickConnect(q)),
        });
      }
      for (const tab of tabs) {
        out.push({
          key: `tab-${tab.paneId}`, section: "tabs", label: tab.title, detail: tab.detail, keywords: [tab.detail],
          icon: <ProtocolBadge protocol={tab.protocol} size={14} />, run: done(() => onFocusTab(tab.paneId)),
        });
      }
      const recentRank = new Map(recentSessionIds.map((id, i) => [id, i]));
      const ordered = q
        ? sessions
        : [...sessions].filter((s) => recentRank.has(s.id)).sort((a, b) => recentRank.get(a.id)! - recentRank.get(b.id)!);
      for (const s of ordered) {
        const detail = [s.group, sessionTargetSummary(s)].filter(Boolean).join("  ");
        out.push({
          key: `s-${s.id}`, section: "sessions", label: s.label, detail, keywords: [s.host, s.group, s.username],
          recentRank: recentRank.get(s.id), icon: <ProtocolBadge protocol={s.protocol} db={s.db} files={s.files} size={14} />,
          run: done(() => onOpenSession(s)),
        });
      }
      if (q) {
        for (const p of pluginSessions) {
          out.push({
            key: `ps-${p.pluginId}:${p.sourceId}:${p.itemId}`, section: "sessions", label: p.label, detail: p.detail,
            keywords: p.keywords, icon: <ProtocolBadge protocol="ssh" size={14} />, run: done(() => onOpenPluginSession(p)),
          });
        }
      } else {
        for (const raw of quickHistory.slice(0, 5)) {
          out.push({ key: `qh-${raw}`, section: "sessions", label: raw, detail: t("palette.recentQuick"), icon: <History size={14} />, run: done(() => onQuickConnect(raw)) });
        }
      }
      for (const p of SHELLS) {
        if (p === "gitbash" && !gitBashFound) continue;
        const label = t(`palette.newShell.${p}`);
        out.push({ key: `sh-${p}`, section: "shells", label, keywords: [p], icon: <ProtocolBadge protocol={p} size={14} />, run: done(() => onOpenShell(p)) });
      }
    }
    for (const a of actions) {
      out.push({ key: `a-${a.id}`, section: "actions", label: a.label, keywords: [a.id], shortcut: a.shortcut, icon: <Command size={13} />, run: done(() => onRunAction(a.id)) });
    }

    return rankPaletteItems(out, q, commandsOnly);
  }, [query, actions, sessions, pluginSessions, recentSessionIds, tabs, quickHistory, t, onClose, onQuickConnect, onFocusTab, onOpenSession, onOpenPluginSession, onOpenShell, onRunAction, gitBashFound]);

  useEffect(() => {
    if (index === 0) listRef.current?.scrollTo(0, 0);
    else listRef.current?.querySelector<HTMLElement>(`[data-index="${index}"]`)?.scrollIntoView({ block: "nearest" });
  }, [index, query]);

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "ArrowDown" || (e.key === "Tab" && !e.shiftKey)) {
      e.preventDefault();
      setIndex((i) => (items.length ? (i + 1) % items.length : 0));
    } else if (e.key === "ArrowUp" || (e.key === "Tab" && e.shiftKey)) {
      e.preventDefault();
      setIndex((i) => (items.length ? (i - 1 + items.length) % items.length : 0));
    } else if (e.key === "Enter") {
      e.preventDefault();
      items[index]?.run();
    } else if (e.key === "Escape") {
      e.preventDefault();
      onClose(false);
    }
  };

  return (
    <div className="palette-backdrop" onMouseDown={() => onClose(false)}>
      <div className="palette" role="dialog" aria-label={t("palette.title")} onMouseDown={(e) => e.stopPropagation()}>
        <div className="palette-input">
          <Search size={15} />
          <input
            autoFocus
            value={query}
            placeholder={t("palette.placeholder")}
            onChange={(e) => {
              setQuery(e.target.value);
              setIndex(0);
            }}
            onKeyDown={onKeyDown}
            spellCheck={false}
            role="combobox"
            aria-expanded="true"
            aria-controls="palette-list"
            aria-activedescendant={items[index] ? `palette-item-${index}` : undefined}
          />
        </div>
        <div className="palette-list" id="palette-list" role="listbox" ref={listRef}>
          {items.length === 0 && (
            <div className="palette-empty">
              <SquareTerminal size={16} />
              {t("palette.empty")}
            </div>
          )}
          {items.map((item, i) => {
            const previous = items[i - 1];
            const showHeader = previous ? previous === best || previous.section !== item.section : item.section !== "connect";
            return (
              <React.Fragment key={item.key}>
                {showHeader && (
                  <div className="palette-section">
                    {item === best && `${t("palette.bestMatch")} · `}{t(`palette.section.${item.section}`)}
                  </div>
                )}
                <div
                  id={`palette-item-${i}`}
                  data-index={i}
                  role="option"
                  aria-selected={i === index}
                  className={`palette-item ${i === index ? "selected" : ""}`}
                  onMouseMove={() => i !== index && setIndex(i)}
                  onClick={item.run}
                >
                  <span className="palette-icon">{item.icon}</span>
                  <span className="palette-label">{item.label}</span>
                  {item.detail && <span className="palette-detail">{item.detail}</span>}
                  {item.shortcut && <kbd className="palette-kbd">{item.shortcut}</kbd>}
                </div>
              </React.Fragment>
            );
          })}
        </div>
        <div className="palette-foot">
          <span>
            <kbd>↑</kbd>
            <kbd>↓</kbd> {t("palette.hintMove")}
          </span>
          <span>
            <kbd>Enter</kbd> {t("palette.hintRun")}
          </span>
          <span>
            <kbd>&gt;</kbd> {t("palette.hintCommands")}
          </span>
        </div>
      </div>
    </div>
  );
};
