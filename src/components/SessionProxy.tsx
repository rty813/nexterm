import { useTranslation } from "react-i18next";
import type { useProxyProfiles } from "../services/proxyProfiles";
import type { ProxyConfig } from "../types/domain";
import { proxyEndpoint, type ProxyDraft } from "../utils/sessionProxy";
import { PasswordInput } from "./PasswordInput";

type Profiles = ReturnType<typeof useProxyProfiles>;

const types = (
  <>
    <option value="socks5">SOCKS5</option>
    <option value="socks4">SOCKS4</option>
    <option value="http">HTTP CONNECT</option>
  </>
);

/** Shared by the inline proxy and named profile editors. SOCKS4 only takes a user ID. */
export function ProxyFields({ proxy, onChange, hasPassword, editingProfile }: {
  proxy: ProxyConfig;
  onChange: (p: ProxyConfig) => void;
  hasPassword?: boolean;
  editingProfile?: boolean;
}) {
  const { t } = useTranslation();
  const set = (patch: Partial<ProxyConfig>) => onChange({ ...proxy, ...patch });
  const socks4 = proxy.kind === "socks4";
  return (
    <>
      <div className="form-grid-3">
        {editingProfile && (
          <label className="field">
            <span>{t("adv.proxy")}</span>
            <select className="text-input" value={proxy.kind} onChange={(e) => set({ kind: e.target.value as ProxyConfig["kind"] })}>
              {types}
            </select>
          </label>
        )}
        <label className={editingProfile ? "field" : "field col-span-2"}>
          <span>{t("adv.proxyHost")}</span>
          <input className="text-input" value={proxy.host} placeholder="127.0.0.1" onChange={(e) => set({ host: e.target.value })} />
        </label>
        <label className="field">
          <span>{t("sessionModal.port")}</span>
          <input type="number" className="text-input" min={1} max={65535} value={proxy.port || ""} onChange={(e) => set({ port: Number(e.target.value) })} />
        </label>
      </div>
      <div className="form-grid-2">
        <label className="field">
          <span>{t(socks4 ? "adv.proxyUserId" : "adv.proxyUser")}</span>
          <input className="text-input" value={proxy.username ?? ""} onChange={(e) => set({ username: e.target.value || null })} />
        </label>
        {!socks4 && (
          <label className="field">
            <span>{t("adv.proxyPwd")}</span>
            <PasswordInput value={proxy.password ?? ""} placeholder={hasPassword ? t("credentials.keepSaved") : ""}
              disabled={hasPassword && proxy.password === ""}
              onChange={(password) => set({ password: password || (editingProfile ? undefined : null) })} />
          </label>
        )}
      </div>
      {!socks4 && hasPassword && (
        <label className="checkbox-row">
          <input type="checkbox" checked={proxy.password === ""} onChange={(e) => set({ password: e.target.checked ? "" : undefined })} />
          {t("manager.loginClearSecret")}
        </label>
      )}
    </>
  );
}

export function SessionProxy({ value, onChange, profiles, ssh, jump, onManage }: {
  value: ProxyDraft;
  onChange: (draft: ProxyDraft) => void;
  profiles: Profiles;
  ssh: boolean;
  jump: boolean;
  onManage: (seed?: ProxyConfig) => void;
}) {
  const { t } = useTranslation();
  const { proxy, proxyProfileId } = value;
  const selected = profiles.list.find((p) => p.id === proxyProfileId);
  const named = proxyProfileId !== undefined;
  const { kind } = proxy;
  const inline = !named && ["socks5", "socks4", "http"].includes(kind);
  const unsupported = !named && kind !== "none" && !(ssh && kind === "command") && !inline;
  const choose = (key: string) => {
    if (key.startsWith("profile:")) onChange({ proxy, proxyProfileId: key.slice(8) });
    else onChange({ proxy: { ...proxy, kind: key as ProxyConfig["kind"] }, proxyProfileId: undefined });
  };

  return (
    <>
      <div className="field">
        <span>{t("adv.proxy")}</span>
        <div className="input-with-btn proxy-picker">
          <select className="text-input" aria-label={t("adv.proxy")} value={named ? `profile:${proxyProfileId}` : kind}
            onChange={(e) => choose(e.target.value)}>
            <option value="none">{t("adv.proxyNone")}</option>
            {unsupported && <option value={kind} disabled>{t("proxyProfiles.unsupported")}</option>}
            <optgroup label={t("proxyProfiles.inline")}>
              {types}
              {ssh && <option value="command">{t("adv.proxyCommand")}</option>}
            </optgroup>
            {(profiles.list.length > 0 || named) && (
              <optgroup label={t("proxyProfiles.title")}>
                {named && !selected && <option disabled value={`profile:${proxyProfileId}`}>{t(profiles.loaded ? "proxyProfiles.missing" : "proxyProfiles.loading")}</option>}
                {profiles.list.map((p) => <option key={p.id} value={`profile:${p.id}`}>{p.name} · {proxyEndpoint(p)}</option>)}
              </optgroup>
            )}
          </select>
          {inline && <button type="button" className="btn-secondary" onClick={() => onManage(proxy)}>{t("proxyProfiles.saveAs")}</button>}
          <button type="button" className="btn-secondary" onClick={() => onManage()}>{t("proxyProfiles.manager")}</button>
        </div>
      </div>
      {profiles.error ? <p className="form-error" role="alert">{t("proxyProfiles.loadError")}</p>
        : named && profiles.loaded && !selected && <p className="form-error" role="alert">{t("proxyProfiles.missingProxy")}</p>}
      {inline && <ProxyFields proxy={proxy} onChange={(proxy) => onChange({ proxy, proxyProfileId: undefined })} />}
      {!named && ssh && kind === "command" && (
        <>
          <label className="field">
            <span>{t("adv.proxyCommandLabel")}</span>
            <input className="text-input mono" value={proxy.command ?? ""} placeholder="ssh -W %h:%p bastion"
              onChange={(e) => onChange({ proxy: { ...proxy, command: e.target.value } })} />
          </label>
          <p className="adv-hint">{t("adv.proxyCommandTip")}</p>
        </>
      )}
      {(named || kind !== "none") && jump && <p className="adv-hint">{t("adv.proxyJumpHint")}</p>}
    </>
  );
}
