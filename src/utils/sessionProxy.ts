import type { ProtocolType, ProxyConfig, ProxyProfileSummary, SessionConfig } from "../types/domain";

export interface ProxyDraft {
  proxy: ProxyConfig;
  proxyProfileId?: string;
}

export function proxyEndpoint(profile: ProxyProfileSummary): string {
  return `${profile.kind.toUpperCase()} · ${profile.host}:${profile.port}`;
}

export function initialProxy(session?: Pick<SessionConfig, "proxy" | "proxyProfileId"> | null): ProxyDraft {
  return {
    proxy: session?.proxy
      ? { ...session.proxy, kind: session.proxy.kind.toLowerCase() as ProxyConfig["kind"] }
      : { kind: "none", host: "", port: 1080 },
    proxyProfileId: session?.proxyProfileId ?? undefined,
  };
}

export function takesProxy(protocol: ProtocolType, via?: string, dbEngine?: string): boolean {
  if (via) return false;
  return protocol === "ssh" || protocol === "tcp" || protocol === "telnet"
    || protocol === "rdp" || protocol === "vnc" || protocol === "files"
    || (protocol === "database" && dbEngine !== "sqlite");
}

/** Always overwrite both fields, including when merging a pane edit into a saved profile. */
export function proxyToSession(draft: ProxyDraft, protocol: ProtocolType, via?: string, dbEngine?: string) {
  const off = { proxy: null, proxyProfileId: undefined };
  if (!takesProxy(protocol, via, dbEngine)) return off;
  const { proxy, proxyProfileId } = draft;
  if (proxyProfileId !== undefined) return { proxy: null, proxyProfileId };
  if (proxy.kind === "none") return off;
  if (proxy.kind === "command") {
    return { proxy: { ...proxy, command: proxy.command?.trim() }, proxyProfileId: undefined };
  }
  return { proxy: { ...proxy, host: proxy.host.trim(), command: null }, proxyProfileId: undefined };
}

export function validProxy(proxy: ProxyConfig): boolean {
  return ["socks5", "socks4", "http"].includes(proxy.kind) && !!proxy.host.trim()
    && Number.isInteger(proxy.port) && proxy.port > 0 && proxy.port <= 65535;
}

export function proxyIssue(session: Pick<SessionConfig, "proxy" | "proxyProfileId" | "protocol">, profiles: ProxyProfileSummary[]) {
  if (session.proxyProfileId != null) {
    return profiles.some((p) => p.id === session.proxyProfileId) ? undefined : "missingProxy";
  }
  const p = session.proxy;
  if (p && (p.kind === "command" ? session.protocol !== "ssh" || !p.command?.trim() : !validProxy(p))) return "invalidProxy";
}
