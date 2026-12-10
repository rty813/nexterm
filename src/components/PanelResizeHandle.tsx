import React from "react";
import { useTranslation } from "react-i18next";

/** Width of a docked right-hand panel, owned (and persisted) by App. */
export interface PanelResize {
  width: number;
  onChange: (width: number) => void;
  /** Keeps a dragged width inside the panel's limits. */
  clamp: (width: number) => number;
  /** Restored by a double click. */
  defaultWidth: number;
}

/**
 * Drag strip on the left edge of a docked panel (`.side-panel` is `position: relative`). The panel
 * sits on the right, so dragging left makes it wider.
 */
export const PanelResizeHandle: React.FC<PanelResize> = ({ width, onChange, clamp, defaultWidth }) => {
  const { t } = useTranslation();
  const start = (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const startX = e.clientX;
    const startW = width;
    const onMove = (ev: PointerEvent) => onChange(clamp(startW + (startX - ev.clientX)));
    const onUp = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      document.body.style.cursor = "";
      document.body.style.userSelect = "";
    };
    document.body.style.cursor = "ew-resize";
    document.body.style.userSelect = "none";
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };
  return <div className="panel-resize" onPointerDown={start} onDoubleClick={() => onChange(defaultWidth)} title={t("monitor.resizeHint")} />;
};
