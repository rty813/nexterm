import React from "react";
import { useTranslation } from "react-i18next";
import { Bot, Pause, Play, Square } from "lucide-react";
import type { AiControl, AiControlMode } from "../types/domain";

/** The bar on top of a pane an MCP agent holds: what it does now, pause / resume, take back. */
export const AiControlBanner: React.FC<{
  control: AiControl;
  onControl: (mode: AiControlMode | null) => void;
}> = ({ control, onControl }) => {
  const { t } = useTranslation();
  return (
    <div className={`pane-ai-banner ${control.mode === "paused" ? "ai-paused" : ""}`} onMouseDown={(e) => e.stopPropagation()}>
      <Bot size={13} />
      <span className="pane-ai-state">{control.mode === "active" ? t("ai.active") : t("ai.paused")}</span>
      {control.activity && (
        <code className="pane-ai-activity" title={control.activity}>
          {control.activity}
        </code>
      )}
      <span className="pane-ai-spacer" />
      {control.mode === "active" ? (
        <button type="button" title={t("ai.pauseTip")} onClick={() => onControl("paused")}>
          <Pause size={12} /> {t("ai.pause")}
        </button>
      ) : (
        <button type="button" title={t("ai.resumeTip")} onClick={() => onControl("active")}>
          <Play size={12} /> {t("ai.resume")}
        </button>
      )}
      <button type="button" className="pane-ai-stop" title={t("ai.stopTip")} onClick={() => onControl(null)}>
        <Square size={11} /> {t("ai.stop")}
      </button>
    </div>
  );
};
