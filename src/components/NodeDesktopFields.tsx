import { useTranslation } from "react-i18next";
import { useNodeStore } from "../services/nodes";
import type { DesktopConfig } from "../types/domain";
import { desktopPreset, desktopQualityPresets, nodeDesktopStatus, type DesktopQuality } from "../utils/nodeDesktop";
import { localScale, localWindowModes, windowModeSettings } from "../utils/desktopModes";
import { NodePicker } from "./NodePicker";

export function WindowModeField({ mode, onChange }: {
  mode: DesktopConfig["scale"];
  onChange: (patch: Partial<DesktopConfig>) => void;
}) {
  const { t } = useTranslation();
  return (
    <label className="field">
      <span>{t("desktop.scaleMode")}</span>
      <select className="text-input" value={localScale(mode)} onChange={(e) => onChange(windowModeSettings(localScale(e.target.value)))}>
        {localWindowModes.map((value) => <option key={value} value={value}>{t("desktop.scale." + value)}</option>)}
      </select>
    </label>
  );
}

export function DesktopQualityField({ quality, onChange }: {
  quality: DesktopConfig["quality"];
  onChange: (settings: DesktopQuality) => void;
}) {
  const { t } = useTranslation();
  return (
    <label className="field desktop-quality-field">
      <span>{t("nodes.desktop.quality")}</span>
      <select className="text-input" value={desktopPreset(quality).quality}
        onChange={(e) => onChange(desktopPreset(e.target.value))}>
        {desktopQualityPresets.map((preset) => (
          <option key={preset} value={preset}>{t("nodes.desktop.mode." + preset)}</option>
        ))}
      </select>
    </label>
  );
}

type Props = {
  node: string | null;
  onNode: (value: string | null) => void;
  desktop: DesktopConfig;
  onChange: (patch: Partial<DesktopConfig>) => void;
};

export function NodeDesktopFields({ node, onNode, desktop, onChange }: Props) {
  const { t } = useTranslation();
  const { status } = useNodeStore();
  const availability = nodeDesktopStatus(node ? status[node] : undefined);
  return (
    <>
      <NodePicker protocol="rdp" value={node} onChange={onNode} required />
      {node && availability !== "unknown" && availability !== "control" && (
        <p className="adv-hint" role="status">{t(`nodes.desktop.availability.${availability}`)}</p>
      )}
      <div className="form-grid-2">
        <DesktopQualityField quality={desktop.quality} onChange={onChange} />
        <WindowModeField mode={desktop.scale} onChange={onChange} />
      </div>
      <div className="form-grid-2">
        <label className="field">
          <span>{t("desktop.windowsKeys")}</span>
          <select className="text-input" value={desktop.windowsKeys} disabled={desktop.viewOnly}
            onChange={(e) => onChange({ windowsKeys: e.target.value as DesktopConfig["windowsKeys"] })}>
            <option value="remote">{t("desktop.windowsKeysRemote")}</option>
            <option value="fullscreen">{t("desktop.windowsKeysFullscreen")}</option>
            <option value="local">{t("desktop.windowsKeysLocal")}</option>
          </select>
        </label>
        <label className="field">
          <span>{t("desktop.audio")}</span>
          <select className="text-input" value={desktop.audio} onChange={(e) => onChange({ audio: e.target.value as "off" | "local" })}>
            <option value="off">{t("desktop.audioOff")}</option>
            <option value="local">{t("desktop.audioLocal")}</option>
          </select>
        </label>
      </div>
      <div className="desktop-checks">
        <label className="checkbox-row">
          <input type="checkbox" checked={desktop.viewOnly} onChange={(e) => onChange({ viewOnly: e.target.checked })} />
          {t("nodes.desktop.viewOnly")}
        </label>
        <label className="checkbox-row">
          <input type="checkbox" disabled={desktop.viewOnly} checked={desktop.clipboard && !desktop.viewOnly}
            onChange={(e) => onChange({ clipboard: e.target.checked })} />
          {t("nodes.desktop.clipboard")}
        </label>
        <label className="checkbox-row" title={t("desktop.clipboardFilesTip")}>
          <input type="checkbox" disabled={desktop.viewOnly || !desktop.clipboard}
            checked={desktop.clipboard && !desktop.viewOnly && desktop.clipboardFiles}
            onChange={(e) => onChange({ clipboardFiles: e.target.checked })} />
          {t("desktop.clipboardFiles")}
        </label>
        <label className="checkbox-row">
          <input type="checkbox" checked={desktop.hardwareEncoding} onChange={(e) => onChange({ hardwareEncoding: e.target.checked })} />
          {t("nodes.desktop.hardware")}
        </label>
      </div>
    </>
  );
}
