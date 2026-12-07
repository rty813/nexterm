import React, { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { RefreshCw, ShieldOff, Trash2 } from "lucide-react";
import { api, errorText, type DeviceSummary, type PrefsView, type Snapshot } from "./api";
import { confirmAsk, useNow } from "./store";
import { rememberLanguage } from "./i18n";
import { authKey, formatAgo, parseAuditLine, shortTime } from "../utils/nodeHost";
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
      <p className="ng-hint">{t("devices.hint")}</p>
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
  const [prefs, setPrefs] = useState<PrefsView | null>(null);
  const [busy, setBusy] = useState(false);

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
      });
      const { autostart, ...rest } = prefs;
      await api.savePrefs({ ...rest, language: i18n.language }, autostart);
      onNotice(t("settings.saved"));
    } catch (e) {
      onError(errorText(e));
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
      <section className="ng-card">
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
        <div className="ng-muted ng-small ng-indent">{t("settings.lanHint")}</div>
        <label className="ng-check">
          <input type="checkbox" checked={trustOneTime} onChange={(e) => setTrustOneTime(e.target.checked)} /> {t("settings.trustOneTime")}
        </label>
        <label className="ng-check">
          <input type="checkbox" checked={requireConfirm} onChange={(e) => setRequireConfirm(e.target.checked)} /> {t("settings.requireConfirm")}
        </label>
        <div className="ng-muted ng-small ng-indent">{t("settings.requireConfirmHint")}</div>
        <label className="ng-check ng-indent">
          <input type="checkbox" checked={confirmTrusted} disabled={!requireConfirm} onChange={(e) => setConfirmTrusted(e.target.checked)} />{" "}
          {t("settings.confirmTrusted")}
        </label>
      </section>
      <section className="ng-card">
        <h3>{t("settings.app")}</h3>
        {prefs && (
          <>
            <label className="ng-check">
              <input type="checkbox" checked={prefs.autostart} onChange={(e) => setPrefs({ ...prefs, autostart: e.target.checked })} /> {t("settings.autostart")}
            </label>
            <label className="ng-check">
              <input type="checkbox" checked={prefs.closeToTray} onChange={(e) => setPrefs({ ...prefs, closeToTray: e.target.checked })} />{" "}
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
        <span className="ng-hint">{t("logs.hint")}</span>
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
