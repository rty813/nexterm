import { describe, expect, it } from "vitest";
import {
  authKey,
  formatAgo,
  formatBytes,
  formatSince,
  nodeRunAccess,
  parseAuditLine,
  parseMinutes,
  passwordProblem,
  relayStateKey,
  rotationFromAuth,
  rotationToAuth,
  spacedCode,
  summarizeStatus,
} from "../utils/nodeHost";

describe("node GUI helpers", () => {
  it("reports the Windows host's actual run level and never substitutes the viewer's token", () => {
    const idle = { sessions: [] };
    expect(nodeRunAccess("host", "administrator", idle, false)).toEqual({ level: "administrator", canElevate: false, blocked: null });
    expect(nodeRunAccess("host", "standard", idle, false)).toEqual({ level: "standard", canElevate: true, blocked: null });
    expect(nodeRunAccess("host", "limited", idle, false)).toEqual({ level: "limited", canElevate: true, blocked: null });
    expect(nodeRunAccess("host", "fileLimited", idle, false)).toEqual({ level: "fileLimited", canElevate: false, blocked: null });
    expect(nodeRunAccess("viewer", "fileLimited", idle, false)).toBeNull();
    expect(nodeRunAccess("host", null, idle, false)?.canElevate).toBe(false);
    expect(nodeRunAccess("host", null, idle, false)?.level).toBe("unknown");
    expect(nodeRunAccess("host", undefined, idle, false)).toBeNull();
    expect(nodeRunAccess("viewer", "administrator", idle, false)).toBeNull();
    expect(nodeRunAccess("setup", "standard", idle, false)).toBeNull();
  });

  it("blocks restart for unsaved edits, pending approvals and active streams", () => {
    const session = { id: 1, auth: "device" as const, device: null, deviceName: "", peer: "peer", since: 0, rttMs: null };
    const login = { sessions: [{ ...session, streams: [] }] };
    expect(nodeRunAccess("host", "standard", login, false)?.blocked).toBeNull();
    expect(nodeRunAccess("host", "limited", login, true)?.blocked).toBe("saveFirst");
    expect(nodeRunAccess("host", "standard", null, false)?.blocked).toBe("finishSessions");
    const approval = { ...login, pending: [{ ...session, expiresAt: 123 }] };
    expect(nodeRunAccess("host", "limited", approval, false)?.blocked).toBe("finishSessions");
    for (const kind of ["desktop", "pty", "files"]) {
      const streams = [{ key: "1/1", kind, target: "", since: 0, bytesIn: 0, bytesOut: 0 }];
      for (const level of ["standard","limited"] as const) {
        expect(nodeRunAccess("host", level, { sessions: [{ ...session, streams }] }, false)?.blocked).toBe("finishSessions");
      }
    }
  });

  it("parses rotation intervals like node.toml", () => {
    expect(parseMinutes("30m")).toBe(30);
    expect(parseMinutes("2h")).toBe(120);
    expect(parseMinutes(" 45 ")).toBe(45);
    expect(parseMinutes("0")).toBeNull();
    expect(parseMinutes("abc")).toBeNull();
    expect(parseMinutes("-5m")).toBeNull();
  });

  it("maps rotation modes both ways", () => {
    expect(rotationFromAuth({ one_time: "after_each", one_time_interval: "30m" })).toEqual({ mode: "after_each", minutes: 30 });
    expect(rotationFromAuth({ one_time: "interval", one_time_interval: "2h" })).toEqual({ mode: "interval", minutes: 120 });
    expect(rotationFromAuth({ one_time: "", one_time_interval: "bad" })).toEqual({ mode: "after_each", minutes: 30 });
    expect(rotationFromAuth({ one_time: "OFF", one_time_interval: "5" }).mode).toBe("off");
    expect(rotationToAuth({ mode: "interval", minutes: 15 })).toEqual({ one_time: "interval", one_time_interval: "15m" });
    expect(rotationToAuth({ mode: "manual", minutes: 0 })).toEqual({ one_time: "manual", one_time_interval: "30m" });
    const r = rotationFromAuth(rotationToAuth({ mode: "interval", minutes: 90 }));
    expect(r).toEqual({ mode: "interval", minutes: 90 });
  });



  it("summarizes the status", () => {
    expect(summarizeStatus(null)).toEqual({ online: false, sessions: 0, streams: 0, bytesIn: 0, bytesOut: 0 });
    const s = summarizeStatus({
      relayState: { state: "online" },
      sessions: [{ streams: [{ bytesIn: 10, bytesOut: 1 }, { bytesIn: 5, bytesOut: 2 }] }, { streams: [] }],
    });
    expect(s).toEqual({ online: true, sessions: 2, streams: 2, bytesIn: 15, bytesOut: 3 });
    expect(relayStateKey("offline")).toBe("offline");
    expect(relayStateKey(undefined)).toBe("idle");
    expect(authKey("one_time")).toBe("oneTime");
    expect(authKey("oneTime")).toBe("oneTime");
    expect(authKey("device")).toBe("device");
    expect(authKey("")).toBe("unknown");
  });

  it("formats bytes and times", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(50 * 1024 * 1024)).toBe("50 MB");
    expect(formatBytes(3 * 1024 ** 4)).toBe("3.0 TB");
    const now = 10_000_000;
    expect(formatAgo(0, now, false)).toBe("—");
    expect(formatAgo(now - 5_000, now, false)).toBe("5 秒前");
    expect(formatAgo(now - 120_000, now, true)).toBe("2 min ago");
    expect(formatAgo(now - 7_200_000, now, false)).toBe("2 小时前");
    expect(formatSince(now - 42_000, now)).toBe("42s");
    expect(formatSince(now - 303_000, now)).toBe("5m 03s");
    expect(formatSince(now - 7_500_000, now)).toBe("2h 05m");
    expect(spacedCode("k7m2xq")).toBe("k7m 2xq");
  });

  it("checks new permanent passwords", () => {
    expect(passwordProblem("short", "short")).toBe("short");
    expect(passwordProblem("longenough", "longenougH")).toBe("mismatch");
    expect(passwordProblem("longenough", "longenough")).toBeNull();
  });

  it("parses audit lines", () => {
    const ok = parseAuditLine(
      '{"time":"2026-12-03T10:00:00.000Z","device":"","auth":"one_time","type":"open","stream":"tcp","target":"10.0.0.5:22","result":"ok","bytesIn":0,"bytesOut":0,"duration":0}',
    );
    expect(ok).toMatchObject({ type: "open", stream: "tcp", target: "10.0.0.5:22", ok: true });
    const failed = parseAuditLine('{"time":"t","type":"handshake_failed","result":"密码错误","target":"c1"}');
    expect(failed).toMatchObject({ ok: false, result: "密码错误", auth: "" });
    expect(parseAuditLine("not json")).toBeNull();
    expect(parseAuditLine('{"x":1}')).toBeNull();
  });
});
