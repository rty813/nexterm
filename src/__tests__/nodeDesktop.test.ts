import { describe, expect, it } from "vitest";
import { approvalArgs, type ApprovalRequest, type Policy, type SessionStatus } from "../node-gui/api";
import { DEFAULT_DESKTOP, type NodeStatus, type SessionConfig, type TerminalLeafNode } from "../types/domain";
import { applyBatchLogin, takesSessionLogin } from "../utils/credentials";
import { currentDesktopChannel, imageBox, missingDesktopCredentials, NodeInputSequence, nodePointerAt, paintDesktopRects } from "../utils/desktopView";
import { desktopConnectionSession, isNodeDesktop, nodeDesktopConfig, nodeDesktopSession, nodeDesktopStatus, nodeInputReady, withRdpQuality } from "../utils/nodeDesktop";
import { activeDesktops, desktopScope, withDesktopPolicy } from "../utils/nodeHost";
import { applyPaneSessionEdits, paneFormSession, savePaneProfile } from "../utils/paneSession";
import { terminalForDesktop } from "../utils/rdpTerminal";
import { sessionTargetSummary } from "../utils/sessionSummary";
import { restoreWorkspace, snapshotWorkspace } from "../utils/workspaceSnapshot";

const shared = nodeDesktopSession({ id: "s", label: "Lab", group: "Work", node: "1234567890" });
const host: SessionConfig = {
  ...shared, host: "pc", username: "admin", port: 3389, desktop: DEFAULT_DESKTOP, password: "host-password",
  credentialId: "credential", credentialHandoff: true, startupCommand: "startup", via: "jump",
  jumpHost: { host: "jump", port: 22, username: "ops", authType: "password", password: "nested", enabled: true },
  proxy: { kind: "http", host: "proxy", port: 1080, password: "nested" },
};
const leafOf = (session: SessionConfig): TerminalLeafNode => ({
  kind: "leaf", session, paneId: "pane", rows: 24, cols: 80, status: "connected", reconnectCount: 0,
});

describe("RDP node desktop", () => {
  it("keeps Standard RDP opt-in and manual sign-in scoped to the selected host", () => {
    const profile = { ...host, desktop: { ...DEFAULT_DESKTOP, standardRdpSecurity: true, domain: "corp" } };
    const attempt = desktopConnectionSession(withRdpQuality(profile, "speed"));
    expect(attempt.desktop).toMatchObject({ standardRdpSecurity: true, nla: false, domain: "", quality: "speed" });
    expect(attempt.username).toBe("");
    expect(attempt.password).toBeUndefined();
    expect(attempt.credentialId).toBeUndefined();
    expect(attempt.credentialHandoff).toBeUndefined();
    expect(attempt.jumpHost).toEqual(host.jumpHost);
    expect(profile.password).toBe(host.password);
    expect(desktopConnectionSession(host).password).toBe(host.password);
    expect(nodeDesktopSession(profile).desktop?.standardRdpSecurity).toBe(false);
  });
  it("drops events from the previous login before they can strand the new input grant", () => {
    const sequence = new NodeInputSequence();
    const deliver = (channelId: number, epoch: number, stamp: string) => {
      if (currentDesktopChannel(7, { channelId })) sequence.pause(false, epoch, stamp);
    };
    expect(currentDesktopChannel(undefined, {})).toBe(false);
    expect(currentDesktopChannel(7, {})).toBe(false);
    expect(currentDesktopChannel(0, { channelId: 0 })).toBe(true);
    deliver(4, 6, "previous/6");
    expect(sequence.stamp).toBeUndefined();
    deliver(7, 2, "current/2");
    deliver(4, 8, "previous/8");
    expect(sequence.stamp).toBe("current/2");
  });
  it("binds input to the current login and uninterrupted control interval", () => {
    const seq = new NodeInputSequence();
    expect(seq.pause(true, 1)).toBe(true);
    expect(seq.stamp).toBeUndefined();
    expect(seq.pause(false, 2, "first/2")).toBe(true);
    const old = seq.stamp;
    expect(old).toBe("first/2");
    expect(seq.pause(true, 3)).toBe(true);
    expect(seq.stamp).toBeUndefined();
    expect(seq.pause(false, 2, old)).toBe(false);
    expect(seq.stamp).toBeUndefined();
    expect(seq.pause(false, 4, "first/4")).toBe(true);
    expect(seq.stamp).toBe("first/4");
  });

  it("requires both an effective grant and a painted picture after every resize", () => {
    const rect = { x: 0, y: 0, w: 32, h: 20, offset: 15 };
    const clipped = [{ ...rect, w: 0 }, { ...rect, y: 20 }, { ...rect, x: 32 }];
    let draws = 0;
    const draw = () => { draws++; };
    expect(paintDesktopRects([], 32, 20, draw)).toBe(false);
    expect(paintDesktopRects(clipped, 32, 20, draw)).toBe(false);
    expect(draws).toBe(0);
    expect(nodeInputReady(true, false, false)).toBe(false);
    const painted = paintDesktopRects([...clipped, rect], 32, 20, draw);
    expect(draws).toBe(1);
    expect(nodeInputReady(true, undefined, painted)).toBe(false);
    expect(nodeInputReady(true, true, painted)).toBe(false);
    expect(nodeInputReady(false, false, painted)).toBe(false);
    expect(nodeInputReady(true, false, painted)).toBe(true);
    expect(nodeInputReady(true, false, painted, true)).toBe(false);
    expect(nodeInputReady(true, false, false, false)).toBe(false);
    expect(nodeInputReady(true, false, paintDesktopRects([rect], 0, 0, draw))).toBe(false);
  });

  it("drops held gestures, repeats and pending work across a local takeover", () => {
    const active = new NodeInputSequence();
    const beforePaste = active.generation;
    expect(active.key("ArrowUp", true, false)).toBe(true);
    expect(active.key("ArrowUp", true, true)).toBe(true);
    expect(active.button(0, true)).toBe(true);
    expect(active.move(1)).toBe(true);
    expect(active.pause(true, 3)).toBe(true);
    expect(active.generation).not.toBe(beforePaste);
    expect(active.key("ArrowUp", true, true)).toBe(false);
    expect(active.key("Enter", true, false)).toBe(false);
    expect(active.move(1)).toBe(false);
    expect(active.move(0)).toBe(false);
    expect(active.button(2, true)).toBe(false);
    expect(active.pause(false, 2)).toBe(false);
    expect(active.pause(false, 3)).toBe(false);
    expect(active.paused).toBe(true);
    expect(active.pause(false, 4)).toBe(true);
    expect(active.pause(true, 3)).toBe(false);
    expect(active.key("ArrowUp", true, true)).toBe(false);
    expect(active.key("ArrowUp", false, false)).toBe(false);
    expect(active.key("Enter", false, false)).toBe(false);
    expect(active.move(1)).toBe(false);
    expect(active.button(0, false)).toBe(false);
    expect(active.button(2, false)).toBe(false);
    expect(active.move(0)).toBe(true);
    expect(active.button(2, true)).toBe(true);
    expect(active.move(2)).toBe(true);
    expect(active.button(2, false)).toBe(true);
    expect(active.key("ArrowUp", true, false)).toBe(true);
    expect(active.key("ArrowUp", false, false)).toBe(true);
    expect(active.button(1, true)).toBe(true);
    expect(active.move(4)).toBe(true);
    active.reset();
    expect(active.button(1, false)).toBe(false);
  });

  it("projects the hardware pointer only for the matching picture, while paused or observing", () => {
    const p = { instanceId: "pane", epoch: 5, x: 959, y: 539, width: 960, height: 540, paused: true, remainingMs: 0, visible: true };
    const fit = imageBox(1440, 900, 960, 540, "fit");
    expect(nodePointerAt(p, false, fit, 960, 540)).toEqual({ left: 1439.25, top: 854.25 });
    expect(nodePointerAt(p, false, fit, 1920, 1080)).toBeNull();
    expect(nodePointerAt({ ...p, paused: false }, false, fit, 960, 540)).toBeNull();
    expect(nodePointerAt({ ...p, paused: false }, true, fit, 960, 540)).not.toBeNull();
    expect(nodePointerAt({ ...p, visible: false }, true, fit, 960, 540)).toBeNull();
    for (const x of [null, 960, -1, NaN, 1.5]) {
      expect(nodePointerAt({ ...p, x }, true, fit, 960, 540)).toBeNull();
    }
    const actual = imageBox(200, 220, 960, 540, "actual", 2);
    expect(nodePointerAt({ ...p, x: 0, y: 0 }, false, actual, 960, 540)).toEqual({ left: .25, top: .25 });
    const fitted = imageBox(480, 540, 960, 540, "fit");
    expect(nodePointerAt(p, false, fitted, 960, 540)).toEqual({ left: 479.75, top: 404.75 });
  });

  it("applies an RDP preset only to an ordinary RDP reconnect and keeps login and transport", () => {
    const target = { ...host, node: "1234567890" };
    const tuned = withRdpQuality(target, "speed");
    expect(tuned).toEqual({ ...target, desktop: { ...target.desktop, quality: "speed" } });
    expect(target.desktop?.quality).toBe("auto");
    expect(withRdpQuality(target, "custom")).toBe(target);
    expect(withRdpQuality(shared, "quality")).toBe(shared);
    const vnc = { ...target, protocol: "vnc" as const };
    expect(withRdpQuality(vnc, "text")).toBe(vnc);
    expect(withRdpQuality({ ...host, desktop: null }, "text").desktop).toEqual({ ...DEFAULT_DESKTOP, quality: "text" });
    expect(withRdpQuality({ ...host, desktop: { ...DEFAULT_DESKTOP, maxFps: 10, bandwidthKbps: 128 } }, "speed"))
      .toEqual({ ...host, desktop: { ...DEFAULT_DESKTOP, quality: "speed" } });
  });

  it("keeps Windows credentials, drive redirection and resize requests out of a node stream", () => {
    expect(isNodeDesktop(shared)).toBe(true);
    expect(isNodeDesktop(host)).toBe(false);
    expect(isNodeDesktop({ ...shared, protocol: "vnc" })).toBe(false);
    expect(sessionTargetSummary(shared)).toBe("RDP @123 456 7890");
    expect(sessionTargetSummary(host)).toBe("RDP admin@pc:3389");
    expect(missingDesktopCredentials({ ...shared, desktop: { ...DEFAULT_DESKTOP, nodeDesktop: true } })).toBeNull();
    expect(shared.desktop).toMatchObject({
      resize: "fixed", domain: "", colorDepth: 32, nla: false, audio: "local", clipboard: true,
      clipboardFiles: true, quality: "auto", maxFps: 30, bandwidthKbps: 0, hardwareEncoding: true,
    });
    const root = { kind: "group" as const, id: "g", activeTabId: "pane", tabs: [leafOf(shared)] };
    expect(terminalForDesktop(root, { pane: "pane", connection: "login", console: "shell" })).toBeNull();
    expect(takesSessionLogin(shared)).toBe(false);
    expect(takesSessionLogin(host)).toBe(true);
    expect(applyBatchLogin(shared, { kind: "own", authType: "keep", username: "user", password: "oops",
      privateKeyPath: "", passphrase: "", clearSecret: false }, [])).toBeNull();
  });

  it("strips stale host and login data on apply, save, edit and restore", () => {
    const form = { ...host, desktop: nodeDesktopConfig({ quality: "text", maxFps: 20, bandwidthKbps: 768, audio: "local" }) };
    const applied = applyPaneSessionEdits(leafOf(host), form);
    const clean = { ...shared, desktop: form.desktop };
    expect(applied.session).toEqual(clean);
    expect(paneFormSession(applied, host)).toEqual({ ...clean, tabColor: null });
    expect(savePaneProfile([host], host, form, false)).toEqual([clean]);
    expect(savePaneProfile([], host, form, true)).toEqual([clean]);
    const stored = snapshotWorkspace({
      root: { kind: "group", id: "g", activeTabId: "pane", tabs: [applied] }, activeGroupId: "g",
    }, []);
    const restored = restoreWorkspace(stored, { sessions: [], makeLeaf: leafOf, newId: () => "restored" });
    expect(restored.root).toMatchObject({ tabs: [{ session: clean }] });
    expect(JSON.stringify(stored)).not.toContain("password");
  });

  it("defaults to local sound and clipboard and honors explicit opt-outs and view-only", () => {
    expect(nodeDesktopConfig({ viewOnly: true, clipboard: true, audio: "local" })).toMatchObject({ clipboard: false, audio: "local" });
    expect(nodeDesktopConfig({ clipboard: true, clipboardFiles: true })).toMatchObject({ clipboard: true, clipboardFiles: true, audio: "local" });
    expect(nodeDesktopConfig({ audio: "off", clipboard: false })).toMatchObject({ audio: "off", clipboard: false, clipboardFiles: false });
    expect(nodeDesktopConfig({ viewOnly: true }).clipboardFiles).toBe(false);
    expect(nodeDesktopConfig({ clipboardFiles: false }).clipboardFiles).toBe(false);
    expect(nodeDesktopConfig({ audio: "remote" }).audio).toBe("off");
  });

  it("drops hidden limits when connecting without mutating saved RDP, VNC or node desktop profiles", () => {
    for (const target of [host, shared, { ...host, protocol: "vnc" as const }]) {
      for (const quality of ["custom", "speed", "text"] as const) {
        const legacy = { ...target, desktop: { ...DEFAULT_DESKTOP, ...target.desktop, quality, maxFps: 15, bandwidthKbps: 256 } };
        const session = desktopConnectionSession(legacy);
        expect(session.desktop).toEqual({
          ...legacy.desktop, quality: quality === "custom" ? "auto" : quality,
          maxFps: DEFAULT_DESKTOP.maxFps, bandwidthKbps: 0,
        });
        expect(legacy.desktop).toMatchObject({ quality, maxFps: 15, bandwidthKbps: 256 });
        expect(session.node).toBe(target.node);
      }
    }
    expect(desktopConnectionSession({ ...host, desktop: null }).desktop).toBeNull();
    const cleaned = desktopConnectionSession({ ...host, desktop: { ...shared.desktop!, quality: "custom" } });
    expect(cleaned).toEqual(shared);
  });

  it("distinguishes offline, unsupported, old, disabled and view-only nodes", () => {
    function status(os: string, desktop?: string): NodeStatus {
      const caps = desktop && desktop !== "off" ? ["desktop"] : [];
      return { id: "1234567890", online: true, rttMs: 2, hello: { hostname: "test", os, version: "", arch: "", proto: 1, caps, policy: { desktop, desktopProtocol: desktop ? 1 : undefined } } };
    }
    expect(nodeDesktopStatus()).toBe("unknown");
    expect(nodeDesktopStatus({ ...status("windows", "off"), online: false })).toBe("unknown");
    expect(nodeDesktopStatus(status("linux"))).toBe("unsupported");
    expect(nodeDesktopStatus(status("windows"))).toBe("upgrade");
    expect(nodeDesktopStatus(status("windows", "off"))).toBe("disabled");
    expect(nodeDesktopStatus(status("windows", "view"))).toBe("view");
    expect(nodeDesktopStatus(status("windows", "control"))).toBe("control");
  });
});

describe("node desktop sharing controls", () => {
  it("binds desktop approval to the scope and expiry shown to the owner without changing login or deny", () => {
    const login: ApprovalRequest = {
      id: 3, expiresAt: 1800000000000, auth: "device", device: "id", deviceName: "PC", peer: "relay",
    };
    expect(approvalArgs(login, true)).toStrictEqual({ id: 3, allow: true });
    for (const viewOnly of [true, false]) {
      const desktop = { viewOnly, clipboard: !viewOnly, audio: true };
      const request = { ...login, desktop };
      expect(approvalArgs(request, true)).toStrictEqual({ id: 3, allow: true, desktop, expiresAt: login.expiresAt });
      expect(approvalArgs(request, false)).toStrictEqual({ id: 3, allow: false });
      const reused = { ...request, expiresAt: login.expiresAt + 1 };
      expect(approvalArgs(reused, true)).not.toEqual(approvalArgs(request, true));
    }
  });

  it("does not expand permissions or overwrite unrelated policy fields", () => {
    const old: Policy = { tcp: "private", tcp_allow: [], tcp_deny: ["example:22"], serial: "off", adb: false, pty: false,
      pty_custom: false, files: "off", file_roots: ["C:\\Data"], max_streams: 2 };
    expect(withDesktopPolicy(old, null)).toBe(old);
    const control = withDesktopPolicy(old, { desktop: "control", desktop_clipboard: true, desktop_audio: true });
    expect(control).toEqual({ ...old, desktop: "control", desktop_clipboard: true, desktop_audio: true });
    const files = withDesktopPolicy(control, { desktop_clipboard_files: true });
    expect(files.desktop_clipboard_files).toBe(true);
    expect(withDesktopPolicy(files, { desktop_clipboard: false }).desktop_clipboard_files).toBe(false);
    const view = withDesktopPolicy(files, { desktop: "view" });
    expect(view).toEqual({ ...old, desktop: "view", desktop_clipboard_files: false, desktop_clipboard: false, desktop_audio: true });
    expect(withDesktopPolicy(view, { desktop: "off" })).toEqual({ ...old, desktop: "off", desktop_clipboard_files: false, desktop_clipboard: false, desktop_audio: false });
  });

  it("stops only the desktop and shows exactly the approved scope", () => {
    const desktop = { viewOnly: true, audio: true, clipboard: false };
    const other = { key: "3/1", kind: "pty", target: "shell", since: 100, bytesIn: 0, bytesOut: 0 };
    const s: SessionStatus = { id: 3, auth: "device", device: "dev", deviceName: "desk", peer: "host", since: 100,
      rttMs: 4, streams: [other, { ...other, key: "3/3", kind: "desktop", desktop }] };
    expect(activeDesktops(null)).toEqual([]);
    expect(activeDesktops({ sessions: [s] })).toEqual([{ key: "3/3", who: "desk", desktop }]);
    expect(desktopScope(desktop, (k) => k)).toBe("desktop.view · desktop.audio");
    expect(desktopScope({ viewOnly: false, clipboard: true, audio: false }, (k) => k)).toBe("desktop.control · desktop.clipboard");
  });
});
