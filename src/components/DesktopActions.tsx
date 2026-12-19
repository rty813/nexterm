import { useEffect, useId, useRef, useState, type ReactNode, type RefObject } from "react";
import { useTranslation } from "react-i18next";
import {
  Activity, Camera, Check, ChevronDown, Ellipsis, EyeOff, Keyboard, LoaderCircle, LockKeyhole,
  Monitor, MonitorCog, Power, Scan, ScanLine, Volume1, Volume2, VolumeX, X,
} from "lucide-react";
import { backend, type DesktopInput, type NodeDesktopAction } from "../services/backend";
import { corners, overlayModes, parsePlayback, playbackLevel, preference, remember, type OverlayPreferences } from "../utils/desktopMetrics";
import type { NodeInputSequence } from "../utils/desktopView";
import type { DesktopConfig } from "../types/domain";
import type { DesktopKind, DesktopPreset } from "../utils/nodeDesktop";
import { windowModes, type WindowMode } from "../utils/desktopModes";
import { DesktopVideoControl, useDesktopQuality } from "./DesktopVideoControl";

type HeaderProps = {
  icon: ReactNode;
  title: string;
  visible: boolean;
  selected?: boolean;
  buttonClass?: string;
  disabled?: boolean;
  className: string;
  children: (close: () => void) => ReactNode;
};

function Menu({ icon, title, visible, className, buttonClass, selected, disabled, children }: HeaderProps) {
  const { t } = useTranslation();
  const id = useId();
  const [open, setOpen] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const close = () => {
    setOpen(false);
    if (panel.current?.contains(document.activeElement)) button.current?.focus({ preventScroll: true });
  };
  useEffect(() => {
    if (!open) return;
    if (!visible || disabled) return setOpen(false);
    panel.current?.focus({ preventScroll: true });
    const outside = (event: Event) => {
      const el = event.target;
      if (el instanceof Node && !panel.current?.contains(el) && !button.current?.contains(el)) setOpen(false);
    };
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("focusin", outside, true);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("focusin", outside, true);
    };
  }, [open, visible, disabled]);
  return <>
    <button type="button" ref={button} title={title} aria-label={title} className={"btn-ghost btn-xs " + (buttonClass ?? "")}
      aria-haspopup="dialog" aria-expanded={open} aria-controls={open ? id : undefined} disabled={disabled} data-selected={selected || undefined}
      onClick={() => open ? close() : setOpen(true)}>
      {icon}
    </button>
    {visible && !disabled && open && (
      <div ref={panel} id={id} className={"desktop-toolbar-popover desktop-menu " + className} role="dialog" tabIndex={-1}
        aria-labelledby={id + "-title"} onMouseDown={(e) => e.stopPropagation()}
        onKeyDown={(e) => {
          e.stopPropagation();
          if (e.key === "Escape") { e.preventDefault(); close(); }
        }} onKeyUp={(e) => e.stopPropagation()}>
        <header>
          {icon}<h3 id={id + "-title"}>{title}</h3>
          <button type="button" aria-label={t("nodes.desktop.closeMenu")} onClick={close}><X size={15} /></button>
        </header>
        <div className="desktop-toolbar-popover-body">{children(close)}</div>
      </div>
    )}
  </>;
}

type ViewProps = {
  pane: string;
  kind: DesktopKind;
  visible: boolean;
  suspended?: boolean;
  initialQuality: DesktopConfig["quality"];
  canReconnect: boolean;
  onRdpReconnect: (quality: DesktopPreset) => void;
  dynamic: boolean;
  scale: WindowMode;
  change: (mode: WindowMode) => void;
  overlay: OverlayPreferences;
  update: (patch: Partial<OverlayPreferences>) => void;
};

const modeIcons = { dynamic: MonitorCog, fit: Scan, actual: ScanLine };

export function DesktopViewMenu({ pane, kind, visible, suspended, initialQuality, canReconnect, onRdpReconnect,
  dynamic, scale, change, overlay, update }: ViewProps) {
  const { t } = useTranslation();
  const quality = useDesktopQuality(pane, initialQuality);
  if (suspended) return null;
  const modes = windowModes(kind, dynamic);
  return (
    <Menu title={t("nodes.desktop.viewMode")} icon={<MonitorCog size={15} />}
      visible={visible} className="desktop-view-menu">
      {(close) => <>
        <DesktopVideoControl kind={kind} quality={quality} canReconnect={canReconnect} onRdpReconnect={onRdpReconnect} />
        {modes.length > 0 && <div className="desktop-menu-list" role="group" aria-label={t("desktop.scaleMode")}>
          {modes.map((mode) => {
            const Icon = modeIcons[mode];
            return <button key={mode} type="button" aria-pressed={scale === mode} onClick={() => { change(mode); close(); }}>
              <Icon size={15} /><span>{t("desktop.scale." + mode)}</span>{scale === mode && <Check size={15} />}
            </button>;
          })}
        </div>}
        <section>
          <h4><Activity size={14} />{t("nodes.desktop.telemetry")}</h4>
          <div className="desktop-mode-options" role="group" aria-label={t("nodes.desktop.telemetry")}>
            {overlayModes.map((mode) =>
              <button type="button" key={mode} aria-pressed={overlay.mode === mode}
                onClick={() => update({ mode })}>{t("nodes.desktop." + mode)}</button>)}
          </div>
          {overlay.mode === "panel" && <div className="desktop-corner-select">
            <span>{t("nodes.desktop.position")}</span>
            <div className="desktop-mode-options">
              {corners.map((corner) => <button type="button" key={corner} data-position={corner}
                aria-label={t("nodes.desktop." + corner)} title={t("nodes.desktop." + corner)}
                aria-pressed={overlay.corner === corner} onClick={() => update({ corner })}>
                <Monitor size={18} /><i />
              </button>)}
            </div>
          </div>}
        </section>
      </>}
    </Menu>
  );
}

type AudioProps = {
  pane: string;
  storageKey: string;
  visible: boolean;
  suspended?: boolean;
  notice: (message: string) => void;
};

export function DesktopVolume({ pane, storageKey, visible, suspended, notice }: AudioProps) {
  const { t } = useTranslation();
  const [audio, setAudio] = useState(() => parsePlayback(preference(storageKey)));
  const effective = audio.muted ? 0 : audio.level;
  const toggle = () => setAudio((p) => ({ ...p, muted: !p.muted }));
  const title = t(audio.muted ? "nodes.desktop.unmute" : "nodes.desktop.mute");
  const icon = audio.muted ? <VolumeX size={15} /> : effective > 50 ? <Volume2 size={15} /> : <Volume1 size={15} />;
  const last = useRef(audio);
  useEffect(() => {
    let live = true;
    void backend.desktopVolume(pane, audio.muted ? 0 : audio.level).then(() => {
      if (!live) return;
      last.current = audio;
      remember(storageKey, JSON.stringify(audio));
    }).catch(() => {
      if (!live) return;
      notice(t("nodes.desktop.muteFailed"));
      setAudio(last.current);
    });
    return () => { live = false; };
  }, [pane, storageKey, audio, notice, t]);
  // Keep the pane's mute and gain even when preferences cannot be persisted.
  if (suspended) return null;
  return <>
    <button type="button" className="btn-ghost btn-xs desk-mute" title={title} aria-label={title} aria-pressed={audio.muted}
      onClick={toggle}>{icon}</button>
    <Menu icon={<ChevronDown size={12} />} visible={visible} className="desktop-sound-menu" buttonClass="desk-volume"
      title={t("nodes.desktop.volume")}>
      {() => <div className="desk-level">
        <button type="button" title={title} aria-label={title} onClick={toggle}>{icon}</button>
        <input type="range" aria-label={t("nodes.desktop.volume")} value={effective} min={0} max={100}
          onChange={(e) => setAudio(playbackLevel(audio, Number(e.target.value)))} />
        <span>{effective}%</span>
      </div>}
    </Menu>
  </>;
}

type ActionsProps = {
  pane: string;
  target: string;
  visible: boolean;
  canControl: boolean;
  shared: boolean;
  actions: boolean;
  privacy: boolean;
  viewOnly: boolean;
  canCapture: boolean;
  sequence: NodeInputSequence;
  send: (events: DesktopInput[]) => void;
  canvas: RefObject<HTMLCanvasElement | null>;
  notice: (message: string) => void;
};

function taskManagerKeys(): DesktopInput[] {
  const keys = [["ControlLeft", "Control"], ["ShiftLeft", "Shift"], ["Escape", "Escape"]];
  return [...keys, ...keys.slice().reverse()].map(([code, key], i) => ({ type: "key", code, key, down: i < keys.length }));
}

export function DesktopActions({ pane, target, visible, canControl, shared, actions, privacy, viewOnly,
  canCapture, sequence, send, canvas, notice }: ActionsProps) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  const [saving, setSaving] = useState(false);
  const shot = t("nodes.desktop.screenshot");
  const takeShot = async () => {
    const image = canvas.current;
    if (!canCapture || saving || sequence.suspended || !image?.width || !image.height) return;
    const epoch = sequence.mediaEpoch;
    setSaving(true);
    try {
      const blob = await new Promise<Blob | null>((resolve) => image.toBlob(resolve, "image/png"));
      if (!blob) throw new Error();
      const bytes = new Uint8Array(await blob.arrayBuffer());
      if (sequence.suspended || epoch !== sequence.mediaEpoch) return;
      if (await backend.saveDesktopPng(bytes)) notice(t("nodes.desktop.shotSaved"));
    } catch { notice(t("nodes.desktop.shotFailed")); }
    finally { setSaving(false); }
  };
  const perform = async (action: NodeDesktopAction, confirmed = false) => {
    if (!actions || busy || !canControl || sequence.blocked || !sequence.stamp) return;
    if ((action === "lock" || action === "restart") && !confirmed) return;
    setBusy(true);
    try {
      await backend.nodeDesktopAction(pane, action, sequence.stamp, confirmed && action === "restart");
    } catch (err) { notice(String(err) || t("nodes.desktop.noControl")); }
    finally { setBusy(false); }
  };
  return <>
    <button type="button" className="btn-ghost btn-xs desktop-shot" title={shot} aria-label={shot}
      disabled={!canCapture || saving} onClick={takeShot}>{saving ? <LoaderCircle size={15} /> : <Camera size={15} />}</button>
    {(!viewOnly || canCapture) &&
      <Menu icon={<Ellipsis size={15} />} title={t("nodes.desktop.controls")} visible={visible} className="desktop-actions"
        selected={privacy} disabled={busy}>
        {(close) => <ActionList {...{ target, canControl, shared, actions, privacy, viewOnly, canCapture, sequence,
          close, perform, send, saving, takeShot }} />}
      </Menu>}
  </>;
}

type ListProps = Pick<ActionsProps, "target" | "canControl" | "shared" | "actions" | "privacy" | "viewOnly" | "canCapture" | "sequence" | "send"> & {
  close: () => void;
  perform: (action: NodeDesktopAction, confirmed?: boolean) => Promise<void>;
  saving: boolean;
  takeShot: () => Promise<void>;
};

function ActionList({ target, canControl, shared, actions, privacy, viewOnly, canCapture, sequence, close, perform, send, saving, takeShot }: ListProps) {
  const { t } = useTranslation();
  const [confirm, setConfirm] = useState<{ action: "lock" | "restart"; stamp: string | undefined } | null>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (confirm && (!canControl || confirm.stamp !== sequence.stamp)) setConfirm(null);
    else if (confirm) cancel.current?.focus({ preventScroll: true });
  }, [confirm, canControl, sequence, sequence.stamp]);
  if (confirm) return <div className="desk-confirm" role="alert">
    <p>{t(confirm.action === "restart" ? "nodes.desktop.confirmRestart" : "nodes.desktop.confirmLock", { name: target })}</p>
    <div>
      <button ref={cancel} type="button" onClick={() => setConfirm(null)}>{t("nodes.desktop.cancel")}</button>
      <button type="button" className="desk-danger" disabled={!canControl || !actions || confirm.stamp !== sequence.stamp}
        onClick={() => {
          if (!confirm.stamp || confirm.stamp !== sequence.stamp) return;
          close();
          void perform(confirm.action, true);
        }}>{t("nodes.desktop." + confirm.action)}</button>
    </div>
  </div>;
  return <div className="desktop-menu-list">
    <button type="button" disabled={!canCapture || saving} onClick={() => { close(); void takeShot(); }}>
      <Camera size={15} /><span>{t("nodes.desktop.screenshot")}</span>
    </button>
    {!viewOnly && !shared &&
      <button type="button" disabled={!canControl} onClick={() => { close(); send([{ type: "ctrlAltDel" }]); }}>
        <Keyboard size={15} /><span>{t("desktop.ctrlAltDel")}</span>
      </button>}
    {!viewOnly && shared &&
      <button type="button" disabled={!canControl} onClick={() => { close(); send(taskManagerKeys()); }}>
        <Keyboard size={15} /><span>{t("nodes.desktop.taskManager")}</span><small>Ctrl+Shift+Esc</small>
      </button>}
    {shared && actions && !viewOnly && <>
      <button type="button" aria-pressed={privacy} disabled={!canControl} onClick={() => { close(); void perform(privacy ? "privacyOff" : "privacyOn"); }}>
        <EyeOff size={15} /><span>{t(privacy ? "nodes.desktop.privacyOff" : "nodes.desktop.privacyOn")}</span>
        {privacy && <Check size={15} />}
      </button>
      <button type="button" disabled={!canControl} onClick={() => setConfirm({ action: "lock", stamp: sequence.stamp })}>
        <LockKeyhole size={15} /><span>{t("nodes.desktop.lock")}</span>
      </button>
      <button type="button" disabled={!canControl} onClick={() => setConfirm({ action: "restart", stamp: sequence.stamp })}>
        <Power size={15} /><span>{t("nodes.desktop.restart")}</span>
      </button>
    </>}
  </div>;
}
