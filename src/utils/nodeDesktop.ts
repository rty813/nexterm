import { DEFAULT_DESKTOP, type DesktopConfig, type NodeStatus, type SessionConfig } from "../types/domain";
import { localScale, rdpSecurityMode } from "./desktopModes";

export type DesktopQuality = Pick<DesktopConfig, "quality" | "maxFps" | "bandwidthKbps">;
export type DesktopKind = "node" | "rdp" | "vnc";
export const desktopQualityPresets = ["auto", "speed", "quality", "text"] as const;
export type DesktopPreset = typeof desktopQualityPresets[number];

/** Retired custom profiles use automatic quality. A saved manual limit must
 * never silently cap a preset after the controls for changing it are gone. */
export function desktopPreset(quality?: string) {
  return {
    quality: desktopQualityPresets.find((preset) => preset === quality) ?? "auto",
    maxFps: DEFAULT_DESKTOP.maxFps,
    bandwidthKbps: DEFAULT_DESKTOP.bandwidthKbps,
  } satisfies DesktopQuality;
}

/** Normalize only the connection copy. Opening a saved profile is not an edit. */
export function desktopConnectionSession(session: SessionConfig): SessionConfig {
  const target = isNodeDesktop(session) ? nodeDesktopSession(session) : session;
  if (!target.desktop) return target;
  const desktop = { ...target.desktop, ...desktopPreset(target.desktop.quality) };
  if (target.protocol === "rdp" && rdpSecurityMode(desktop) === "standard") {
    // Manual sign-in. Keep the saved profile intact and the jump host independent.
    return {
      ...target, username: "", password: undefined, credentialId: undefined, credentialHandoff: undefined,
      desktop: { ...desktop, domain: "", nla: false },
    };
  }
  return { ...target, desktop };
}

/** RDP presets affect negotiation. Preserve the active login and any edits made for the next connection. */
export function withRdpQuality(session: SessionConfig, quality?: DesktopConfig["quality"]): SessionConfig {
  if (!quality || quality === "custom" || session.protocol !== "rdp" || isNodeDesktop(session)) return session;
  return { ...session, desktop: { ...DEFAULT_DESKTOP, ...session.desktop, ...desktopPreset(quality) } };
}

/** Connected, authorized to control, and looking at this activation's picture. */
export function nodeInputReady(connected: boolean, viewOnly: boolean | undefined, painted: boolean, paused = false): boolean {
  return connected && viewOnly === false && painted && !paused;
}

/** The target mode is explicit. A regular RDP connection can also have a node set. */
export function isNodeDesktop(session?: Pick<SessionConfig, "protocol" | "desktop"> | null): boolean {
  return session?.protocol === "rdp" && session.desktop?.nodeDesktop === true;
}

/** The node shares an existing screen and negotiates permissions on each connection. */
export function nodeDesktopConfig(options?: Partial<DesktopConfig> | null): DesktopConfig {
  return {
    ...DEFAULT_DESKTOP,
    ...options,
    nodeDesktop: true,
    domain: "",
    nla: false,
    standardRdpSecurity: false,
    resize: "fixed",
    scale: localScale(options?.scale),
    colorDepth: 32,
    clipboard: !options?.viewOnly && (options?.clipboard ?? true),
    clipboardFiles: !options?.viewOnly && (options?.clipboard ?? true) && (options?.clipboardFiles ?? true),
    audio: options?.audio == null || options.audio === "local" ? "local" : "off",
  };
}

/** Only carry session metadata across a target change. In particular, do not persist
 * the previous host's password, proxy, jump host, saved credentials or launch commands. */
export function nodeDesktopSession(
  meta: Pick<SessionConfig, "id" | "group" | "label" | "node" | "icon" | "notes" | "tabColor" | "desktop">
): SessionConfig {
  return {
    id: meta.id,
    label: meta.label,
    group: meta.group,
    icon: meta.icon,
    notes: meta.notes,
    tabColor: meta.tabColor,
    protocol: "rdp",
    node: meta.node,
    host: "",
    port: 0,
    username: "",
    authType: "none",
    term: "xterm-256color",
    keepAliveSecs: 0,
    desktop: nodeDesktopConfig(meta.desktop),
  };
}

/** HELLO is a snapshot. Missing/offline information must not prevent a new attempt. */
export function nodeDesktopStatus(status?: NodeStatus): "unknown" | "unsupported" | "upgrade" | "disabled" | "view" | "control" {
  const hello = status?.online && status.hello;
  if (!hello) return "unknown";
  if (hello.os && hello.os.toLowerCase() !== "windows") return "unsupported";
  const policy = hello.policy as { desktop?: string; desktopProtocol?: number } | null;
  if (policy?.desktopProtocol !== 1) return "upgrade";
  if (!hello.caps.includes("desktop") || policy.desktop === "off") return "disabled";
  return policy.desktop === "view" ? "view" : "control";
}
