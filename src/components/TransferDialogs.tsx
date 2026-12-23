import React, { useEffect, useState } from "react";
import { basename, dirname, isAbsolute, join } from "@tauri-apps/api/path";
import { useTranslation } from "react-i18next";
import { Download, FolderOpen, ShieldAlert, ShieldQuestion, Upload, X } from "lucide-react";
import {
  backend,
  currentWindowLabel,
  isTauriRuntime,
  type HostKeyPromptPayload,
  type ZmodemConflictAnswer,
  type ZmodemConflictPayload,
  type ZmodemProgressPayload,
  type ZmodemRequestPayload,
} from "../services/backend";
import type { SftpSettings } from "../types/domain";
import { zmodemDrop } from "../utils/zmodemDrop";

/** SSH host key confirmation, one prompt at a time (queued by the backend). */
export const HostKeyDialog: React.FC<{ labelFor: (instanceId: string) => string; owns: (instanceId: string) => boolean; action?: { label: string; onClick: () => void; disabled?: boolean } }> = ({
  labelFor,
  owns,
  action,
}) => {
  const { t } = useTranslation();
  const [queue, setQueue] = useState<HostKeyPromptPayload[]>([]);
  const ownsRef = React.useRef(owns);
  ownsRef.current = owns;

  useEffect(() => {
    // Every window receives the event; only the one showing the pane answers.
    const un = backend.onHostKeyPrompt((p) => ownsRef.current(p.instanceId) && setQueue((q) => [...q, p]));
    // Answered on a phone.
    const unResolved = backend.onHostKeyResolved((id) => setQueue((q) => q.filter((p) => p.requestId !== id)));
    return () => {
      void un.then((f) => f());
      void unResolved.then((f) => f());
    };
  }, []);

  const current = queue[0];
  if (!current) return null;
  const answer = (decision: "reject" | "acceptOnce" | "acceptAndSave") => {
    void backend.respondHostKey(current.requestId, decision);
    setQueue((q) => q.slice(1));
  };
  const rdp = current.kind === "rdp";
  const target = rdp
    ? current.port === 3389 ? current.host : `${current.host}:${current.port}`
    : current.port === 22 ? current.host : `[${current.host}]:${current.port}`;
  const title = rdp
    ? t(current.changed ? "desktop.certChangedTitle" : "desktop.certNewTitle")
    : t(current.changed ? "hostKey.changedTitle" : "hostKey.newTitle");
  const desc = rdp
    ? t(current.changed ? "desktop.certChangedDesc" : "desktop.certNewDesc", { host: target })
    : t(current.changed ? "hostKey.changedDesc" : "hostKey.newDesc", { host: target });

  return (
    <div className="modal-backdrop">
      <div className={`modal-panel hostkey-panel ${current.changed ? "danger" : ""}`}>
        <div className="modal-header">
          <h3>
            {current.changed ? <ShieldAlert size={16} /> : <ShieldQuestion size={16} />}{" "}
            {title}
          </h3>
        </div>
        <div className="modal-body">
          <p>{desc}</p>
          <div className="hostkey-facts">
            <span>{t("hostKey.session")}</span>
            <b>{labelFor(current.instanceId)}</b>
            <span>{rdp ? t("desktop.certKind") : t("hostKey.keyType")}</span>
            <b>{current.keyType}</b>
            <span>{t("hostKey.fingerprint")}</span>
            <code>{current.fingerprint}</code>
            <span>{rdp ? t("desktop.certRecord") : "known_hosts"}</span>
            <code>{current.knownHosts}</code>
          </div>
        </div>
        <div className="modal-footer">
          {action && <button type="button" className="btn-danger" disabled={action.disabled} onClick={action.onClick}>{action.label}</button>}
          <button type="button" className="btn-ghost" onClick={() => answer("reject")}>
            {t("hostKey.reject")}
          </button>
          <button type="button" className="btn-secondary" onClick={() => answer("acceptOnce")}>
            {t("hostKey.acceptOnce")}
          </button>
          <button
            type="button"
            className={current.changed ? "btn-danger" : "btn-primary"}
            onClick={() => answer("acceptAndSave")}
          >
            {current.changed ? t("hostKey.replace") : t("hostKey.acceptSave")}
          </button>
        </div>
      </div>
    </div>
  );
};

const FileConflict: React.FC<{
  conflict: ZmodemConflictPayload;
  upload: boolean;
  onRemember: (policy: SftpSettings["conflict"]) => void;
}> = ({ conflict, upload, onRemember }) => {
  const { t } = useTranslation();
  const [name, setName] = useState(conflict.suggestedName);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [remember, setRemember] = useState(false);
  const answer = async (choice: ZmodemConflictAnswer) => {
    setBusy(true);
    setError("");
    try {
      await backend.zmodemAnswer(conflict.instanceId, conflict.requestId, choice);
      if (remember && choice.action !== "cancel") onRemember(choice.action === "rename" ? "rename" : choice.action);
    } catch (cause) {
      setError(String(cause));
      setBusy(false);
    }
  };
  return (
    <>
      <p className="zmodem-text">{t(upload ? "zmodem.remoteConflict" : "zmodem.exists", { path: conflict.path })}</p>
      <label>
        {t("zmodem.newName")}
        <input className="text-input" value={name} disabled={busy} onChange={(event) => setName(event.target.value)} />
      </label>
      <label className="checkbox-row">
        <input type="checkbox" checked={remember} disabled={busy} onChange={(event) => setRemember(event.target.checked)} />
        <span>{t("zmodem.rememberConflict")}</span>
      </label>
      {error && <p className="zmodem-text warn" role="alert">{error}</p>}
      <div className="zmodem-actions">
        <button type="button" className="btn-ghost btn-sm" disabled={busy} onClick={() => void answer({ action: "cancel" })}>
          {t("zmodem.cancel")}
        </button>
        <button type="button" className="btn-secondary btn-sm" disabled={busy || !conflict.canOverwrite} onClick={() => void answer({ action: "overwrite" })}>
          {t("zmodem.overwrite")}
        </button>
        <button type="button" className="btn-ghost btn-sm" disabled={busy} onClick={() => void answer({ action: "skip" })}>
          {t("zmodem.skip")}
        </button>
        <button type="button" className="btn-primary btn-sm" disabled={busy || !name.trim()} onClick={() => void answer({ action: "rename", name })}>
          {t("zmodem.rename")}
        </button>
      </div>
    </>
  );
};

export const XmodemDestinationDialog: React.FC<{
  defaultPath: string;
  onStart: (path: string) => void;
  onCancel: () => void;
}> = ({ defaultPath, onStart, onCancel }) => {
  const { t } = useTranslation();
  const [path, setPath] = useState(defaultPath);
  const destination = async () => {
    const value = path || defaultPath;
    return (await isAbsolute(value)) ? value : join(await dirname(defaultPath), value);
  };
  return (
    <div className="modal-backdrop">
      <form
        className="modal-panel confirm-panel"
        role="dialog"
        aria-modal="true"
        aria-label={t("modem.saveAs")}
        onKeyDown={(e) => { if (e.key === "Escape") onCancel(); }}
        onSubmit={(e) => {
          e.preventDefault();
          if (path.trim()) onStart(path);
        }}
      >
        <div className="modal-header">
          <h3>{t("modem.saveAs")}</h3>
          <button type="button" className="icon-btn" aria-label={t("confirm.cancel")} onClick={onCancel}><X size={16} /></button>
        </div>
        <div className="modal-body">
          <div className="input-with-btn">
            <input autoFocus required aria-label={t("modem.saveAs")} className="text-input mono" value={path} onChange={(e) => setPath(e.target.value)} />
            <button type="button" className="icon-btn" title={t("zmodem.changeDir")} onClick={async () => {
              const selected = await destination();
              const dir = await backend.pickDirectory(t("zmodem.changeDir"), await dirname(selected));
              if (dir) setPath(await join(dir, await basename(selected).catch(() => "received.bin")));
            }}>
              <FolderOpen size={14} />
            </button>
          </div>
        </div>
        <div className="modal-footer">
          <button type="button" className="btn-ghost" onClick={onCancel}>{t("confirm.cancel")}</button>
          <button type="submit" className="btn-primary" disabled={!path.trim()}>{t("zmodem.accept")}</button>
        </div>
      </form>
    </div>
  );
};

interface TransferView extends Omit<ZmodemRequestPayload, "protocol"> {
  protocol: ZmodemRequestPayload["protocol"] | "XMODEM" | "YMODEM";
  phase: "ask" | "staging" | "running" | "conflict" | "finished";
  progress?: ZmodemProgressPayload;
  conflict?: ZmodemConflictPayload;
  /** Dropped files being copied: bytes done / total. */
  staged?: { done: number; total: number };
  /** Temporary folder of dropped files, removed when the transfer ends. */
  dropToken?: string;
}

function fmtBytes(n = 0): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

export const ZmodemDialog: React.FC<{
  labelFor: (instanceId: string) => string;
  owns: (instanceId: string) => boolean;
  downloadDir: string;
  conflictPolicy: SftpSettings["conflict"];
  autoAccept: boolean;
  onDownloadDirChange: (dir: string) => void;
  onAutoAcceptChange: (enabled: boolean) => void;
  onConflictPolicyChange: (policy: SftpSettings["conflict"]) => void;
}> = ({ labelFor, owns, downloadDir: configuredDir, conflictPolicy, autoAccept, onDownloadDirChange, onAutoAcceptChange, onConflictPolicyChange }) => {
  const { t } = useTranslation();
  const [views, setViews] = useState<Record<string, TransferView>>({});
  const downloadDir = configuredDir.trim();
  const startingReceives = React.useRef(new Set<string>());

  const put = (id: string, patch: Partial<TransferView>) =>
    setViews((v) => (v[id] ? { ...v, [id]: { ...v[id], ...patch } } : v));

  const close = (id: string) =>
    setViews((v) => {
      const { [id]: _gone, ...rest } = v;
      return rest;
    });

  const refuse = (id: string) => {
    void backend.zmodemCancel(id);
    close(id);
  };

  /** rz / trz: send dropped files, else pick files now. */
  const startSend = async ({ instanceId: id, protocol, directory }: ZmodemRequestPayload) => {
    const dropped = zmodemDrop.take(id);
    if (dropped) {
      const token = `drop-${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;
      const total = dropped.reduce((n, f) => n + f.size, 0);
      put(id, { phase: "staging", dropToken: token, staged: { done: 0, total } });
      try {
        const paths: string[] = [];
        let before = 0;
        for (const f of dropped) {
          paths.push(await backend.zmodemStageFile(token, paths.length, f, (w) => put(id, { staged: { done: before + w, total } })));
          before += f.size;
        }
        put(id, { phase: "running" });
        await backend.zmodemStart(id, paths, null, conflictPolicy);
      } catch (e) {
        void backend.zmodemCancel(id);
        void backend.zmodemUnstage(token);
        put(id, { phase: "finished", progress: { instanceId: id, state: "error", message: String(e) } });
      }
      return;
    }
    // Hide the manual start button while the native picker is open.
    put(id, { phase: "running" });
    try {
      const files = directory
        ? await backend.pickDirectory(t("zmodem.pickFolder")).then((dir) => dir ? [dir] : [])
        : await backend.pickFiles(t("zmodem.pickFiles", { protocol: protocol === "trzsz" ? "trzsz" : "ZModem" }));
      if (files.length === 0) return refuse(id);
      await backend.zmodemStart(id, files, null, conflictPolicy);
    } catch (error) {
      await backend.zmodemCancel(id);
      put(id, { phase: "finished", progress: { instanceId: id, state: "error", message: String(error) } });
    }
  };

  const startReceive = async (id: string) => {
    if (startingReceives.current.has(id)) return;
    startingReceives.current.add(id);
    put(id, { phase: "running" });
    try {
      await backend.zmodemStart(id, [], downloadDir || null, conflictPolicy);
    } catch (error) {
      put(id, { phase: "finished", progress: { instanceId: id, state: "error", message: String(error) } });
    } finally {
      startingReceives.current.delete(id);
    }
  };

  // Keep the subscription stable while using the latest directory and conflict policy.
  const request = React.useRef({ owns, downloadDir, autoAccept, startSend, startReceive });
  request.current = { owns, downloadDir, autoAccept, startSend, startReceive };

  useEffect(() => {
    // Files dropped before a crash or quit.
    if (currentWindowLabel() === "main") void backend.zmodemUnstage(null);
    const un1 = backend.onZmodemRequest((p: ZmodemRequestPayload) => {
      const current = request.current;
      if (!current.owns(p.instanceId)) return;
      const autoReceive = p.direction === "receive" && p.protocol === "zmodem" && current.autoAccept && !!current.downloadDir;
      setViews((v) => ({ ...v, [p.instanceId]: { ...p, phase: autoReceive ? "running" : "ask" } }));
      if (autoReceive) void current.startReceive(p.instanceId);
      else if (p.direction === "send" && isTauriRuntime()) void current.startSend(p);
    });
    const un2 = backend.onZmodemProgress((p) =>
      setViews((v) => {
        const cur = v[p.instanceId];
        if (!cur) return v;
        if (p.state === "conflict") return { ...v, [p.instanceId]: { ...cur, phase: "conflict", conflict: p } };
        const phase = p.state === "running" ? "running" : "finished";
        if (phase === "finished" && cur.dropToken) void backend.zmodemUnstage(cur.dropToken);
        return { ...v, [p.instanceId]: { ...cur, phase, progress: p, conflict: undefined } };
      })
    );
    const un3 = backend.onModemStarted((p) => {
      if (p.direction !== "receive" || !request.current.owns(p.instanceId)) return;
      setViews((v) => ({ ...v, [p.instanceId]: { ...p, directory: false, phase: "running" } }));
    });
    return () => {
      void un1.then((f) => f());
      void un2.then((f) => f());
      void un3.then((f) => f());
    };
  }, []);

  // A finished transfer that went well clears itself after a while.
  useEffect(() => {
    const done = Object.values(views).filter((v) => v.phase === "finished" && v.progress?.state === "done");
    if (!done.length) return;
    const timer = window.setTimeout(() => done.forEach((v) => close(v.instanceId)), 6000);
    return () => window.clearTimeout(timer);
  }, [views]);

  const start = ({ protocol, direction, directory, instanceId }: TransferView) => {
    if (protocol === "XMODEM" || protocol === "YMODEM") return;
    void (direction === "send" ? startSend({ protocol, direction, directory, instanceId }) : startReceive(instanceId));
  };

  const list = Object.values(views);
  if (list.length === 0) return null;

  return (
    <div className="zmodem-stack">
      {list.map((view) => {
        const p = view.progress;
        const send = view.direction === "send";
        const protocol = view.protocol === "zmodem" ? "ZModem" : view.protocol;
        const command = view.protocol === "trzsz" ? (send ? "trz" : "tsz") : (send ? "rz" : "sz");
        const pct = p?.total ? Math.min(100, Math.round(((p.transferred ?? 0) * 100) / p.total)) : 0;
        return (
          <div key={view.instanceId} className="zmodem-card">
            <div className="zmodem-head">
              {view.direction === "send" ? <Upload size={14} /> : <Download size={14} />}
              <b>{t(send ? "zmodem.sendTitle" : "zmodem.receiveTitle", { protocol })}</b>
              <span className="muted">· {labelFor(view.instanceId)}</span>
              {view.phase === "finished" && (
                <button type="button" className="icon-btn-xs" onClick={() => close(view.instanceId)}>
                  <X size={12} />
                </button>
              )}
            </div>

            {view.phase === "ask" && (
              <>
                <p className="zmodem-text">
                  {t(send ? "zmodem.sendAsk" : "zmodem.receiveAsk", { command })}
                </p>
                {view.direction === "receive" && (
                  <div className="zmodem-dir">
                    <span className="mono">{downloadDir || t("zmodem.defaultDir")}</span>
                    <button
                      type="button"
                      className="icon-btn-xs"
                      title={t("zmodem.changeDefaultDir")}
                      onClick={async () => {
                        const dir = await backend.pickDirectory(t("zmodem.changeDefaultDir"), downloadDir);
                        if (dir) onDownloadDirChange(dir);
                      }}
                    >
                      <FolderOpen size={12} />
                    </button>
                  </div>
                )}
                {!send && !downloadDir && <p className="zmodem-text muted">{t("zmodem.rememberDir")}</p>}
                {!send && (
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={autoAccept}
                      onChange={(event) => onAutoAcceptChange(event.target.checked)}
                    />
                    <span>{t("settingsModal.zmodemAutoAccept")}</span>
                  </label>
                )}
                <div className="zmodem-actions">
                  <button
                    type="button"
                    className="btn-ghost btn-sm"
                    onClick={() => refuse(view.instanceId)}
                  >
                    {t("zmodem.refuse")}
                  </button>
                  <button type="button" className="btn-primary btn-sm" onClick={() => start(view)}>
                    {send ? t(view.directory ? "zmodem.pickFolder" : "zmodem.chooseFiles") : t("zmodem.accept")}
                  </button>
                </div>
              </>
            )}

            {view.phase === "staging" && (
              <>
                <p className="zmodem-text">
                  {t("zmodem.preparing")} — {fmtBytes(view.staged?.done)} / {fmtBytes(view.staged?.total)}
                </p>
                <div className="zmodem-bar">
                  <div style={{ width: `${view.staged?.total ? Math.round((view.staged.done * 100) / view.staged.total) : 0}%` }} />
                </div>
              </>
            )}

            {view.phase === "conflict" && view.conflict && (
              <FileConflict
                upload={send}
                key={view.conflict.requestId}
                conflict={view.conflict}
                onRemember={onConflictPolicyChange}
              />
            )}

            {view.phase === "running" && (
              <>
                <p className="zmodem-text">
                  {p?.fileName
                    ? `${p.fileName}${p.fileCount ? ` (${p.fileIndex}/${p.fileCount})` : ""} — ${fmtBytes(p.transferred)} / ${fmtBytes(p.total)}`
                    : t("zmodem.waiting")}
                </p>
                <div className="zmodem-bar">
                  <div style={{ width: `${pct}%` }} />
                </div>
                <div className="zmodem-actions">
                  <button type="button" className="btn-ghost btn-sm" onClick={() => void backend.zmodemCancel(view.instanceId)}>
                    {t("zmodem.cancel")}
                  </button>
                </div>
              </>
            )}

            {view.phase === "finished" && (
              <>
                <p className={`zmodem-text ${p?.state === "done" ? "ok" : "warn"}`}>{p?.message}</p>
                {p?.state === "done" && view.direction === "receive" && p.files?.[0] && (
                  <button type="button" className="btn-secondary btn-sm" onClick={() => void backend.revealLog(p.files![0])}>
                    <FolderOpen size={12} /> {t("zmodem.openFolder")}
                  </button>
                )}
              </>
            )}
          </div>
        );
      })}
    </div>
  );
};
