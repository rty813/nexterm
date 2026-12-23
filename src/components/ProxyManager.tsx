import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Network, Plus, Trash2, X } from "lucide-react";
import { backend } from "../services/backend";
import { useProxyProfiles } from "../services/proxyProfiles";
import type { ProxyConfig, ProxyProfileInput } from "../types/domain";
import { proxyEndpoint, validProxy } from "../utils/sessionProxy";
import { ProxyFields } from "./SessionProxy";
import { useCloseGuard } from "./useCloseGuard";

const EMPTY_PROXY: ProxyConfig = { kind: "socks5", host: "", port: 1080 };

export function ProxyManager({ profiles, seed, onUse, onClose }: {
  profiles?: ReturnType<typeof useProxyProfiles>;
  seed?: ProxyConfig;
  onUse?: (id: string) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const ownProfiles = useProxyProfiles(!profiles);
  const { list, loaded, error: loadError } = profiles ?? ownProfiles;
  const formId = useId();
  // Undefined opens the first saved proxy (or the supplied seed). Null starts a blank proxy.
  const [selectedId, setSelectedId] = useState<string | null>();
  const [edits, setEdits] = useState<ProxyProfileInput>();
  const [deleting, setDeleting] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<{ text: string; error?: boolean }>();

  const seeded = selectedId === undefined && seed;
  const activeId = edits?.id ?? selectedId;
  const saved = activeId === undefined && !seeded ? list[0] : list.find((p) => p.id === activeId);
  const original: ProxyProfileInput | undefined = saved ? {
    id: saved.id,
    name: saved.name,
    proxy: { kind: saved.kind, host: saved.host, port: saved.port, username: saved.username },
  } : selectedId === null || seeded ? { name: "", proxy: seeded || EMPTY_PROXY } : undefined;
  const draft = edits ?? original;
  const dirty = !!edits && JSON.stringify(edits) !== JSON.stringify(original);
  const { requestClose, prompt } = useCloseGuard(dirty, onClose, !busy);

  const pick = (id: string | null) => {
    if (dirty) {
      setNotice({ text: t("proxyProfiles.saveFirst"), error: true });
      return;
    }
    setSelectedId(id);
    setEdits(undefined);
    setDeleting(false);
    setNotice(undefined);
  };

  const apply = async (action: () => Promise<void>) => {
    if (busy) return;
    setBusy(true);
    setNotice(undefined);
    try {
      await action();
    } catch (err) {
      const code = String(err);
      setNotice({ text: t([`proxyProfiles.${code}`, `cfgSync.err.${code}`], { defaultValue: code }), error: true });
    } finally {
      setBusy(false);
    }
  };

  const save = () => {
    if (!draft || !dirty || loadError) return;
    if (!draft.name.trim() || !validProxy(draft.proxy)) {
      setNotice({ text: t("proxyProfiles.invalidProxy"), error: true });
      return;
    }
    void apply(async () => {
      const id = await backend.saveProxyProfile(draft);
      if (!draft.id && onUse) {
        onUse(id);
        return;
      }
      setSelectedId(id);
      setEdits(undefined);
      setNotice({ text: t("proxyProfiles.saved") });
    });
  };

  const remove = () => {
    if (!saved || dirty || saved.usedBy > 0) return;
    setDeleting(false);
    void apply(async () => {
      await backend.deleteProxyProfile(saved.id);
      setSelectedId(list.find((p) => p.id !== saved.id)?.id ?? saved.id);
      setEdits(undefined);
    });
  };

  return (
    <div className="modal-backdrop" onMouseDown={busy ? undefined : requestClose}>
      <div className="modal-panel quick-manager proxy-manager" role="dialog" aria-modal="true" aria-label={t("proxyProfiles.manager")} onMouseDown={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <h3>{t("proxyProfiles.manager")}</h3>
          <button type="button" className="icon-btn" onClick={requestClose} disabled={busy} aria-label={t("titlebar.close")}><X size={16} /></button>
        </div>
        {prompt}
        {saved && deleting && (
          <div className="manager-banner qm-banner banner-danger" role="alertdialog" aria-label={t("proxyProfiles.delete")}>
            <span>{t("proxyProfiles.confirm", { name: saved.name })}</span>
            <button type="button" className="btn-danger btn-sm" disabled={busy || dirty || saved.usedBy > 0} onClick={remove}>{t("proxyProfiles.delete")}</button>
            <button type="button" className="btn-ghost btn-sm" onClick={() => setDeleting(false)}>{t("sessionModal.cancel")}</button>
          </div>
        )}
        <div className="qm-body">
          <div className="qm-list-pane">
            <div className="qm-list" role="group" aria-label={t("proxyProfiles.title")}>
              {list.map((profile) => (
                <button key={profile.id} type="button" className={`qm-item${profile.id === saved?.id ? " selected" : ""}`}
                  title={proxyEndpoint(profile)} aria-pressed={profile.id === saved?.id}
                  disabled={busy} onClick={() => { if (profile.id !== saved?.id) pick(profile.id); }}>
                  <Network size={13} />
                  <span className="qm-item-label">{profile.name}</span>
                  <span className="qm-kbd">{profile.kind.toUpperCase()}</span>
                </button>
              ))}
              {!loaded && <div className="qm-empty">{t("proxyProfiles.loading")}</div>}
              {loadError && <div className="qm-empty" role="alert">{t("proxyProfiles.loadError")}</div>}
            </div>
            <div className="qm-list-tools">
              <button type="button" className="btn-ghost btn-sm" disabled={busy || !loaded || !!loadError} onClick={() => pick(null)}>
                <Plus size={14} />{t("proxyProfiles.add")}
              </button>
              <button type="button" className="icon-btn-xs" disabled={busy || dirty || !saved || saved.usedBy > 0}
                title={t(saved?.usedBy ? "proxyProfiles.proxyInUse" : "proxyProfiles.delete")} aria-label={t("proxyProfiles.delete")}
                onClick={() => setDeleting(true)}><Trash2 size={14} /></button>
            </div>
          </div>
          {draft ? (
            <form key={draft.id ?? "new"} id={formId} className="qm-form" onSubmit={(e) => { e.preventDefault(); save(); }}>
              <fieldset className="proxy-manager-fields" disabled={busy}>
                <label className="field">
                  <span>{t("credentials.name")}</span>
                  <input autoFocus={!draft.id} className="text-input" value={draft.name} onChange={(e) => setEdits({ ...draft, name: e.target.value })} />
                </label>
                <ProxyFields editingProfile proxy={draft.proxy} hasPassword={saved?.hasPassword}
                  onChange={(proxy) => setEdits({ ...draft, proxy })} />
                {saved && <p className="adv-hint">{t("credentials.usedBy", { count: saved.usedBy })}</p>}
              </fieldset>
            </form>
          ) : (
            loaded && !loadError && <div className="qm-form"><p className="qm-placeholder">{t("proxyProfiles.empty")}</p></div>
          )}
        </div>
        {notice && <div className={`qm-notice${notice.error ? " error" : ""}`} role={notice.error ? "alert" : "status"}>{notice.text}</div>}
        <div className="qm-footer">
          <span className="toolbar-spacer" />
          {dirty && <button type="button" className="btn-ghost" disabled={busy} onClick={() => { setEdits(undefined); setNotice(undefined); }}>{t("credentials.revert")}</button>}
          <button type="button" className="btn-ghost" disabled={busy} onClick={requestClose}>{t("titlebar.close")}</button>
          {onUse && saved && <button type="button" className="btn-secondary" disabled={busy || dirty} onClick={() => onUse(saved.id)}>{t("proxyProfiles.use")}</button>}
          <button type="submit" className="btn-primary" form={formId} disabled={busy || !dirty || !!loadError}>
            {t(draft && !draft.id && onUse ? "proxyProfiles.saveUse" : "credentials.save")}
          </button>
        </div>
      </div>
    </div>
  );
}
