import React, { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { FileText, Gauge, Info, MonitorUp, Settings, ShieldCheck, X, type LucideIcon } from "lucide-react";
import { api, errorText, type Snapshot } from "./api";
import { refreshState, useConfirm, useSnapshot } from "./store";
import { Overview } from "./Overview";
import { DevicesPage, LogsPage, SettingsPage } from "./Pages";
import { activeDesktops, authKey, desktopScope, summarizeStatus } from "../utils/nodeHost";
import { DEFAULT_DIRECT_PORT } from "../utils/nodes";
import appIcon from "../../app-icon.svg";

type Tab = "overview" | "devices" | "settings" | "logs";
const TABS: { id: Tab; icon: LucideIcon }[] = [
  { id: "overview", icon: Gauge },
  { id: "devices", icon: ShieldCheck },
  { id: "settings", icon: Settings },
  { id: "logs", icon: FileText },
];

export const App: React.FC = () => {
  const { t, i18n } = useTranslation();
  const snap = useSnapshot();
  const [tab, setTab] = useState<Tab>("overview");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  useEffect(() => {
    void api.setLanguage(i18n.language).catch(() => undefined);
  }, [i18n.language]);

  useEffect(() => {
    if (!notice) return;
    const h = window.setTimeout(() => setNotice(""), 3000);
    return () => window.clearTimeout(h);
  }, [notice]);

  const onError = useCallback((e: string) => setError(e), []);
  const onNotice = useCallback((m: string) => {
    setError("");
    setNotice(m);
  }, []);

  if (!snap) return <div className="ng-root ng-center ng-muted">{t("common.loading")}</div>;
  if (snap.mode === "setup") return <Wizard />;

  const sum = summarizeStatus(snap.status);
  const page = (() => {
    const props = { snap, onError, onNotice };
    switch (tab) {
      case "overview":
        return <Overview snap={snap} onError={onError} onDesktopSettings={() => {
          setTab("settings");
          requestAnimationFrame(() => {
            const section = document.getElementById("ng-desktop-settings");
            section?.scrollIntoView({ block: "center" });
            section?.querySelector("select")?.focus({ preventScroll: true });
          });
        }} />;
      case "devices":
        return <DevicesPage {...props} />;
      case "settings":
        return <SettingsPage key={snap.config ? "loaded" : "empty"} {...props} />;
      case "logs":
        return <LogsPage onError={onError} />;
    }
  })();

  return (
    <div className="ng-root ng-shell">
      <nav className="ng-nav">
        <div className="ng-brand">
          <img src={appIcon} alt="" width={22} height={22} />
          <span>Nexterm Node</span>
        </div>
        {TABS.map(({ id, icon: Icon }) => (
          <button key={id} type="button" className={`ng-nav-item ${tab === id ? "active" : ""}`} onClick={() => setTab(id)}>
            <Icon size={15} />
            <span>{t(`nav.${id}`)}</span>
            {id === "overview" && sum.sessions > 0 && <span className="ng-badge">{sum.sessions}</span>}
            {id === "devices" && !!snap.status?.trustedDevices && <span className="ng-badge muted">{snap.status.trustedDevices}</span>}
          </button>
        ))}
        <div className="ng-grow" />
        <div className={`ng-nav-state ${sum.online ? "on" : ""}`}>
          <span className="ng-dot" /> {t(`relay.${sum.online ? "online" : snap.status?.relayState.state === "connecting" ? "connecting" : "offline"}`)}
        </div>
      </nav>
      <main className="ng-main">
        {activeDesktops(snap.status).map(({ key, who, desktop }) => (
          <div key={key} className="ng-banner ng-sharing" role="status">
            <MonitorUp size={17} />
            <span title={who}>{t("desktop.sharing", { who })}{desktop && <small>{desktopScope(desktop, t)}</small>}</span>
            <button type="button" className="ng-btn sm danger" onClick={() => {
              void api.kick(key).then(refreshState, (e) => onError(errorText(e)));
            }}>
              {t("desktop.stop")}
            </button>
          </div>
        ))}
        {snap.mode === "viewer" && (
          <div className="ng-banner">
            <Info size={14} /> <span>{snap.error ? t("viewer.noAnswer", { error: snap.error }) : t("viewer.banner")}</span>
          </div>
        )}
        {error && (
          <div className="ng-banner error">
            <span>{error}</span>
            <button type="button" className="ng-icon sm" onClick={() => setError("")}>
              <X size={12} />
            </button>
          </div>
        )}
        {notice && <div className="ng-banner ok">{notice}</div>}
        {page}
      </main>
      <ConfirmHost />
      <ApprovalHost snap={snap} />
    </div>
  );
};

const Wizard: React.FC = () => {
  const { t } = useTranslation();
  const [relay, setRelay] = useState("");
  const [token, setToken] = useState("");
  const [name, setName] = useState("");
  const [lan, setLan] = useState(false);
  const [port, setPort] = useState(String(DEFAULT_DIRECT_PORT));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const portOk = !lan || (/^\d+$/.test(port.trim()) && Number(port) > 0 && Number(port) <= 65535);
  const submit = async () => {
    setBusy(true);
    setError("");
    try {
      await api.setupNode(relay.trim(), token.trim(), name.trim(), lan && portOk ? Number(port) : null);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
      void refreshState();
    }
  };
  return (
    <div className="ng-root ng-center">
      <form
        className="ng-wizard"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <div className="ng-brand big">
          <img src={appIcon} alt="" width={30} height={30} />
          <span>{t("wizard.title")}</span>
        </div>
        <p className="ng-hint">{t("wizard.intro")}</p>
        <label>{t("wizard.relay")}</label>
        <input autoFocus value={relay} onChange={(e) => setRelay(e.target.value)} placeholder="https://relay.example.com" spellCheck={false} />
        <label className="ng-check">
          <input type="checkbox" checked={lan} onChange={(e) => setLan(e.target.checked)} /> {t("wizard.lan")}
        </label>
        {lan && (
          <div className="ng-form-row">
            <label>{t("wizard.port")}</label>
            <input value={port} onChange={(e) => setPort(e.target.value)} inputMode="numeric" />
          </div>
        )}
        <div className="ng-two">
          <div>
            <label>{t("wizard.token")}</label>
            <input type="password" value={token} onChange={(e) => setToken(e.target.value)} autoComplete="off" />
          </div>
          <div>
            <label>{t("wizard.name")}</label>
            <input value={name} onChange={(e) => setName(e.target.value)} placeholder={t("wizard.namePlaceholder")} />
          </div>
        </div>
        {error && <div className="ng-banner error">{error}</div>}
        <button type="submit" className="ng-btn primary wide" disabled={busy || (!relay.trim() && !lan) || !portOk}>
          {busy ? t("wizard.working") : t("wizard.submit")}
        </button>
      </form>
    </div>
  );
};

const ConfirmHost: React.FC = () => {
  const { t } = useTranslation();
  const [req, answer] = useConfirm();
  if (!req) return null;
  return (
    <div className="ng-modal-back" onMouseDown={(e) => e.target === e.currentTarget && answer(false)}>
      <div className="ng-modal" role="alertdialog">
        <p>{req.text}</p>
        <div className="ng-modal-actions">
          <button type="button" className="ng-btn ghost" onClick={() => answer(false)}>
            {t("common.cancel")}
          </button>
          <button type="button" autoFocus className={`ng-btn ${req.danger ? "danger" : "primary"}`} onClick={() => answer(true)}>
            {t("common.confirm")}
          </button>
        </div>
      </div>
    </div>
  );
};

/** "新连接需要确认": one dialog per waiting connection (from the node's status, so it works whether
 *  this window hosts the node or watches `nexterm-node run`); declined when the time runs out. */
const ApprovalHost: React.FC<{ snap: Snapshot }> = ({ snap }) => {
  const { t } = useTranslation();
  const [answered, setAnswered] = useState<string[]>([]);
  const [, setTick] = useState(0);
  const keyOf = (r: { id: number; expiresAt: number }) => `${r.id}:${r.expiresAt}`;
  const rawPending = snap.status?.pending ?? [];
  useEffect(() => {
    const active = new Set(rawPending.map(keyOf));
    setAnswered((list) => {
      const next = list.filter((k) => active.has(k));
      return next.length === list.length ? list : next;
    });
  }, [rawPending]);
  const pending = rawPending.filter((r) => !answered.includes(keyOf(r)) && r.expiresAt > Date.now());
  const a = pending[0];
  useEffect(() => {
    if (!a) return;
    const h = window.setInterval(() => setTick((n) => n + 1), 250);
    return () => window.clearInterval(h);
  }, [a]);
  if (!a) return null;
  const answer = (allow: boolean) => {
    const k = keyOf(a);
    setAnswered((list) => (list.includes(k) ? list : [...list, k]));
    void api.answerApproval(a, allow).catch(() => {
      setAnswered((list) => list.filter((x) => x !== k));
    });
  };
  const who = a.deviceName || a.peer;
  const secs = Math.max(0, Math.ceil((a.expiresAt - Date.now()) / 1000));
  return (
    <div className="ng-modal-back">
      <div key={keyOf(a)} className="ng-modal ng-approval" role="alertdialog" aria-modal="true"
        aria-labelledby="approval-title" aria-describedby="approval-body"
        onKeyDown={(e) => {
          if (e.key === "Escape") answer(false);
          if (e.key === "Tab") {
            e.preventDefault();
            const buttons = e.currentTarget.querySelectorAll("button");
            buttons[document.activeElement === buttons[0] ? 1 : 0].focus();
          }
        }}>
        <h3 id="approval-title">{t(a.desktop ? "desktop.approval" : "approval.title")}</h3>
        <p id="approval-body">{t(a.desktop ? (a.desktop.viewOnly ? "desktop.requestView" : "desktop.requestControl") : "approval.body", { who })}</p>
        {a.desktop && (
          <div className="ng-grant">
            <span>{t("desktop.clipboard")} · {t(a.desktop.clipboard ? "desktop.on" : "desktop.off")}</span>
            {a.desktop.clipboard && a.desktop.clipboardFiles && <span>{t("desktop.clipboardFiles")} · {t("desktop.on")}</span>}
            <span>{t("desktop.audio")} · {t(a.desktop.audio ? "desktop.on" : "desktop.off")}</span>
          </div>
        )}
        <p className="ng-muted ng-small">{t("approval.via", { auth: t(`auth.${authKey(a.auth)}`), peer: a.peer })}</p>
        <p className="ng-small ng-warn">{t("approval.left", { secs })}</p>
        <div className="ng-modal-actions">
          <button type="button" autoFocus={Boolean(a.desktop)} className="ng-btn danger" onClick={() => answer(false)}>
            {t("approval.deny")}
          </button>
          <button type="button" autoFocus={!a.desktop} className="ng-btn primary" onClick={() => answer(true)}>
            {t(a.desktop ? (a.desktop.viewOnly ? "desktop.allowView" : "desktop.allowControl") : "approval.allow")}
          </button>
        </div>
      </div>
    </div>
  );
};
