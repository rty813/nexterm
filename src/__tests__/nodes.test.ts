import { describe, expect, it } from "vitest";
import {
  formatNodeId,
  groupNodeIdInput,
  isNodeAuthRequired,
  nodeColor,
  nodeInitial,
  nodeLabel,
  NODE_COLORS,
  parseNodeAddress,
  parseDesktopNode,
  desktopNodeStatuses,
  parseNodeId,
  passwordKind,
  protocolUsesNode,
  nodeAdbVia,
  resolveNodeRef,
  splitNodeSuffix,
  stripNodeErrorCode,
} from "../utils/nodes";
import { parseQuickConnectInput } from "../utils/quickConnect";
import { findSavedLogin } from "../utils/paneSession";
import { nodeResources } from "../i18n.nodes";
import type { SessionConfig } from "../types/domain";

const nodes = [
  { id: "1234567890", name: "lab" },
  { id: "9876543210", name: "Edge Box" },
];

describe("node IDs", () => {
  it("parses 10 digits with spaces or dashes", () => {
    expect(parseNodeId("1234567890")).toBe("1234567890");
    expect(parseNodeId("123 456 7890")).toBe("1234567890");
    expect(parseNodeId(" 123-456-7890 ")).toBe("1234567890");
    expect(parseNodeId("12 34567 890")).toBe("1234567890");
  });
  it("rejects a leading zero, wrong length and other characters", () => {
    expect(parseNodeId("0234567890")).toBeNull();
    expect(parseNodeId("123456789")).toBeNull();
    expect(parseNodeId("12345678901")).toBeNull();
    expect(parseNodeId("123456789a")).toBeNull();
    expect(parseNodeId("")).toBeNull();
  });
  it("formats 3-3-4 and leaves other text alone", () => {
    expect(formatNodeId("1234567890")).toBe("123 456 7890");
    expect(formatNodeId("123-456-7890")).toBe("123 456 7890");
    expect(formatNodeId("lab")).toBe("lab");
  });
  it("accepts desktop node IDs or IP literals with optional ports without stripping punctuation", () => {
    for (const [input, expected] of [
      ["123 456 7890", "1234567890"], ["123-456-7890", "1234567890"],
      [" 192.168.1.20 ", "192.168.1.20"], ["127.0.0.1:3001", "127.0.0.1:3001"],
      ["fe80::1", "[fe80::1]"], ["[2001:db8::1]:65535", "[2001:db8::1]:65535"],
    ]) {
      expect(parseDesktopNode(input), input).toBe(expected);
      const session = parseQuickConnectInput(`rdp @${input}`, nodes);
      expect(session?.node, input).toBe(expected);
      expect(session?.desktop?.nodeDesktop).toBe(true);
      expect(session?.host).toBe("");
      expect(parseDesktopNode(JSON.parse(JSON.stringify(session)).node)).toBe(expected);
    }
    for (const invalid of ["", "123", "0234567890", "12345678901", "host", "127.1", "192.168.0.256", "192.168.0.1:", "10.0.0.1:0", "10.0.0.1:65536", "[::1]:0", "[::1]:x", "[bad]", "2001:db8:::1", "user@192.168.1.1"]) {
      expect(parseDesktopNode(invalid), invalid).toBeNull();
    }
    expect(parseQuickConnectInput("rdp 10.0.0.5 @192.168.0.8:7700", nodes)).toMatchObject({
      protocol: "rdp", host: "10.0.0.5", node: "192.168.0.8:7700", port: 3389,
    });
    expect(parseQuickConnectInput("ssh user@host @127.0.0.1", nodes)).toBeNull();
  });
  it("groups an ID while it is typed", () => {
    expect(groupNodeIdInput("12")).toBe("12");
    expect(groupNodeIdInput("1234")).toBe("123 4");
    expect(groupNodeIdInput("1234567")).toBe("123 456 7");
    expect(groupNodeIdInput("123-456-789012")).toBe("123 456 7890");
    expect(groupNodeIdInput("ab")).toBe("");
  });
  it("resolves direct node status without mixing ports, guessing ambiguous addresses or retaining removed mappings", () => {
    const status = { id: "1234567890", online: true, hello: null, rttMs: 12 };
    const saved = { id: status.id, direct: "192.168.0.8:7590" };
    const byId = { [status.id]: status };
    const map = desktopNodeStatuses([saved], byId);
    expect(map[saved.id]).toBe(status);
    expect(map["192.168.0.8"]).toBe(status);
    expect(map["192.168.0.8:7590"]).toBe(status);
    expect(map["192.168.0.8:7591"]).toBeUndefined();
    const ipv6 = desktopNodeStatuses([{ ...saved, direct: "[::1]:9001" }], byId);
    expect(ipv6["[::1]:9001"]).toBe(status);
    expect(ipv6["[::1]"]).toBeUndefined();
    expect(ipv6["192.168.0.8"]).toBeUndefined();
    const conflict = desktopNodeStatuses([saved, { id: "2234567890", direct: "192.168.0.8" }], byId);
    expect(conflict["192.168.0.8"]).toBeUndefined();
    expect(conflict["192.168.0.8:7590"]).toBeUndefined();
  });
  it("labels a node by name, else by grouped ID", () => {
    expect(nodeLabel("1234567890", nodes)).toBe("lab");
    expect(nodeLabel("5555555555", nodes)).toBe("555 555 5555");
    expect(nodeLabel("1234567890", [{ id: "1234567890", name: "  " }])).toBe("123 456 7890");
  });
  it("recognizes a direct LAN address but never a node ID", () => {
    expect(parseNodeAddress("192.168.1.20")).toBe("192.168.1.20");
    expect(parseNodeAddress(" my-pc ")).toBe("my-pc");
    expect(parseNodeAddress("my-pc:7590")).toBe("my-pc:7590");
    expect(parseNodeAddress("[fe80::1]")).toBe("[fe80::1]");
    expect(parseNodeAddress("[fe80::1]:7590")).toBe("[fe80::1]:7590");
    expect(parseNodeAddress("123 456 7890")).toBeNull();
    expect(parseNodeAddress("1234567890")).toBeNull();
    for (const bad of ["", "http://host", "user@host", "host:0", "host:70000", "host:", "a b", "::1", "host/x", "ho st:1"]) {
      expect(parseNodeAddress(bad), bad).toBeNull();
    }
  });
});

describe("password kinds", () => {
  it("matches the backend: 6 chars one-time, 8+ permanent, else invalid", () => {
    expect(passwordKind("ab3d5f")).toBe("oneTime");
    expect(passwordKind("密码密码密码")).toBe("oneTime");
    expect(passwordKind("12345678")).toBe("permanent");
    expect(passwordKind("a much longer passphrase")).toBe("permanent");
    expect(passwordKind("1234567")).toBeNull();
    expect(passwordKind("12345")).toBeNull();
    expect(passwordKind("")).toBeNull();
  });
});

describe("protocols and errors", () => {
  it("allows any session except SQLite through a node", () => {
    const all = ["ssh", "telnet", "tcp", "serial", "rdp", "vnc", "database", "adb", "powershell", "cmd", "wsl", "gitbash", "custom"];
    expect(all.every((p) => protocolUsesNode(p as SessionConfig["protocol"]))).toBe(true);
    expect(protocolUsesNode("database", "mysql")).toBe(true);
    expect(protocolUsesNode("database", "SQLite")).toBe(false);
    expect(nodeAdbVia("1234567890")).toBe("node:1234567890");
    expect(nodeAdbVia(null)).toBeNull();
  });
  it("finds the auth-required code even inside a wrapped error", () => {
    expect(isNodeAuthRequired("node_auth_required: 连接节点 123 456 7890 需要密码")).toBe(true);
    expect(isNodeAuthRequired("TCP 连接失败 (10.0.0.5:23): node_auth_required: 连接节点 123 456 7890 需要密码")).toBe(true);
    expect(isNodeAuthRequired("节点不在线")).toBe(false);
    expect(isNodeAuthRequired(undefined)).toBe(false);
    expect(stripNodeErrorCode("x: node_auth_required: 需要密码")).toBe("x: 需要密码");
  });
});

describe("quick connect @node suffix", () => {
  it("splits only a separate trailing @ref", () => {
    expect(splitNodeSuffix("ssh root@10.0.0.5 @lab")).toEqual({ rest: "ssh root@10.0.0.5", ref: "lab" });
    expect(splitNodeSuffix("root@10.0.0.5 @123 456 7890")).toEqual({ rest: "root@10.0.0.5", ref: "123 456 7890" });
    expect(splitNodeSuffix("root@10.0.0.5")).toEqual({ rest: "root@10.0.0.5", ref: null });
    expect(splitNodeSuffix("ssh -p 22 user@host")).toEqual({ rest: "ssh -p 22 user@host", ref: null });
  });
  it("resolves a node by ID or saved name", () => {
    expect(resolveNodeRef("lab", nodes)).toBe("1234567890");
    expect(resolveNodeRef("edge box", nodes)).toBe("9876543210");
    expect(resolveNodeRef("123-456-7890", nodes)).toBe("1234567890");
    expect(resolveNodeRef("5555555555", nodes)).toBe("5555555555");
    expect(resolveNodeRef("nope", nodes)).toBeNull();
    expect(resolveNodeRef("123", nodes)).toBeNull();
  });
  it("sets the session's node", () => {
    const ssh = parseQuickConnectInput("ssh root@10.0.0.5 @lab", nodes);
    expect(ssh).toMatchObject({ protocol: "ssh", host: "10.0.0.5", username: "root", port: 22, node: "1234567890" });
    expect(parseQuickConnectInput("telnet 10.0.0.1 2323 @123 456 7890", nodes)).toMatchObject({ protocol: "telnet", host: "10.0.0.1", port: 2323, node: "1234567890" });
    expect(parseQuickConnectInput("tcp://10.0.0.1:9000 @Edge Box", nodes)).toMatchObject({ protocol: "tcp", node: "9876543210" });
  });
  it("leaves plain input unchanged and rejects unknown nodes or unsupported protocols", () => {
    const plain = parseQuickConnectInput("root@10.0.0.5", nodes);
    expect(plain).toMatchObject({ protocol: "ssh", host: "10.0.0.5", username: "root" });
    expect(plain?.node).toBeUndefined();
    expect(parseQuickConnectInput("ssh root@10.0.0.5 @nope", nodes)).toBeNull();
    expect(parseQuickConnectInput("rdp @nope", nodes)).toBeNull();
    expect(parseQuickConnectInput("rdp @0123456789", nodes)).toBeNull();
    expect(parseQuickConnectInput("powershell @lab", nodes)).toBeNull();
  });
  it("distinguishes the node's desktop from a regular RDP host reached through it", () => {
    const shared = parseQuickConnectInput("RDP @edge box", nodes);
    expect(shared).toMatchObject({
      protocol: "rdp", host: "", port: 0, node: "9876543210", label: "RDP @Edge Box", username: "", authType: "none",
      desktop: { nodeDesktop: true, nla: false, audio: "local", clipboard: true, clipboardFiles: true },
    });
    expect(parseQuickConnectInput("rdp @123 456 7890")).toMatchObject({ node: "1234567890", label: "RDP @123 456 7890" });
    const via = parseQuickConnectInput("rdp://operator@10.0.0.5:3390 @lab", nodes);
    expect(via).toMatchObject({ protocol: "rdp", host: "10.0.0.5", port: 3390, node: "1234567890", username: "operator" });
    expect(via?.desktop?.nodeDesktop).toBeFalsy();
    expect(parseQuickConnectInput("rdp host @lab", nodes)).toMatchObject({ protocol: "rdp", host: "host", port: 3389, node: "1234567890" });
    expect(parseQuickConnectInput("rdp alice@example.org", nodes)).toMatchObject({ host: "example.org", username: "alice" });
  });
  it("only reuses a saved login through the same node", () => {
    const saved = { id: "s", label: "s", group: "", protocol: "ssh", host: "10.0.0.5", port: 22, username: "root", authType: "password", password: "pw", term: "xterm", keepAliveSecs: 0 } as SessionConfig;
    const viaNode = parseQuickConnectInput("root@10.0.0.5 @lab", nodes)!;
    expect(findSavedLogin([saved], viaNode)).toBeUndefined();
    expect(findSavedLogin([{ ...saved, node: "1234567890" }], viaNode)?.id).toBe("s");
    expect(findSavedLogin([{ ...saved, node: null }], parseQuickConnectInput("root@10.0.0.5")!)?.id).toBe("s");
  });
});

it("has the same node strings in both languages", () => {
  const keys = (o: unknown, prefix = ""): string[] =>
    Object.entries(o as Record<string, unknown>).flatMap(([k, v]) => (typeof v === "object" && v ? keys(v, `${prefix}${k}.`) : [`${prefix}${k}`]));
  expect(keys(nodeResources["en-US"]).sort()).toEqual(keys(nodeResources["zh-CN"]).sort());
});

describe("tab node mark", () => {
  it("uses the first letter or digit, upper case", () => {
    expect(nodeInitial("doufu")).toBe("D");
    expect(nodeInitial("  办公室")).toBe("办");
    expect(nodeInitial("668 289 2642")).toBe("6");
    expect(nodeInitial("-")).toBe("?");
  });
  it("gives a node a stable color, whatever the ID grouping", () => {
    expect(nodeColor("6682892642")).toBe(nodeColor("668 289 2642"));
    const colors = new Set(["1111111111", "2222222222", "3333333333", "4444444444", "5555555555"].map(nodeColor));
    expect(colors.size).toBeGreaterThan(1);
    for (const c of colors) expect(c >= 0 && c < NODE_COLORS).toBe(true);
  });
});
