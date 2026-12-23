import type { DesktopConfig } from "../types/domain";
import type { DesktopKind } from "./nodeDesktop";

/** Older profiles only store the NLA flag. Turning it off still means TLS. */
export function rdpSecurityMode(options?: Partial<DesktopConfig> | null): "nla" | "tls" | "standard" {
  if (options?.nodeDesktop) return "tls";
  if (options?.standardRdpSecurity === true) return "standard";
  return options?.nla === false ? "tls" : "nla";
}

export type WindowMode = "dynamic" | DesktopConfig["scale"];
export const localWindowModes = ["fit", "actual"] as const;

/** Keep the existing on-disk resize and scale fields. Older profiles may
 * contain a retired scale value, which is always drawn proportionally. */
export function localScale(value?: string): DesktopConfig["scale"] {
  return value === "actual" ? "actual" : "fit";
}

export function initialWindowMode(
  kind: DesktopKind,
  options?: { resize?: string; scale?: string } | null,
): WindowMode {
  // Ordinary RDP follows the pane even for profiles saved with a fixed size.
  // VNC can opt in to remote resizing only after this login advertises support.
  if (kind === "rdp") return "dynamic";
  return localScale(options?.scale);
}

export function windowModeSettings(mode: WindowMode): Pick<DesktopConfig, "resize" | "scale"> {
  return { resize: mode === "dynamic" ? "fit-window" : "fixed", scale: localScale(mode) };
}

export function supportsDynamicResize(kind: DesktopKind, viewOnly: boolean, negotiated = false): boolean {
  return kind === "rdp" || (kind === "vnc" && !viewOnly && negotiated);
}

/** Choices presented during a connection. Ordinary RDP needs no selector. */
export function windowModes(kind: DesktopKind, dynamic: boolean): readonly WindowMode[] {
  if (kind === "rdp") return [];
  return kind === "vnc" && dynamic ? ["dynamic", ...localWindowModes] : localWindowModes;
}
