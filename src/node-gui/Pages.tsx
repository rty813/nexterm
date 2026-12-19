import React, { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { MonitorUp, RefreshCw, Shield, ShieldOff, Trash2 } from "lucide-react";
import { api, errorText, type DeviceSummary, type Policy, type PrefsView, type Snapshot } from "./api";
import { confirmAsk, refreshState, useNow } from "./store";
import { rememberLanguage } from "./i18n";
import { authKey, formatAgo, nodeRunAccess, parseAuditLine, shortTime, withDesktopPolicy, type DesktopPolicy } from "../utils/nodeHost";
import { DEFAULT_DIRECT_PORT } from "../utils/nodes";

type PageProps = { snap: Snapshot; onError: (e: string) => void; onNotice: (m: string) => void };

// ---------------------------------------------------------------------------------------------
// Trusted devices

export const DevicesPage: React.FC<PageProps> = ({ snap, onError, onNotice }) => {
  const { t, i18n } = useTranslation();
  const now = useNow();
  const [list, setList] = useState<DeviceSummary[] | null>(null);
  const en = i18n.language === "en";
  const trusted = snap.status?.trustedDevices;
  const connected = snap.status?.sessions.filter((s) => s.device).length;

  const load = useCallback(() => {
    void api
      .listDevices()
      .then(setList)
      .catch((e) => onError(errorText(e)));
  }, [onError]);
  // Reload when the count or the connections change (trust, revoke, connect).
  useEffect(load, [load, trusted, connected]);

  const revoke = (d: DeviceSummary) =>
    void confirmAsk(t("devices.revokeConfirm", { name: d.name || d.id }), true).then(async (ok) => {
      if (!ok) return;
      try {
        await api.revokeDevice(d.id);
        load();
      } catch (e) {
        onError(errorText(e));
      }
    });
  const revokeAll = () =>
    void confirmAsk(t("devices.revokeAllConfirm"), true).then(async (ok) => {
      if (!ok) return;
      try {
        const n = await api.revokeAllDevices();
        onNotice(t("devices.revokedAll", { count: n }));
        load();
      } catch (e) {
        onError(errorText(e));
      }
    });

  return (
    <div className="ng-page">
      <div className="ng-toolbar">
        <button type="button" className="ng-btn sm" onClick={load}>
          <RefreshCw size={12} /> {t("common.refresh")}
        </button>
        <span className="ng-grow" />
        <button type="button" className="ng-btn sm danger" disabled={!list?.length} onClick={revokeAll}>
          <ShieldOff size={12} /> {t("devices.revokeAll")}
        </button>
      </div>
      {list === null ? (
        <div className="ng-muted">{t("common.loading")}</div>
      ) : list.length === 0 ? (
        <div className="ng-empty">{t("devices.empty")}</div>
      ) : (
        <table className="ng-table">
          <thead>
            <tr>
              <th>{t("settings.name")}</th>
              <th>{t("devices.os")}</th>
              <th>{t("devices.lastSeen")}</th>
              <th>{t("devices.login")}</th>
              <th className="ng-num-cell">{t("devices.connections")}</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {list.map((d) => (
              <tr key={d.id}>
                <td className="ng-ellipsis" title={d.id}>
                  <b>{d.name || "—"}</b>
                  <div className="ng-muted ng-small mono ng-ellipsis">{d.id}</div>
                </td>
                <td>{d.os || "—"}</td>
                <td title={new Date(d.lastSeen || d.createdAt).toLocaleString()}>{formatAgo(d.lastSeen, now, en)}</td>
                <td>{t(`auth.${authKey(d.authKind)}`)}</td>
                <td className="ng-num-cell">{d.connections}</td>
                <td className="ng-act-cell">
                  <button type="button" className="ng-btn sm danger" onClick={() => revoke(d)}>
                    <Trash2 size={12} /> {t("devices.revoke")}
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
};

// ---------------------------------------------------------------------------------------------
// Settings

function SharingFields({ label, policy, onEdit }: {
  label: string;
  policy: Policy;
  onEdit: (change: DesktopPolicy) => void;
}) {
  const { t } = useTranslation();
  const mode = policy.desktop ?? "off";
  const id = React.useId();
  return (
    <>
      <div className="ng-form-row">
        <label htmlFor={id}>{label}</label>
        <select id={id} value={mode} onChange={(e) => {
          const desktop = e.target.value as Policy["desktop"];
          onEdit({
            desktop,
            desktop_audio: desktop !== "off" && (mode === "off" || policy.desktop_audio === true),
            desktop_clipboard: desktop === "control" && (mode !== "control" || policy.desktop_clipboard === true),
            desktop_clipboard_files: desktop === "control" && mode === "control" && policy.desktop_clipboard_files === true,
          });
        }}>
          <option value="off">{t("desktop.off")}</option>
          <option value="view">{t("desktop.view")}</option>
          <option value="control">{t("desktop.control")}</option>
        </select>
      </div>
      {mode !== "off" && (
        <div className="ng-checks">
          {mode === "control" && (
            <label className="ng-check">
              <input type="checkbox" checked={policy.desktop_clipboard ?? false}
                onChange={(e) => onEdit({ desktop_clipboard: e.target.checked, ...(!e.target.checked && { desktop_clipboard_files: false }) })} />
              {t("desktop.clipboard")}
            </label>
          )}
          {mode === "control" && (
            <label className="ng-check">
              <input type="checkbox" disabled={!policy.desktop_clipboard} checked={Boolean(policy.desktop_clipboard && policy.desktop_clipboard_files)}
                onChange={(e) => onEdit({ desktop_clipboard_files: e.target.checked })} />
              {t("desktop.clipboardFiles")}
            </label>
          )}
          <label className="ng-check">
            <input type="checkbox" checked={policy.desktop_audio ?? false}
              onChange={(e) => onEdit({ desktop_audio: e.target.checked })} />
            {t("desktop.audio")}
          </label>
        </div>
      )}
    </>
  );
}

export const SettingsPage: React.FC<PageProps> = ({ snap, onError, onNotice }) => {
  const { t, i18n } = useTranslation();
  const cfg = snap.config;
  const [relay, setRelay] = useState(cfg?.relay ?? "");
  const [token, setToken] = useState(cfg?.token ?? "");
  const [name, setName] = useState(cfg?.name ?? "");
  const [lan, setLan] = useState(cfg?.direct.enabled ?? false);
  const [lanPort, setLanPort] = useState(String(cfg?.direct.port ?? DEFAULT_DIRECT_PORT));
  const [trustOneTime, setTrustOneTime] = useState(cfg?.auth.trust_with_one_time ?? true);
  const [requireConfirm, setRequireConfirm] = useState(cfg?.auth.require_confirm ?? true);
  const [confirmTrusted, setConfirmTrusted] = useState(cfg?.auth.confirm_trusted ?? false);
  const [defaultDesktop, setDefaultDesktop] = useState<DesktopPolicy | null>(null);
  const [passwordDesktop, setPasswordDesktop] = useState<DesktopPolicy | null>(null);
  const [prefs, setPrefs] = useState<PrefsView | null>(null);
  const [busy, setBusy] = useState(false);
  const [changed, setChanged] = useState(false);
  const [restartError, setRestartError] = useState("");
  const access = nodeRunAccess(snap.mode, prefs?.runLevel, snap.status, changed);

  useEffect(() => {
    void api
      .getPrefs()
      .then(setPrefs)
      .catch((e) => onError(errorText(e)));
  }, [onError]);

  const save = async () => {
    if (!cfg || !prefs) return;
    setBusy(true);
    try {
      await api.saveConfig({
        ...cfg,
        relay: relay.trim(),
        token: token.trim(),
        name: name.trim(),
        direct: { ...cfg.direct, enabled: lan, port: Number(lanPort) || 0 },
        auth: { ...cfg.auth, trust_with_one_time: trustOneTime, require_confirm: requireConfirm, confirm_trusted: confirmTrusted },
        default_policy: withDesktopPolicy(cfg.default_policy, defaultDesktop),
        ...(cfg.password_policy ? { password_policy: withDesktopPolicy(cfg.password_policy, passwordDesktop) } : {}),
      });
      await refreshState();
      setDefaultDesktop(null);
      setPasswordDesktop(null);
      await api.savePrefs({ closeToTray: prefs.closeToTray, language: i18n.language }, prefs.autostart);
      setChanged(false);
      onNotice(t("settings.saved"));
    } catch (e) {
      onError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const restartAsAdmin = async () => {
    if (busy || !access?.canElevate || access.blocked) return;
    setBusy(true);
    setRestartError("");
    try {
      await api.restartAsAdmin();
    } catch (e) {
      setRestartError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const changeLanguage = (lang: string) => {
    void i18n.changeLanguage(lang);
    rememberLanguage(lang);
    void api.setLanguage(lang).catch(() => undefined);
  };

  const resetId = () =>
    void confirmAsk(t("settings.resetConfirm"), true).then(async (ok) => {
      if (!ok) return;
      try {
        await api.resetId();
        onNotice(t("settings.resetDone"));
      } catch (e) {
        onError(errorText(e));
      }
    });

  return (
    <div className="ng-page">
      <section className="ng-card" onChange={() => setChanged(true)}>
        <h3>{t("settings.node")}</h3>
        <div className="ng-form-row">
          <label>{t("settings.relay")}</label>
          <input value={relay} onChange={(e) => setRelay(e.target.value)} placeholder="https://relay.example.com" spellCheck={false} />
        </div>
        <div className="ng-form-row">
          <label>{t("settings.token")}</label>
          <input type="password" value={token} onChange={(e) => setToken(e.target.value)} autoComplete="off" />
        </div>
        <div className="ng-form-row">
          <label>{t("settings.name")}</label>
          <input value={name} onChange={(e) => setName(e.target.value)} placeholder={t("settings.namePlaceholder")} />
        </div>
        <label className="ng-check">
          <input type="checkbox" checked={lan} onChange={(e) => setLan(e.target.checked)} /> {t("settings.lan")}
        </label>
        {lan && (
          <div className="ng-form-row ng-indent">
            <label>{t("settings.port")}</label>
            <input value={lanPort} onChange={(e) => setLanPort(e.target.value)} inputMode="numeric" />
          </div>
        )}
        <label className="ng-check">
          <input type="checkbox" checked={trustOneTime} onChange={(e) => setTrustOneTime(e.target.checked)} /> {t("settings.trustOneTime")}
        </label>
        <label className="ng-check">
          <input type="checkbox" checked={requireConfirm} onChange={(e) => setRequireConfirm(e.target.checked)} /> {t("settings.requireConfirm")}
        </label>
        <label className="ng-check ng-indent">
          <input type="checkbox" checked={confirmTrusted} disabled={!requireConfirm} onChange={(e) => setConfirmTrusted(e.target.checked)} />{" "}
          {t("settings.confirmTrusted")}
        </label>
      </section>
      {cfg && (
        <section className="ng-card" id="ng-desktop-settings" onChange={() => setChanged(true)}>
          <h3><MonitorUp size={15} /> {t("desktop.settings")}</h3>
          <SharingFields label={t("desktop.default")} policy={withDesktopPolicy(cfg.default_policy, defaultDesktop)}
            onEdit={(change) => setDefaultDesktop((d) => ({ ...d, ...change }))} />
          {cfg.password_policy ? (
            <SharingFields label={t("desktop.password")} policy={withDesktopPolicy(cfg.password_policy, passwordDesktop)}
              onEdit={(change) => setPasswordDesktop((d) => ({ ...d, ...change }))} />
          ) : null}
        </section>
      )}
      <section className="ng-card">
        <h3>{t("settings.app")}</h3>
        {access && (
          <div className="ng-form-row">
            <label>{t("settings.privileges")}</label>
            <div className="ng-toolbar ng-run-access">
              <span>{t(`settings.${access.level}`)}</span>
              {access.canElevate && (
                <span title={access.blocked ? t(`settings.${access.blocked}`) : undefined}>
                  <button type="button" className="ng-btn sm" disabled={busy || !!access.blocked}
                    aria-description={access.blocked ? t(`settings.${access.blocked}`) : undefined}
                    onClick={() => void restartAsAdmin()}>
                    <Shield size={13} /> {t("settings.restartAsAdmin")}
                  </button>
                </span>
              )}
            </div>
          </div>
        )}
        {access?.canElevate && restartError && (
          <div className="ng-banner error" role="alert">{restartError}</div>
        )}
        {prefs && (
          <>
            <label className="ng-check">
              <input type="checkbox" checked={prefs.autostart} onChange={(e) => {
                setChanged(true);
                setPrefs({ ...prefs, autostart: e.target.checked });
              }} /> {t("settings.autostart")}
            </label>
            <label className="ng-check">
              <input type="checkbox" checked={prefs.closeToTray} onChange={(e) => {
                setChanged(true);
                setPrefs({ ...prefs, closeToTray: e.target.checked });
              }} />{" "}
              {t("settings.closeToTray")}
            </label>
          </>
        )}
        <div className="ng-form-row">
          <label>{t("settings.language")}</label>
          <select value={i18n.language === "en" ? "en" : "zh-CN"} onChange={(e) => changeLanguage(e.target.value)}>
            <option value="zh-CN">简体中文</option>
            <option value="en">English</option>
          </select>
        </div>
        <div className="ng-form-row">
          <label>{t("settings.dataDir")}</label>
          <span className="mono ng-small ng-ellipsis" title={snap.dataDir}>
            {snap.dataDir}
          </span>
        </div>
      </section>
      <section className="ng-card">
        <h3>{t("settings.identity")}</h3>
        <div className="ng-toolbar">
          <button type="button" className="ng-btn danger" onClick={resetId}>
            {t("settings.resetId")}
          </button>
          <span className="ng-grow" />
          <button type="button" className="ng-btn ghost" onClick={() => void api.quit()}>
            {t("settings.quit")}
          </button>
        </div>
      </section>
      <div className="ng-sticky-actions">
        <button type="button" className="ng-btn primary" disabled={busy || !prefs} onClick={() => void save()}>
          {t("common.save")}
        </button>
      </div>
    </div>
  );
};

// ---------------------------------------------------------------------------------------------
// Log

export const LogsPage: React.FC<{ onError: (e: string) => void }> = ({ onError }) => {
  const { t } = useTranslation();
  const [lines, setLines] = useState<string[] | null>(null);
  const load = useCallback(() => {
    void api
      .auditLog(300)
      .then(setLines)
      .catch((e) => onError(errorText(e)));
  }, [onError]);
  useEffect(() => {
    load();
    const h = window.setInterval(load, 3000);
    return () => window.clearInterval(h);
  }, [load]);
  const rows = useMemo(() => (lines ?? []).map(parseAuditLine).filter((r) => r !== null).reverse(), [lines]);
  return (
    <div className="ng-page">
      <div className="ng-toolbar">
        <span className="ng-grow" />
        <button type="button" className="ng-btn sm" onClick={load}>
          <RefreshCw size={12} /> {t("common.refresh")}
        </button>
      </div>
      {lines === null ? (
        <div className="ng-muted">{t("common.loading")}</div>
      ) : rows.length === 0 ? (
        <div className="ng-empty">{t("logs.empty")}</div>
      ) : (
        <table className="ng-table ng-log">
          <tbody>
            {rows.map((r, i) => (
              <tr key={i} className={r.ok ? "" : "bad"}>
                <td className="mono ng-small ng-nowrap">{shortTime(r.time)}</td>
                <td className="ng-nowrap">
                  {(t(`logs.types.${r.type}`, { defaultValue: r.type }) as string) + (r.stream ? ` ${r.stream}` : "")}
                </td>
                <td className="ng-nowrap ng-small">{r.auth ? t(`auth.${authKey(r.auth)}`) : ""}</td>
                <td className="mono ng-small ng-ellipsis" title={r.target}>
                  {r.target}
                </td>
                <td className="ng-small ng-ellipsis" title={r.result}>
                  {r.ok ? "" : r.result}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
};
