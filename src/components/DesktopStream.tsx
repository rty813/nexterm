import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowDown, ChevronDown, ChevronUp, Eye, Gauge, Monitor, PanelTop, Timer, X } from "lucide-react";
import type { DesktopStats } from "../services/backend";
import {
  formatRate, HISTORY_LENGTH, parseOverlay, preference, remember, sample, sparkPath,
  type CanvasRate, type RatePoint, type OverlayPreferences,
} from "../utils/desktopMetrics";

const overlayKey = "nexterm.desktop.overlay";

export function useDesktopOverlay() {
  const [overlay, setOverlay] = useState(() => parseOverlay(preference(overlayKey)));
  function update(change: Partial<OverlayPreferences>) {
    const next = { ...overlay, ...change };
    setOverlay(next);
    remember(overlayKey, JSON.stringify(next));
  }
  return { overlay, update };
}

function Plot({ data, field }: { data: RatePoint[]; field: keyof RatePoint }) {
  return (
    <svg viewBox="-1 0 96 23" preserveAspectRatio="none" className={"desk-plot desk-" + field} aria-hidden>
      <path d="M0 21H94M0 11H94" stroke="currentColor" strokeOpacity=".16" strokeWidth="1" />
      <path d={sparkPath(data, field)} fill="none" stroke="currentColor" strokeWidth="1.5"
        strokeLinecap="round" strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
    </svg>
  );
}

type Props = ReturnType<typeof useDesktopOverlay> & {
  canvasRate: CanvasRate;
  stats: DesktopStats | null;
  remote: { w: number; h: number };
  visible: boolean;
};

export function DesktopStream({ overlay, update, stats, remote, visible, canvasRate }: Props) {
  const { t } = useTranslation();
  const [series, setSeries] = useState<RatePoint[]>([]);
  const latest = useRef(stats);
  const readout = useRef<HTMLElement>(null);
  const { mode, expanded, corner } = overlay;
  const bar = mode === "bar";
  const shown = Boolean(visible && mode !== "hidden" && stats?.codec && remote.w && remote.h);
  useLayoutEffect(() => { latest.current = stats; }, [stats]);
  useLayoutEffect(() => {
    const el = readout.current;
    const pane = el?.parentElement;
    if (!shown || !bar || !el || !pane) return;
    const measure = () => pane.style.setProperty("--hud-height", el.offsetHeight + "px");
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => { observer.disconnect(); pane.style.removeProperty("--hud-height"); };
  }, [bar, shown]);
  useEffect(() => {
    if (!shown) return;
    const sync = () => {
      canvasRate.track(!document.hidden);
      setSeries([]);
    };
    sync();
    document.addEventListener("visibilitychange", sync);
    const timer = window.setInterval(() => {
      const fps = canvasRate.read();
      if (fps === null || !latest.current) return;
      const point = { ...sample(latest.current), fps };
      setSeries((prev) => [...prev.slice(1 - HISTORY_LENGTH), point]);
    }, 1000);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", sync);
      canvasRate.track(false);
    };
  }, [canvasRate, shown]);

  if (!shown || !stats) return null;
  const node = !("sentKbps" in stats);
  const { kbps, delay } = sample(stats);
  const fps = series[series.length - 1]?.fps;
  const toggle = t(expanded ? "nodes.desktop.collapse" : "nodes.desktop.expand");
  const fpsLabel = t("nodes.desktop.displayFps");
  const delayLabel = t(node ? "nodes.desktop.rtt" : "nodes.desktop.updateDelay");
  const size = remote.w + " × " + remote.h;
  const details: [string, string | number][] = [
    [t("nodes.desktop.size"), size], [t("nodes.desktop.codec"), stats.codec],
  ];
  if (node) {
    details.push([t("nodes.desktop.targetRate"), formatRate(stats.targetKbps)],
      [t("nodes.desktop.encode"), stats.encodeMs.toFixed(1) + " ms"],
      [t("nodes.desktop.queued"), stats.queuedFrames]);
  } else {
    details.push([t("nodes.desktop.outbound"), formatRate(stats.sentKbps)],
      [t("nodes.desktop.pendingDisplay"), stats.queuedFrames]);
    if (stats.protocol === "vnc") {
      details.push([t("nodes.desktop.jpeg"), stats.jpegQuality ?? t("nodes.desktop.noJpeg")],
        [t("nodes.desktop.compression"), stats.compression ?? "—"]);
    }
  }
  return (
    <aside ref={readout} className={"desk-stream desk-stream-" + mode + (expanded ? " is-open" : "")}
      data-corner={corner} aria-label={t("nodes.desktop.telemetry")}
      onKeyDown={(e) => e.stopPropagation()} onKeyUp={(e) => e.stopPropagation()}>
      <div className="desk-stream-summary">
        {stats.viewOnly && <Eye size={13} aria-label={t("nodes.desktop.viewOnly")} />}
        <span className="desk-fps" title={fpsLabel}>
          <Gauge size={13} /><b>{fps === undefined ? "—" : Math.round(fps)}</b>fps
          {bar && expanded && <Plot data={series} field="fps" />}
        </span>
        <span className="desk-kbps" title={t("nodes.desktop.inbound")}>
          <ArrowDown size={13} /><b>{formatRate(kbps)}</b>
          {bar && expanded && <Plot data={series} field="kbps" />}
        </span>
        {delay !== null && <span className="desk-delay" title={delayLabel}>
          <Timer size={13} /><b>{Math.round(delay)}</b>ms
          {bar && expanded && <Plot data={series} field="delay" />}
        </span>}
        {bar && expanded && <span className="desk-stream-inline">{size} · {stats.codec}</span>}
        <button type="button" aria-label={toggle} title={toggle} aria-expanded={expanded}
          onClick={() => update({ expanded: !expanded })}>
          {expanded ? <ChevronUp size={14} /> : <ChevronDown size={14} />}
        </button>
      </div>
      {expanded && <>
        {!bar && <div className="desk-stream-graphs">
          <div><span>{fpsLabel}</span><Plot data={series} field="fps" /></div>
          <div><span>{t("nodes.desktop.inbound")}</span><Plot data={series} field="kbps" /></div>
          {delay !== null && <div><span>{delayLabel}</span><Plot data={series} field="delay" /></div>}
        </div>}
        <div className="desk-stream-detail">
          {details.slice(bar ? 2 : 0).map(([name, value]) =>
            <span key={name}>{name}<b>{value}</b></span>)}
          <div className="desk-stream-switch">
            <button type="button" title={t(bar ? "nodes.desktop.panel" : "nodes.desktop.bar")}
              aria-label={t(bar ? "nodes.desktop.panel" : "nodes.desktop.bar")}
              onClick={() => update({ mode: bar ? "panel" : "bar" })}>
              {bar ? <Monitor size={13} /> : <PanelTop size={13} />}
            </button>
            <button type="button" title={t("nodes.desktop.hidden")} aria-label={t("nodes.desktop.hidden")}
              onClick={() => update({ mode: "hidden" })}><X size={13} /></button>
          </div>
        </div>
      </>}
    </aside>
  );
}
