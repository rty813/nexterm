import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Pencil, Plus, Trash2, X } from "lucide-react";
import { backend } from "../services/backend";
import type { useProxyProfiles } from "../services/proxyProfiles";
import type { ProxyConfig, ProxyProfileInput, ProxyProfileSummary } from "../types/domain";
import { validProxy, type ProxyDraft } from "../utils/sessionProxy";
import { PasswordInput } from "./PasswordInput";
import { useCloseGuard } from "./useCloseGuard";

type Profiles = ReturnType<typeof useProxyProfiles>;

const types = (
  <>
    <option value="socks5">SOCKS5</option>
    <option value="socks4">SOCKS4</option>
    <option value="http">HTTP CONNECT</option>
  </>
);

function endpoint(p: ProxyProfileSummary) {
  return `${p.kind.toUpperCase()} · ${p.host}:${p.port}`;
}

/** Shared by the inline proxy and named profile editors. SOCKS4 only takes a user ID. */
function ProxyFields({ proxy, onChange, hasPassword, editingProfile }: {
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
                {profiles.list.map((p) => <option key={p.id} value={`profile:${p.id}`}>{p.name} · {endpoint(p)}</option>)}
              </optgroup>
            )}
          </select>
          {inline && <button type="button" className="btn-secondary" onClick={() => onManage(proxy)}>{t("proxyProfiles.saveAs")}</button>}
          <button type="button" className="btn-secondary" onClick={() => onManage()}>{t("proxyProfiles.manage")}</button>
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

export function ProxyProfileManager({ profiles, seed, onUse, onClose }: {
  profiles: Profiles;
  seed?: ProxyConfig;
  onUse?: (id: string) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState<ProxyProfileInput | null>(() => seed ? { name: "", proxy: seed } : null);
  const [dirty, setDirty] = useState(false);
  const [deleting, setDeleting] = useState<ProxyProfileSummary | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const saved = profiles.list.find((p) => p.id === draft?.id);
  const { requestClose, prompt } = useCloseGuard(dirty, () => { if (!busy) onClose(); });
  const edit = (next: ProxyProfileInput | null) => {
    setError("");
    setDeleting(null);
    setDirty(false);
    setDraft(next);
  };
  const apply = async (action: () => Promise<void>) => {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      await action();
      edit(null);
    } catch (err) {
      const code = String(err);
      setError(t([`proxyProfiles.${code}`, `cfgSync.err.${code}`], { defaultValue: code }));
    } finally {
      setBusy(false);
    }
  };
  const save = () => {
    if (!draft?.name.trim() || !validProxy(draft.proxy)) return setError(t("proxyProfiles.invalidProxy"));
    void apply(async () => {
      const id = await backend.saveProxyProfile(draft);
      if (!draft.id && onUse) onUse(id);
    });
  };

  return (
    <div className="modal-backdrop" onMouseDown={requestClose}>
      <div className="modal-panel modal-lg proxy-manager" role="dialog" aria-modal="true" aria-label={t("proxyProfiles.title")} onMouseDown={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <h3>{t("proxyProfiles.title")}</h3>
          <button type="button" className="icon-btn" onClick={requestClose} aria-label={t("titlebar.close")}><X size={16} /></button>
        </div>
        {prompt}
        <form className="modal-body" onSubmit={(e) => { e.preventDefault(); if (draft) save(); }}>
          <p className="adv-hint">{t("proxyProfiles.hint")} {t("credentials.storageHint")}</p>
          {draft ? (
            <>
              <label className="field">
                <span>{t("credentials.name")}</span>
                <input autoFocus className="text-input" value={draft.name} onChange={(e) => { setDirty(true); setDraft({ ...draft, name: e.target.value }); }} />
              </label>
              <ProxyFields editingProfile proxy={draft.proxy} hasPassword={saved?.hasPassword}
                onChange={(proxy) => { setDirty(true); setDraft({ ...draft, proxy }); }} />
              {saved && <p className="adv-hint">{t("credentials.usedBy", { count: saved.usedBy })}</p>}
            </>
          ) : (
            <>
              {deleting && (
                <div className="manager-banner banner-danger" role="alertdialog">
                  <span>{t("proxyProfiles.confirm", { name: deleting.name })}</span>
                  <button type="button" className="btn-danger btn-sm" disabled={busy} onClick={() => void apply(() => backend.deleteProxyProfile(deleting.id))}>{t("proxyProfiles.delete")}</button>
                  <button type="button" className="btn-ghost btn-sm" disabled={busy} onClick={() => setDeleting(null)}>{t("sessionModal.cancel")}</button>
                </div>
              )}
              {!profiles.error && !profiles.list.length && <p className="muted">{t(profiles.loaded ? "proxyProfiles.empty" : "proxyProfiles.loading")}</p>}
              {profiles.list.map((profile) => {
                const { id, name, kind, host, port, username, usedBy } = profile;
                return (
                  <div key={id} className="proxy-profile-row">
                    <div>
                      <strong>{name}</strong>
                      <p className="adv-hint">{endpoint(profile)} · {t("credentials.usedBy", { count: usedBy })}</p>
                    </div>
                    {onUse && <button type="button" className="btn-secondary btn-sm" disabled={busy} onClick={() => onUse(id)}>{t("proxyProfiles.use")}</button>}
                    <button type="button" className="icon-btn" title={t("proxyProfiles.edit")} aria-label={t("proxyProfiles.edit")} disabled={busy}
                      onClick={() => edit({ id, name, proxy: { kind, host, port, username } })}><Pencil size={14} /></button>
                    <button type="button" className="icon-btn danger-hover" title={t(usedBy ? "proxyProfiles.proxyInUse" : "proxyProfiles.delete")} aria-label={t("proxyProfiles.delete")} disabled={busy || usedBy > 0}
                      onClick={() => setDeleting(profile)}><Trash2 size={14} /></button>
                  </div>
                );
              })}
            </>
          )}
          {(error || profiles.error) && <p className="form-error" role="alert">{error || t("proxyProfiles.loadError")}</p>}
          <div className="modal-footer">
            {draft ? (
              <>
                <button type="button" className="btn-ghost" disabled={busy} onClick={() => seed ? requestClose() : edit(null)}>{t("sessionModal.cancel")}</button>
                <button type="submit" className="btn-primary" disabled={busy}>{t(!draft.id && onUse ? "proxyProfiles.saveUse" : "credentials.save")}</button>
              </>
            ) : (
              <>
                <button type="button" className="btn-ghost" onClick={requestClose} disabled={busy}>{t("titlebar.close")}</button>
                <button type="button" className="btn-primary" disabled={busy || !!profiles.error}
                  onClick={() => edit({ name: "", proxy: { kind: "socks5", host: "", port: 1080 } })}><Plus size={14} />{t("proxyProfiles.add")}</button>
              </>
            )}
          </div>
        </form>
      </div>
    </div>
  );
}
