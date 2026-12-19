import { useCallback, useEffect, useId, useRef, useState } from "react";
import { Check, ChevronDown, Columns3, Loader2, Monitor, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { backend, type NodeDesktopMonitors } from "../services/backend";
import { acceptNodeMonitors, canSelectMonitor, preferredMonitor } from "../utils/nodeMonitors";
import { currentDesktopChannel } from "../utils/desktopView";

interface Selection {
  layout: NodeDesktopMonitors | null;
  pending: number | null;
  error: string;
  interrupted?: boolean;
  remember?: boolean;
}

const initial: Selection = { layout: null, pending: null, error: "" };

/** The command queues a request. Only the subsequent node revision confirms
 * which source is being captured, even if the new image has the same size. */
export function useNodeMonitors(
  pane: string,
  enabled: boolean,
  held: boolean,
  onSwitch: (waiting: boolean) => void,
  storageKey: string | null,
  channel: { readonly current: number | undefined },
) {
  const { t } = useTranslation();
  const [state, setState] = useState<Selection>(initial);
  const current = useRef(initial);
  const restored = useRef(false);
  const commit = (next: Selection) => {
    current.current = next;
    setState(next);
  };

  useEffect(() => {
    if (!enabled) return;
    let active = true;
    const un = backend.onNodeDesktopMonitors((next) => {
      if (!active || !currentDesktopChannel(channel.current, next)) return;
      const { layout, pending } = current.current;
      const update = acceptNodeMonitors(pane, layout, next);
      if (!update || update === layout) return;
      if (layout) onSwitch(false);
      const interrupted = pending !== null && pending !== update.selected;
      if (storageKey && pending !== null && pending === update.selected && current.current.remember) {
        try { localStorage.setItem(storageKey, String(pending)); } catch { /* Storage may be disabled. */ }
      }
      commit({ layout: update, pending: null, error: "", interrupted });
    });
    return () => {
      active = false;
      if (current.current.pending !== null) onSwitch(false);
      restored.current = false;
      commit(initial);
      void un.then((remove) => remove());
    };
  }, [pane, enabled, onSwitch, storageKey, channel]);

  useEffect(() => {
    if (!state.error && !state.interrupted) return;
    const timer = window.setTimeout(() => {
      if (current.current === state) commit({ ...state, error: "", interrupted: false });
    }, 5000);
    return () => window.clearTimeout(timer);
  }, [state]);

  const select = useCallback(async (id: number, remember = true) => {
    const { layout } = state;
    if (!enabled || !layout || !canSelectMonitor(current.current.layout, layout.revision, id,
      held || current.current.pending !== null)) return;
    restored.current = true;
    const request = { layout, pending: id, error: "", remember };
    onSwitch(true);
    commit(request);
    try {
      await backend.desktopMonitor(pane, layout.revision, id);
    } catch (error) {
      // An answered request may have been superseded by a newer topology.
      if (current.current !== request) return;
      onSwitch(false);
      commit({ layout, pending: null, error: String(error) || t("nodes.desktop.monitorFailed") });
    }
  }, [enabled, state, held, onSwitch, pane, t]);

  useEffect(() => {
    // Consume the preference once, never fight hot-plug changes or replay a
    // failed switch. An absent screen falls back without erasing its number.
    if (!enabled || !storageKey || !state.layout || held || restored.current) return;
    restored.current = true;
    let value: string | null;
    try { value = localStorage.getItem(storageKey); } catch { return; }
    const id = preferredMonitor(value, state.layout);
    if (id !== null && id !== state.layout.selected) void select(id, false);
  }, [enabled, storageKey, state.layout, held, select]);
  return { ...state, error: state.interrupted ? t("nodes.desktop.monitorChanged") : state.error, select };
}

interface Props {
  layout: NodeDesktopMonitors;
  pending: number | null;
  visible: boolean;
  held: boolean;
  select: (id: number) => void;
}

/** Provide one-click choices in physical order and a compact menu when
 * there are many screens or the pane is narrow. */
export function NodeMonitorControl({ layout, pending, visible, held, select }: Props) {
  const { t } = useTranslation();
  const menuId = useId();
  const [open, setOpen] = useState(false);
  const group = useRef<HTMLDivElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const toggle = useRef<HTMLButtonElement>(null);
  const { selected, monitors } = layout;
  const disabled = held || pending !== null;
  const all = t("nodes.desktop.allMonitors");
  const choices = [
    ...monitors.map((m) => ({
      id: m.id,
      name: t("nodes.desktop.monitor", { id: m.id }),
      primary: m.primary,
      size: `${m.width} × ${m.height}`,
    })),
    { id: 0, name: all, primary: false, size: "" },
  ];
  const current = choices.find((m) => m.id === selected);
  const showRow = monitors.length <= 4 && monitors.every((m) => m.id < 100);
  const dismiss = () => {
    setOpen(false);
    toggle.current?.focus({ preventScroll: true });
  };
  useEffect(() => {
    if (!open) return;
    if (!visible || disabled) {
      setOpen(false);
      return;
    }
    panel.current?.focus({ preventScroll: true });
    const outside = (e: Event) => {
      if (e.target instanceof Node && !group.current?.contains(e.target)) setOpen(false);
    };
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("focusin", outside, true);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("focusin", outside, true);
    };
  }, [open, visible, disabled]);

  return (
    <div ref={group} className={`desktop-monitors${showRow ? " with-row" : ""}`} role="group"
      aria-label={t("nodes.desktop.monitors")} aria-busy={pending !== null}
      title={held ? t("nodes.desktop.monitorBlocked") : undefined}>
      {showRow && <div className="desktop-monitor-row">
        {choices.map((m) => (
          <button key={m.id} type="button" disabled={disabled} aria-pressed={m.id === selected}
            aria-label={m.name}
            title={held ? t("nodes.desktop.monitorBlocked") : [m.name, m.primary && t("nodes.desktop.primaryMonitor"), m.size].filter(Boolean).join(" · ")}
            onClick={() => { setOpen(false); select(m.id); }}>
            {pending === m.id ? <Loader2 className="desktop-monitor-spinner" size={14} aria-hidden /> :
              m.id ? <span className="desktop-monitor-number">{m.id}</span> : <Columns3 size={16} aria-hidden />}
          </button>
        ))}
      </div>}
      <button ref={toggle} type="button" className="desktop-monitor-menu" disabled={disabled}
        aria-label={t("nodes.desktop.monitors")} aria-haspopup="dialog" aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        title={held ? t("nodes.desktop.monitorBlocked") : [t("nodes.desktop.monitors"), current?.name].join(" · ")}
        onClick={() => setOpen(!open)}>
        <span className="desktop-monitor-current" aria-hidden>
          {pending !== null ? <Loader2 className="desktop-monitor-spinner" size={14} /> :
            selected === 0 ? <Columns3 size={16} /> : selected < 100 ? <span className="desktop-monitor-number">{selected}</span> : <Monitor size={16} />}
        </span>
        <ChevronDown size={13} aria-hidden />
      </button>
      {open && visible && !disabled && (
        <div role="dialog" ref={panel} id={menuId} className="desktop-toolbar-popover desktop-monitor-list" tabIndex={-1}
          aria-labelledby={menuId + "-title"} onMouseDown={(e) => e.stopPropagation()}
          onKeyDown={(e) => {
            e.stopPropagation();
            if (e.key === "Escape") { e.preventDefault(); dismiss(); }
          }}
          onKeyUp={(e) => e.stopPropagation()}>
          <header>
            <Monitor size={16} aria-hidden />
            <h3 id={menuId + "-title"}>{t("nodes.desktop.monitors")}</h3>
            <button type="button" aria-label={t("nodes.desktop.closeMonitors")} onClick={dismiss}><X size={15} /></button>
          </header>
          <div className="desktop-toolbar-popover-body">
            {choices.map((m) => (
              <button key={m.id} type="button" aria-pressed={m.id === selected}
                onClick={() => { setOpen(false); select(m.id); }}>
                {m.id ? <Monitor size={16} aria-hidden /> : <Columns3 size={16} aria-hidden />}
                <span>{m.name}{m.primary && <small>{t("nodes.desktop.primaryMonitor")}</small>}</span>
                {m.size && <span className="desktop-monitor-size">{m.size}</span>}
                {m.id === selected && <Check size={14} aria-hidden />}
              </button>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
