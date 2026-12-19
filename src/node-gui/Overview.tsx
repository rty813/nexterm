import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Check, Copy, Eye, EyeOff, KeyRound, Link2, MonitorUp, RefreshCw, Unplug, X } from "lucide-react";
import { api, errorText, type NodeConfig, type SessionStatus, type Snapshot } from "./api";
import { confirmAsk, useNow } from "./store";
import { formatNodeId } from "../utils/nodes";
import {
  activeDesktops,
  authKey,
  desktopScope,
  formatAgo,
  formatBytes,
  formatSince,
  passwordProblem,
  relayStateKey,
  rotationFromAuth,
  rotationToAuth,
  spacedCode,
  type RotationMode,
} from "../utils/nodeHost";

export function useCopied(): [string | null, (key: string, text: string) => void] {
  const [copied, setCopied] = useState<string | null>(null);
  const copy = (key: string, text: string) => {
    void writeText(text)
      .catch(() => navigator.clipboard?.writeText(text))
      .then(() => {
        setCopied(key);
        window.setTimeout(() => setCopied((c) => (c === key ? null : c)), 1500);
      });
  };
  return [copied, copy];
}

const ROTATIONS: RotationMode[] = ["after_each", "interval", "manual", "off"];

/** Main page: ID, passwords, relay state and live connections, like a remote-control app. */
export const Overview: React.FC<{ snap: Snapshot; onError: (e: string) => void; onDesktopSettings: () => void }> = ({
  snap, onError, onDesktopSettings,
}) => {
  const { t } = useTranslation();
  const [copied, copy] = useCopied();
  const [pwDialog, setPwDialog] = useState(false);
  const status = snap.status;
  const cfg = snap.config;
  const relay = relayStateKey(status?.relayState.state);
  const sharing = activeDesktops(status).length > 0 || status?.pending?.some((r) => r.desktop) === true;
  const desktopEnabled = [cfg?.default_policy, cfg?.password_policy].some((p) => p?.desktop && p.desktop !== "off");
  const defaultMode = cfg?.default_policy.desktop ?? "off";
  const passwordMode = cfg?.password_policy?.desktop ?? "off";
  const separatePolicies = cfg?.password_policy && passwordMode !== defaultMode;
  const [showCode, setShowCode] = useState(!desktopEnabled && !sharing);
  useEffect(() => {
    if (sharing || desktopEnabled) setShowCode(false);
  }, [sharing, desktopEnabled]);

  const guard = (p: Promise<unknown>) => void p.catch((e) => onError(errorText(e)));

  const setRotation = (mode: RotationMode, minutes?: number) => {
    if (!cfg) return;
    const cur = rotationFromAuth(cfg.auth);
    const next: NodeConfig = { ...cfg, auth: { ...cfg.auth, ...rotationToAuth({ mode, minutes: minutes ?? cur.minutes }) } };
    guard(api.saveConfig(next));
  };

  const rotation = cfg ? rotationFromAuth(cfg.auth) : null;
  const id = status?.nodeId ? formatNodeId(status.nodeId) : null;

  return (
    <div className="ng-page">
      <section className="ng-card ng-hero">
        <div className="ng-hero-head">
          <span>{t("overview.allow")}</span>
          <span className={`ng-pill ${relay}`} title={status?.relayState.state === "offline" ? status.relayState.error : status?.relay}>
            <span className="ng-dot" /> {t(`relay.${relay}`)}
          </span>
        </div>
        <div className="ng-hero-grid">
          <div className="ng-field">
            <label>{t("overview.id")}</label>
            {status?.nodeId ? (
              <div className="ng-big-row">
                <span className="ng-id mono">{id}</span>
                <button type="button" className="ng-icon" title={t("common.copy")} onClick={() => copy("id", status!.nodeId!)}>
                  {copied === "id" ? <Check size={15} /> : <Copy size={15} />}
                </button>
              </div>
            ) : (
              <div className="ng-muted">{t("overview.idPending")}</div>
            )}
            {status?.direct.state === "listening" && (
              <div className="ng-muted ng-small">
                {t("overview.direct", { addr: status.direct.reach.join(" / ") || status.direct.addr })}
              </div>
            )}
            {status?.direct.state === "error" && (
              <div className="ng-muted ng-small">{t("overview.directError", { error: status.direct.error })}</div>
            )}
          </div>
          <div className="ng-field">
            <label>{t("overview.code")}</label>
            {snap.code ? (
              <div className="ng-big-row">
                <span className="ng-code mono">{showCode && !sharing ? spacedCode(snap.code) : t("overview.codeHidden")}</span>
                <button type="button" className="ng-icon" disabled={sharing}
                  title={t(sharing ? "desktop.hidden" : showCode ? "common.hide" : "common.show")} onClick={() => setShowCode(!showCode)}>
                  {showCode && !sharing ? <EyeOff size={15} /> : <Eye size={15} />}
                </button>
                <button type="button" className="ng-icon" disabled={sharing} title={t(sharing ? "desktop.hidden" : "common.copy")} onClick={() => copy("code", snap.code!)}>
                  {copied === "code" ? <Check size={15} /> : <Copy size={15} />}
                </button>
                <button type="button" className="ng-icon" title={t("overview.newCode")} onClick={() => guard(api.rotateCode())}>
                  <RefreshCw size={15} />
                </button>
              </div>
            ) : (
              <div className="ng-muted">{t("overview.codeOff")}</div>
            )}
            {rotation && (
              <div className="ng-inline">
                <span className="ng-muted">{t("overview.rotation")}</span>
                <select value={rotation.mode} onChange={(e) => setRotation(e.target.value as RotationMode)}>
                  {ROTATIONS.map((m) => (
                    <option key={m} value={m}>
                      {t(`rotation.${m}`)}
                    </option>
                  ))}
                </select>
                {rotation.mode === "interval" && (
                  <>
                    <input
                      type="number"
                      min={1}
                      className="ng-num"
                      defaultValue={rotation.minutes}
                      key={rotation.minutes}
                      onBlur={(e) => {
                        const n = Number(e.target.value);
                        if (n >= 1 && n !== rotation.minutes) setRotation("interval", n);
                      }}
                    />
                    <span className="ng-muted">{t("rotation.minutes")}</span>
                  </>
                )}
              </div>
            )}
          </div>
          <div className="ng-field">
            <label>{t("overview.permanent")}</label>
            <div className="ng-inline">
              <KeyRound size={14} className={status?.permanentSet ? "ng-ok" : "ng-muted"} />
              <span>{status?.permanentSet ? t("overview.permanentSet") : t("overview.permanentUnset")}</span>
              <button type="button" className="ng-btn sm" onClick={() => setPwDialog(true)} disabled={!status?.nodeId}>
                {status?.permanentSet ? t("overview.changePassword") : t("overview.setPassword")}
              </button>
              {status?.permanentSet && (
                <button
                  type="button"
                  className="ng-btn sm ghost"
                  onClick={() => void confirmAsk(t("overview.clearConfirm"), true).then((ok) => ok && guard(api.clearPassword()))}
                >
                  {t("overview.clearPassword")}
                </button>
              )}
            </div>
          </div>
          {cfg && (
            <div className="ng-field">
              <label>{t("desktop.settings")}</label>
              <div className="ng-inline">
                <MonitorUp size={14} className={desktopEnabled ? "ng-ok" : "ng-muted"} />
                <span>{t(separatePolicies ? "desktop.byPolicy" : `desktop.${defaultMode}`)}</span>
                <button type="button" className="ng-btn sm" onClick={onDesktopSettings}>{t("desktop.configure")}</button>
              </div>
            </div>
          )}
        </div>
      </section>

      <Connections snap={snap} onError={onError} />

      <div className="ng-muted ng-small">
        {status && status.recentFailureCount > 0 ? t("overview.failures", { count: status.recentFailureCount }) : t("overview.failuresNone")}
        {status && status.recentFailures.length > 0 && (
          <ul className="ng-failures">
            {status.recentFailures
              .slice(-3)
              .reverse()
              .map((f, i) => (
                <li key={i}>
                  <FailureAgo time={f.time} /> · {f.auth ? t(`auth.${authKey(f.auth)}`) : "—"} · {f.peer} · {f.reason}
                </li>
              ))}
          </ul>
        )}
      </div>

      {pwDialog && <PasswordDialog onClose={() => setPwDialog(false)} onError={onError} />}
    </div>
  );
};

const FailureAgo: React.FC<{ time: number }> = ({ time }) => {
  const { i18n } = useTranslation();
  const now = useNow();
  return <span>{formatAgo(time, now, i18n.language === "en")}</span>;
};

const Connections: React.FC<{ snap: Snapshot; onError: (e: string) => void }> = ({ snap, onError }) => {
  const { t } = useTranslation();
  const now = useNow();
  const sessions = snap.status?.sessions ?? [];
  const kick = (target: string) => void api.kick(target).catch((e) => onError(errorText(e)));
  return (
    <section className="ng-card">
      <h3>
        <Link2 size={14} /> {t("overview.connections")} <span className="ng-count">{sessions.length}</span>
      </h3>
      {sessions.length === 0 ? (
        <div className="ng-muted ng-small">{t("overview.noConnections")}</div>
      ) : (
        <ul className="ng-list">
          {sessions.map((s: SessionStatus) => (
            <li key={s.id} className="ng-session">
              <div className="ng-row">
                <b className="ng-ellipsis">{s.deviceName || s.peer}</b>
                <span className="ng-tag">{t(`auth.${authKey(s.auth)}`)}</span>
                <span className="ng-muted ng-small ng-ellipsis">
                  {s.deviceName ? `${s.peer} · ` : ""}
                  {s.rttMs != null ? `${t("overview.rtt", { ms: s.rttMs })} · ` : ""}
                  {formatSince(s.since, now)}
                </span>
                <span className="ng-grow" />
                <button type="button" className="ng-btn sm danger" onClick={() => kick(String(s.id))}>
                  <Unplug size={12} /> {t("overview.disconnect")}
                </button>
              </div>
              {s.streams.length > 0 && (
                <table className="ng-streams">
                  <tbody>
                    {s.streams.map((st) => (
                      <tr key={st.key}>
                        <td className="ng-tag-cell">{st.kind}</td>
                        <td className="mono ng-ellipsis" title={st.desktop ? desktopScope(st.desktop, t) : undefined}>
                          {st.desktop ? desktopScope(st.desktop, t) : st.target}
                        </td>
                        <td className="ng-num-cell">
                          {t("overview.in")} {formatBytes(st.bytesIn)}
                        </td>
                        <td className="ng-num-cell">
                          {t("overview.out")} {formatBytes(st.bytesOut)}
                        </td>
                        <td className="ng-num-cell ng-muted">{formatSince(st.since, now)}</td>
                        <td className="ng-act-cell">
                          <button type="button" className="ng-icon sm" title={t("overview.closeStream")} onClick={() => kick(st.key)}>
                            <X size={12} />
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
};

/** Rough strength for the hint under the password field. */
function strength(pw: string): "weak" | "ok" | "strong" {
  const classes = [/[a-z]/, /[A-Z]/, /\d/, /[^A-Za-z0-9]/].filter((r) => r.test(pw)).length;
  if (pw.length >= 14 && classes >= 3) return "strong";
  if (pw.length >= 10 && classes >= 2) return "ok";
  return "weak";
}

const PasswordDialog: React.FC<{ onClose: () => void; onError: (e: string) => void }> = ({ onClose, onError }) => {
  const { t } = useTranslation();
  const [pw, setPw] = useState("");
  const [again, setAgain] = useState("");
  const [revoke, setRevoke] = useState(true);
  const [busy, setBusy] = useState(false);
  const problem = passwordProblem(pw, again);
  const submit = async () => {
    if (problem) return;
    setBusy(true);
    try {
      await api.setPassword(pw, revoke);
      onClose();
    } catch (e) {
      onError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="ng-modal-back" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <form
        className="ng-modal"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <h3>{t("pw.title")}</h3>
        <label>{t("pw.password")}</label>
        <input type="password" autoFocus value={pw} onChange={(e) => setPw(e.target.value)} autoComplete="new-password" />
        {pw && <div className={`ng-small ng-strength ${strength(pw)}`}>{t(`pw.${strength(pw)}`)}</div>}
        <label>{t("pw.confirm")}</label>
        <input type="password" value={again} onChange={(e) => setAgain(e.target.value)} autoComplete="new-password" />
        {pw && again && problem && <div className="ng-error ng-small">{t(`pw.${problem}`)}</div>}
        <label className="ng-check">
          <input type="checkbox" checked={revoke} onChange={(e) => setRevoke(e.target.checked)} /> {t("pw.revoke")}
        </label>
        <div className="ng-modal-actions">
          <button type="button" className="ng-btn ghost" onClick={onClose}>
            {t("common.cancel")}
          </button>
          <button type="submit" className="ng-btn primary" disabled={!!problem || busy}>
            {t("common.save")}
          </button>
        </div>
      </form>
    </div>
  );
};
