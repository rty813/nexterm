import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Check, Monitor, MonitorUp, Pencil, Plus, RefreshCw, ShieldCheck, Trash2, X } from "lucide-react";
import type { AppSettings, NodeSummary } from "../types/domain";
import { nodeStore, useNodeStore } from "../services/nodes";
import { remoteOf } from "../utils/settingsDefaults";
import { confirmAsk } from "../utils/confirm";
import { formatNodeId } from "../utils/nodes";
import { nodeDesktopStatus } from "../utils/nodeDesktop";
import { backend } from "../services/backend";
import { NodeConnectDialog } from "./NodeConnectDialog";

type Props = { saved: AppSettings; onDesktop: (node: string) => void };

/** Settings → Remote nodes: saved nodes with their live status; rename, remove, add. */
export const NodeSettingsEditor: React.FC<Props> = ({ saved, onDesktop }) => {
  const { t } = useTranslation();
  const { nodes, status } = useNodeStore();
  const [dialog, setDialog] = useState<{ id?: string; relay?: string } | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [draftName, setDraftName] = useState("");
  const [directEdit, setDirectEdit] = useState<string | null>(null);
  const [draftDirect, setDraftDirect] = useState("");
  const [error, setError] = useState("");
  const defaultRelay = remoteOf(saved).relayUrl.trim();

  useEffect(() => {
    void nodeStore.refresh().then(() => nodeStore.refreshStatus());
  }, []);

  const commitRename = async (id: string) => {
    setEditing(null);
    try {
      await nodeStore.rename(id, draftName);
    } catch (e) {
      setError(String(e));
    }
  };

  const commitDirect = async (id: string) => {
    setDirectEdit(null);
    try {
      await nodeStore.setDirect(id, draftDirect);
    } catch (e) {
      setError(String(e));
    }
  };

  const remove = (n: NodeSummary) => {
    void confirmAsk(t("nodes.removeConfirm", { name: n.name || formatNodeId(n.id) })).then(async (ok) => {
      if (!ok) return;
      try {
        await nodeStore.remove(n.id);
      } catch (e) {
        setError(String(e));
      }
    });
  };

  return (
    <div className="settings-general">
      <div className="node-toolbar">
        <button type="button" className="btn-primary btn-sm" onClick={() => setDialog({})}>
          <Plus size={13} /> {t("nodes.add")}
        </button>
        <button type="button" className="btn-secondary btn-sm" onClick={() => void nodeStore.refresh().then(() => nodeStore.refreshStatus())}>
          <RefreshCw size={12} /> {t("nodes.refresh")}
        </button>
        <button
          type="button"
          className="btn-secondary btn-sm"
          title={t("nodes.shareThisTip")}
          onClick={() => void backend.openNodeHostApp().then(() => setError(""), (e) => setError(String(e)))}
        >
          <MonitorUp size={12} /> {t("nodes.shareThis")}
        </button>
      </div>
      {error && <div className="lock-err">{error}</div>}

      {nodes.length === 0 ? (
        <p className="adv-hint">{t("nodes.empty")}</p>
      ) : (
        <ul className="node-list">
          {nodes.map((n) => {
            const s = status[n.id];
            const online = s?.online ?? n.online;
            const hello = s?.hello;
            const desktop = nodeDesktopStatus(s);
            return (
              <li key={n.id} className="node-card">
                <div className="node-card-head">
                  <span className={`node-dot ${online ? "on" : ""}`} title={online ? t("nodes.online") : t("nodes.offline")} />
                  {editing === n.id ? (
                    <input
                      className="text-input node-rename"
                      autoFocus
                      value={draftName}
                      onChange={(e) => setDraftName(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          e.preventDefault();
                          void commitRename(n.id);
                        }
                        if (e.key === "Escape") {
                          e.preventDefault();
                          e.stopPropagation();
                          setEditing(null);
                        }
                      }}
                    />
                  ) : (
                    <b className="node-name">{n.name || formatNodeId(n.id)}</b>
                  )}
                  <span className="node-id mono">{formatNodeId(n.id)}</span>
                  {n.trusted && (
                    <span className="node-trusted" title={t("nodes.trusted")}>
                      <ShieldCheck size={13} />
                    </span>
                  )}
                  <span className="node-actions">
                    {editing === n.id ? (
                      <>
                        <button type="button" className="icon-btn" title={t("nodes.rename")} onClick={() => void commitRename(n.id)}>
                          <Check size={13} />
                        </button>
                        <button type="button" className="icon-btn" title={t("nodes.dialog.cancel")} onClick={() => setEditing(null)}>
                          <X size={13} />
                        </button>
                      </>
                    ) : (
                      <>
                        {!online && !n.trusted && (
                          <button type="button" className="btn-secondary btn-xs" onClick={() => setDialog({ id: n.id, relay: n.relayUrl })}>
                            {t("nodes.connect")}
                          </button>
                        )}
                        <button
                          type="button"
                          className="icon-btn"
                          title={t("nodes.rename")}
                          onClick={() => {
                            setDraftName(n.name);
                            setEditing(n.id);
                          }}
                        >
                          <Pencil size={13} />
                        </button>
                        <button type="button" className="icon-btn" title={t("nodes.remove")} onClick={() => remove(n)}>
                          <Trash2 size={13} />
                        </button>
                      </>
                    )}
                  </span>
                </div>
                <dl className="node-facts">
                  <dt>{online ? t("nodes.online") : t("nodes.offline")}</dt>
                  <dd>
                    {online ? (
                      <>
                        {s?.rttMs != null && `${t("nodes.rtt")} ${s.rttMs} ms`}
                      </>
                    ) : (
                      s?.error && `${t("nodes.lastError")}: ${s.error}`
                    )}
                  </dd>
                  {hello && (
                    <>
                      <dt>{t("nodes.os")}</dt>
                      <dd>
                        {[hello.hostname, hello.os, hello.arch].filter(Boolean).join(" · ")}
                        {hello.version && ` · ${t("nodes.version")} ${hello.version}`}
                      </dd>
                    </>
                  )}
                  <dt>{t("nodes.caps")}</dt>
                  <dd>
                    {hello ? (
                      hello.caps.length ? hello.caps.map((c) => <code key={c} className="node-cap">{c}</code>) : "—"
                    ) : (
                      <span className="muted">{t("nodes.capsUnknown")}</span>
                    )}
                  </dd>
                  <dt>{t("nodes.desktop.target")}</dt>
                  <dd className="node-desktop-action">
                    <button type="button" className="btn-secondary btn-xs" onClick={() => onDesktop(n.id)}
                      title={t("nodes.desktop.openHint", { id: n.id })}
                      disabled={desktop === "unsupported" || desktop === "upgrade"}>
                      <Monitor size={13} /> {t("nodes.desktop.open")}
                    </button>
                    <span className="muted">{t(`nodes.desktop.availability.${desktop}`)}</span>
                  </dd>
                  <dt>{t("nodes.relay")}</dt>
                  <dd className="mono">{n.relayUrl || <span className="muted">{t("nodes.relayDefault")}</span>}</dd>
                  <dt>{t("nodes.direct")}</dt>
                  <dd className="mono">
                    {directEdit === n.id ? (
                      <input
                        className="text-input node-rename"
                        autoFocus
                        placeholder={t("nodes.dialog.directPh")}
                        value={draftDirect}
                        onChange={(e) => setDraftDirect(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            e.preventDefault();
                            void commitDirect(n.id);
                          }
                          if (e.key === "Escape") {
                            e.preventDefault();
                            e.stopPropagation();
                            setDirectEdit(null);
                          }
                        }}
                      />
                    ) : (
                      <>
                        {n.direct || <span className="muted">{t("nodes.directNone")}</span>}
                        <button
                          type="button"
                          className="icon-btn"
                          title={t("nodes.directEdit")}
                          onClick={() => {
                            setDraftDirect(n.direct);
                            setDirectEdit(n.id);
                          }}
                        >
                          <Pencil size={12} />
                        </button>
                      </>
                    )}
                  </dd>
                  {!n.trusted && (
                    <>
                      <dt />
                      <dd className="muted">{t("nodes.notTrusted")}</dd>
                    </>
                  )}
                </dl>
              </li>
            );
          })}
        </ul>
      )}

      {dialog && (
        <NodeConnectDialog
          nodeId={dialog.id}
          defaultRelay={defaultRelay}
          nodeRelay={dialog.relay}
          onClose={() => setDialog(null)}
        />
      )}
    </div>
  );
};
