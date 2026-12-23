import { describe, expect, it } from "vitest";
import type { ProxyConfig, ProxyProfileSummary, SessionConfig } from "../types/domain";
import { initialProxy, takesProxy, proxyToSession, proxyIssue } from "../utils/sessionProxy";
import { nodeDesktopSession } from "../utils/nodeDesktop";
import { withLiveSecrets, savePaneProfile } from "../utils/paneSession";

const inline: ProxyConfig = { kind: "http", host: "proxy.example", port: 3128, username: "user", password: "pass", command: null };
const named: ProxyProfileSummary = { id: "office", name: "Office", kind: "socks4", host: "office.example", port: 1080, hasPassword: false, usedBy: 2 };

describe("session proxies", () => {
  it.each(["rdp", "vnc"] as const)("preserves a saved %s proxy including credentials on a name-only edit", (protocol) => {
    expect(proxyToSession(initialProxy({ proxy: inline }), protocol)).toEqual({ proxy: inline, proxyProfileId: undefined });
  });

  it("keeps only the id for a shared proxy and clears it for direct connections", () => {
    const draft = initialProxy({ proxyProfileId: named.id, proxy: inline });
    expect(proxyToSession(draft, "vnc")).toEqual({ proxy: null, proxyProfileId: named.id });
    expect(proxyToSession(initialProxy(), "vnc")).toEqual({ proxy: null, proxyProfileId: undefined });
    expect(proxyIssue({ ...proxyToSession(draft, "rdp"), protocol: "rdp" }, [named])).toBeUndefined();
  });

  it("flags a missing id even if inline settings also exist", () => {
    expect(proxyIssue({ proxyProfileId: "deleted", proxy: inline, protocol: "rdp" }, [named])).toBe("missingProxy");
  });

  it("does not silently discard an incomplete inline proxy", () => {
    for (const patch of [{ port: 0 }, { port: 65536 }, { port: 10.1 }, { host: "  " }]) {
      const result = proxyToSession(initialProxy({ proxy: { ...inline, ...patch } }), "rdp");
      expect(result.proxy).not.toBeNull();
      expect(proxyIssue({ ...result, protocol: "rdp" }, [])).toBe("invalidProxy");
    }
  });

  it("offers the same profile to protocols with SOCKS and HTTP routing", () => {
    for (const protocol of ["ssh", "tcp", "telnet", "rdp", "vnc", "database", "files"] as const) {
      expect(proxyToSession(initialProxy({ proxyProfileId: named.id }), protocol).proxyProfileId).toBe(named.id);
    }
    expect(takesProxy("database", undefined, "sqlite")).toBe(false);
    expect(takesProxy("api")).toBe(false);
    expect(takesProxy("vnc", "bastion")).toBe(false);
  });

  it("keeps ProxyCommand SSH-only and respects explicit route changes", () => {
    const draft = initialProxy({ proxy: { ...inline, kind: "command", command: " ssh -W %h:%p hop " } });
    const ssh = proxyToSession(draft, "ssh");
    expect(ssh.proxy?.command).toBe("ssh -W %h:%p hop");
    expect(proxyIssue({ ...ssh, protocol: "ssh" }, [])).toBeUndefined();
    expect(proxyIssue({ ...proxyToSession(draft, "vnc"), protocol: "vnc" }, [])).toBe("invalidProxy");
    const fields = proxyToSession(initialProxy({ proxyProfileId: named.id, proxy: inline }), "rdp", "bastion");
    expect(fields).toEqual({ proxy: null, proxyProfileId: undefined });
  });

  it("clears a named proxy when applying or saving a direct desktop pane", () => {
    const saved: SessionConfig = {
      id: "desktop", label: "Desktop", group: "", host: "pc.example", port: 3389, username: "",
      protocol: "rdp", term: "", authType: "none", keepAliveSecs: 0, proxyProfileId: named.id,
    };
    const direct = { ...saved, ...proxyToSession(initialProxy(), "rdp") };
    expect(withLiveSecrets(saved, direct).proxyProfileId).toBeUndefined();
    expect(savePaneProfile([saved], saved, direct, false)[0].proxyProfileId).toBeUndefined();
    expect(nodeDesktopSession(saved).proxyProfileId).toBeUndefined();
  });

  it("allows a pane to clear its proxy password and only reuses it for the same endpoint", () => {
    const live: SessionConfig = {
      id: "desktop", label: "Desktop", group: "", host: "pc.example", port: 5900, username: "",
      protocol: "vnc", term: "", authType: "none", keepAliveSecs: 0, proxy: inline,
    };
    expect(withLiveSecrets(live, { ...live, proxy: { ...inline, password: undefined } }).proxy?.password).toBe("pass");
    expect(withLiveSecrets(live, { ...live, proxy: { ...inline, password: null } }).proxy?.password).toBeNull();
    expect(withLiveSecrets(live, { ...live, proxy: { ...inline, port: 1080, password: undefined } }).proxy?.password).toBeUndefined();
  });
});
