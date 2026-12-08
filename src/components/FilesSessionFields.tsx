import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { backend } from "../services/backend";
import type { FilesConfig } from "../types/domain";
import { FILES_DEFAULT_PORTS, filesDefaultPort, parseFilesUrl } from "../utils/filesSession";

interface Props {
  cfg: FilesConfig;
  onCfg: (patch: Partial<FilesConfig>) => void;
  host: string;
  port: number;
  onHost: (host: string) => void;
  onPort: (port: number) => void;
  onUsername: (username: string) => void;
  /** Login fields (with the credential picker) rendered by the session form. */
  login: React.ReactNode;
}

/** The connection part of the session form for file manager sessions (SFTP / SCP / FTP / FTPS / WebDAV / S3). */
export const FilesSessionFields: React.FC<Props> = ({ cfg, onCfg, host, port, onHost, onPort, onUsername, login }) => {
  const { t } = useTranslation();
  const s3 = cfg.backend === "s3";
  const ftp = cfg.backend === "ftp" || cfg.backend === "ftps";
  const http = cfg.backend === "webdav" || s3;

  /** Change fields that move the default port, keeping a port the user typed. */
  const repoint = (patch: Partial<FilesConfig>) => {
    const next = { ...cfg, ...patch };
    onCfg(patch);
    if (!port || FILES_DEFAULT_PORTS.includes(port)) onPort(filesDefaultPort(next));
  };

  // "ftp://user@host:2121/pub" typed or pasted into the host box fills the form.
  const onHostInput = (value: string) => {
    const p = parseFilesUrl(value);
    if (!p) {
      onHost(value);
      return;
    }
    const next = { ...cfg, backend: p.backend, ...p.patch };
    onCfg({ backend: p.backend, ...p.patch });
    onHost(p.host);
    onPort(p.port || filesDefaultPort(next));
    if (p.username) onUsername(p.username);
  };

  return (
    <>
      {(ftp || http) && (
      <div className="form-grid-3">
        {ftp && (
          <label className="field" title={t("files.form.ftpModeTip")}>
            <span>{t("files.form.ftpMode")}</span>
            <select className="text-input" value={cfg.ftpMode === "active" ? "active" : "passive"} onChange={(e) => onCfg({ ftpMode: e.target.value as FilesConfig["ftpMode"] })}>
              <option value="passive">{t("files.form.passive")}</option>
              <option value="active">{t("files.form.active")}</option>
            </select>
          </label>
        )}
        {cfg.backend === "ftps" && (
          <label className="field">
            <span>{t("files.form.ftpsMode")}</span>
            <select className="text-input" value={cfg.ftpsMode === "implicit" ? "implicit" : "explicit"} onChange={(e) => repoint({ ftpsMode: e.target.value as FilesConfig["ftpsMode"] })}>
              <option value="explicit">{t("files.form.explicit")}</option>
              <option value="implicit">{t("files.form.implicit")}</option>
            </select>
          </label>
        )}
        {http && (
          <label className="field">
            <span>{t("files.form.scheme")}</span>
            <select className="text-input" value={cfg.https ? "https" : "http"} onChange={(e) => repoint({ https: e.target.value === "https" })}>
              <option value="https">HTTPS</option>
              <option value="http">HTTP</option>
            </select>
          </label>
        )}
      </div>
      )}

      <div className="form-grid-3">
        <label className="field col-span-2">
          <span>{s3 ? t("files.form.endpoint") : t("sessionModal.host")}</span>
          <input
            type="text"
            className="text-input"
            placeholder={s3 ? t("files.form.endpointPlaceholder") : t("files.form.hostPlaceholder")}
            value={host}
            onChange={(e) => onHostInput(e.target.value)}
            required={!s3}
            autoFocus={!host}
          />
        </label>
        <label className="field">
          <span>{t("sessionModal.port")}</span>
          <input type="number" className="text-input" value={port} min={1} max={65535} onChange={(e) => onPort(Number(e.target.value))} required />
        </label>
      </div>

      {s3 && (
        <div className="form-grid-2">
          <label className="field">
            <span>{t("files.form.region")}</span>
            <input type="text" className="text-input" placeholder="us-east-1" value={cfg.region} onChange={(e) => onCfg({ region: e.target.value })} />
          </label>
          <label className="field" title={t("files.form.bucketTip")}>
            <span>{t("files.form.bucket")}</span>
            <input type="text" className="text-input" placeholder={t("files.form.bucketPlaceholder")} value={cfg.bucket} onChange={(e) => onCfg({ bucket: e.target.value })} />
          </label>
        </div>
      )}

      {login}

      <div className="form-grid-2">
        {cfg.backend === "webdav" && (
          <label className="field">
            <span>{t("files.form.basePath")}</span>
            <input type="text" className="text-input" placeholder="/remote.php/dav/files/me/" value={cfg.basePath} onChange={(e) => onCfg({ basePath: e.target.value })} />
          </label>
        )}
        <label className="field">
          <span>{t("files.form.path")}</span>
          <input type="text" className="text-input" placeholder={t("files.form.pathPlaceholder")} value={cfg.path} onChange={(e) => onCfg({ path: e.target.value })} />
        </label>
      </div>

      <div className="desktop-checks">
        {s3 && (
          <label className="checkbox-row" title={t("files.form.pathStyleTip")}>
            <input type="checkbox" checked={cfg.pathStyle} onChange={(e) => onCfg({ pathStyle: e.target.checked })} />
            <span>{t("files.form.pathStyle")}</span>
          </label>
        )}
        {(cfg.backend === "ftps" || http) && (
          <label className="checkbox-row" title={t("files.form.insecureTip")}>
            <input type="checkbox" checked={cfg.insecure} onChange={(e) => onCfg({ insecure: e.target.checked })} />
            <span>{t("files.form.insecure")}</span>
          </label>
        )}
      </div>
    </>
  );
};

/** FTP servers that do not speak UTF-8 (GBK and others): the file name encoding. */
export const FilesCharsetField: React.FC<{ value: string; onChange: (v: string) => void }> = ({ value, onChange }) => {
  const { t } = useTranslation();
  const [charsets, setCharsets] = useState<string[]>([]);
  useEffect(() => {
    void backend.listCharsets().then(setCharsets);
  }, []);
  return (
    <label className="field" title={t("files.form.charsetTip")}>
      <span>{t("files.form.charset")}</span>
      <select className="text-input" value={value} onChange={(e) => onChange(e.target.value)}>
        <option value="">UTF-8 ({t("adv.default")})</option>
        {charsets
          .filter((c) => c !== "UTF-8")
          .map((c) => (
            <option key={c} value={c}>
              {c}
            </option>
          ))}
      </select>
    </label>
  );
};
