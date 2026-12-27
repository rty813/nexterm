// ADB commands (src-tauri/src/adb/commands.rs).
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { isTauriRuntime } from "./backend";
import type { ApkInstallProgress } from "../utils/adbInstall";
import type {
  AdbAppAction,
  AdbAppInfo,
  AdbDeviceInfo,
  AdbDeviceProps,
  AdbProcessInfo,
  AdbStatus,
  LogEntry,
  MirrorInfo,
  MirrorRecordResult,
  MirrorInput,
  SessionConfig,
} from "../types/domain";

export interface MirrorOptions {
  maxSize: number;
  bitRate: number;
  maxFps: number;
  stayAwake: boolean;
  screenOff: boolean;
}

export const DEFAULT_MIRROR: MirrorOptions = { maxSize: 1280, bitRate: 8_000_000, maxFps: 60, stayAwake: true, screenOff: false };

/** Mirror quality presets: size / bit rate / fps. "low" suits mobile links and bastions. */
export const MIRROR_QUALITY = {
  high: { maxSize: 1280, bitRate: 8_000_000, maxFps: 60 },
  medium: { maxSize: 1024, bitRate: 3_000_000, maxFps: 30 },
  low: { maxSize: 720, bitRate: 1_000_000, maxFps: 20 },
} as const;
export type MirrorQuality = keyof typeof MIRROR_QUALITY;

export function mirrorOptions(quality: MirrorQuality): MirrorOptions {
  return { ...DEFAULT_MIRROR, ...MIRROR_QUALITY[quality] };
}

/** Where a command acts: a connected ADB pane, or a device by serial. */
export interface AdbTarget {
  instanceId?: string | null;
  serial?: string | null;
  /** With `serial`: the SSH pane whose host runs the adb server. */
  via?: string | null;
}

function need() {
  if (!isTauriRuntime()) throw new Error("Browser preview mode");
}

export const adb = {
  async status(): Promise<AdbStatus> {
    if (!isTauriRuntime()) return { path: null, serverVersion: null };
    return invoke<AdbStatus>("adb_status");
  },
  async download(): Promise<string> {
    need();
    return invoke<string>("adb_download");
  },
  onDownloadProgress(handler: (p: { received: number; total: number }) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<{ received: number; total: number }>("adb-download-progress", (e) => handler(e.payload));
  },
  async startServer(via?: string | null): Promise<number> {
    need();
    return invoke<number>("adb_start_server", { via: via ?? null });
  },
  /** Devices on this computer's adb server, or on the host of SSH pane `via`. */
  async devices(via?: string | null): Promise<AdbDeviceInfo[]> {
    if (!isTauriRuntime()) return [];
    return invoke<AdbDeviceInfo[]>("adb_devices", { via: via ?? null });
  },
  /** Device list pushes (`adb-devices`); starts the app-wide watcher. */
  async watchDevices(handler: (list: AdbDeviceInfo[]) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return () => {};
    const un = await listen<AdbDeviceInfo[]>("adb-devices", (e) => handler(e.payload));
    void invoke("adb_watch_devices").catch(() => undefined);
    return un;
  },
  async connect(addr: string, via?: string | null): Promise<string> {
    need();
    return invoke<string>("adb_connect", { addr, via: via ?? null });
  },
  async disconnect(addr: string, via?: string | null): Promise<string> {
    need();
    return invoke<string>("adb_disconnect", { addr, via: via ?? null });
  },
  async pair(addr: string, code: string, via?: string | null): Promise<string> {
    need();
    return invoke<string>("adb_pair", { addr, code, via: via ?? null });
  },
  async enableWlan(serial: string, port?: number, via?: string | null): Promise<string> {
    need();
    return invoke<string>("adb_enable_wlan", { serial, port: port ?? null, via: via ?? null });
  },
  async props(target: AdbTarget): Promise<AdbDeviceProps> {
    need();
    return invoke<AdbDeviceProps>("adb_props", { instanceId: target.instanceId ?? null, serial: target.serial ?? null, via: target.via ?? null });
  },

  async apps(target: AdbTarget, versions: boolean): Promise<AdbAppInfo[]> {
    need();
    return invoke<AdbAppInfo[]>("adb_apps", { instanceId: target.instanceId ?? null, serial: target.serial ?? null, via: target.via ?? null, versions });
  },
  async appAction(instanceId: string, pkg: string, action: AdbAppAction): Promise<string> {
    need();
    return invoke<string>("adb_app_action", { instanceId, package: pkg, action });
  },
  /** Install one APK; `onProgress` gets the push (throttled) and the start of `pm install`. */
  async install(instanceId: string, path: string, onProgress: (p: ApkInstallProgress) => void): Promise<string> {
    need();
    const channel = new Channel<ApkInstallProgress>(onProgress);
    return invoke<string>("adb_install", { instanceId, path, channel });
  },
  async exportApk(instanceId: string, pkg: string, dir: string): Promise<string[]> {
    need();
    return invoke<string[]>("adb_export_apk", { instanceId, package: pkg, dir });
  },
  async processes(target: AdbTarget): Promise<AdbProcessInfo[]> {
    need();
    return invoke<AdbProcessInfo[]>("adb_processes", { instanceId: target.instanceId ?? null, serial: target.serial ?? null, via: target.via ?? null });
  },
  /** Package of the app in the foreground, or null. */
  async foreground(target: AdbTarget): Promise<string | null> {
    need();
    return invoke<string | null>("adb_foreground", { instanceId: target.instanceId ?? null, serial: target.serial ?? null, via: target.via ?? null });
  },
  async kill(instanceId: string, pids: number[], signal = 15): Promise<void> {
    need();
    await invoke("adb_kill", { instanceId, pids, signal });
  },

  /** Stream a logcat tab; batches of entries arrive on `onBatch`. State changes come as `terminal-state`. */
  async logcatStart(
    instanceId: string,
    session: SessionConfig,
    options: { buffers: string[]; tail: number },
    onBatch: (entries: LogEntry[]) => void
  ): Promise<void> {
    if (!isTauriRuntime()) return;
    const channel = new Channel<LogEntry[]>(onBatch);
    await invoke("adb_logcat_start", { instanceId, session, options, channel });
  },
  logcatStop(instanceId: string): void {
    if (!isTauriRuntime()) return;
    void invoke("adb_logcat_stop", { instanceId }).catch(() => undefined);
  },
  async logcatClear(session: SessionConfig, buffers: string[]): Promise<void> {
    need();
    await invoke("adb_logcat_clear", { session, buffers });
  },

  /** Start mirroring: H.264 packets (12-byte header + data) arrive on `onPacket`. */
  async mirrorStart(mirrorId: string, target: AdbTarget, options: MirrorOptions, onPacket: (buf: ArrayBuffer) => void): Promise<MirrorInfo> {
    need();
    const channel = new Channel<ArrayBuffer>(onPacket);
    return invoke<MirrorInfo>("adb_mirror_start", {
      mirrorId,
      instanceId: target.instanceId ?? null,
      serial: target.serial ?? null,
      via: target.via ?? null,
      options,
      channel,
    });
  },
  mirrorInput(mirrorId: string, events: MirrorInput[]): void {
    if (!isTauriRuntime() || events.length === 0) return;
    void invoke("adb_mirror_input", { mirrorId, events }).catch(() => undefined);
  },
  mirrorAck(mirrorId: string, count: number): void {
    if (!isTauriRuntime()) return;
    void invoke("adb_mirror_ack", { mirrorId, count }).catch(() => undefined);
  },
  mirrorStop(mirrorId: string): void {
    if (!isTauriRuntime()) return;
    void invoke("adb_mirror_stop", { mirrorId }).catch(() => undefined);
  },
  /** Record the running mirror to an MP4 at `path`. */
  async mirrorRecordStart(mirrorId: string, path: string): Promise<void> {
    need();
    await invoke("adb_mirror_record_start", { mirrorId, path });
  },
  async mirrorRecordStop(mirrorId: string): Promise<MirrorRecordResult> {
    need();
    return invoke<MirrorRecordResult>("adb_mirror_record_stop", { mirrorId });
  },
  /** A recording ended on its own (mirror ended, write error). */
  onMirrorRecorded(handler: (p: { mirrorId: string; result: MirrorRecordResult | null; message: string | null }) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<{ mirrorId: string; result: MirrorRecordResult | null; message: string | null }>("adb-mirror-recorded", (e) => handler(e.payload));
  },
  onMirrorEnded(handler: (p: { mirrorId: string; message: string | null }) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<{ mirrorId: string; message: string | null }>("adb-mirror-ended", (e) => handler(e.payload));
  },
  onMirrorClipboard(handler: (p: { mirrorId: string; text: string }) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<{ mirrorId: string; text: string }>("adb-mirror-clipboard", (e) => handler(e.payload));
  },
  async screenshot(target: AdbTarget, path: string): Promise<void> {
    need();
    await invoke("adb_screenshot", { instanceId: target.instanceId ?? null, serial: target.serial ?? null, via: target.via ?? null, path });
  },
};
