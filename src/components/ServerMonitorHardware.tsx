import React, { useMemo } from "react";
import { RefreshCw } from "lucide-react";
import { useTranslation } from "react-i18next";
import { backend } from "../services/backend";
import { formatBytes } from "../utils/serverStats";
import { parseHardware } from "../utils/serverHardware";
import { useHostText } from "./ServerMonitorExtras";

export const HardwareView: React.FC<{ paneId: string }> = ({ paneId }) => {
  const { t } = useTranslation();
  // Inventory loads on entry or explicit refresh, independently of the live sampling rate.
  const { text, error, loading, refresh } = useHostText(() => backend.serverStatsHardware(paneId), paneId, 0);
  const devices = useMemo(() => parseHardware(text ?? ""), [text]);
  return (
    <div className="mon-subview">
      <div className="mon-summary-bar">
        <span>{t("monitor.hardware.onDemand")}</span>
        <button type="button" className="icon-btn-xs" title={t("monitor.refresh")}
          onClick={() => void refresh(false)} disabled={loading}>
          <RefreshCw size={13} className={loading ? "spin" : ""} />
        </button>
      </div>
      {error && <p className="adv-hint">{error}</p>}
      {text === null && !error && <div className="side-panel-empty">{t("monitor.loading")}</div>}
      {text !== null && (
        <div className="mon-scroll">
          <p className="mon-note">{t("monitor.hardware.availability")}</p>
          {!devices.length && <div className="side-panel-empty">{t("monitor.hardware.empty")}</div>}
          {devices.map((device, index) => (
            <section className="mon-section-card" key={index}>
              <h4 className="section-heading">{t(`monitor.hardware.${device.kind}`)}</h4>
              <div className="mon-kv mon-hardware-fields">
                {Object.entries(device.fields).map(([key, value]) => (
                  <React.Fragment key={key}>
                    <span>{t(`monitor.hardware.${key}`)}</span>
                    <span className="mono">{["bytes", "usable"].includes(key) ? formatBytes(Number(value)) : value}</span>
                  </React.Fragment>
                ))}
              </div>
            </section>
          ))}
          {text !== null && !devices.some((d) => d.kind === "dimm") && (
            <p className="mon-note">{t("monitor.hardware.memoryAccess")}</p>
          )}
        </div>
      )}
    </div>
  );
};
