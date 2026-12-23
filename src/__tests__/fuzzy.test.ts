import { describe, expect, it } from "vitest";
import { bestMatch, fuzzyScore } from "../utils/fuzzy";
import { looksLikeAddress } from "../utils/quickConnect";

describe("fuzzyScore", () => {
  it("matches characters in order, ignoring case and query spaces", () => {
    expect(fuzzyScore("nps", "New PowerShell tab")).not.toBeNull();
    expect(fuzzyScore("new ps", "New PowerShell tab")).not.toBeNull();
    expect(fuzzyScore("psn", "New PowerShell tab")).toBeNull();
  });

  it("ranks prefixes and word starts above scattered hits", () => {
    const prefix = fuzzyScore("split", "Split right")!;
    const inner = fuzzyScore("split", "Equalize splits")!;
    const scattered = fuzzyScore("split", "Save plain list to it")!;
    expect(prefix).toBeGreaterThan(inner);
    expect(inner).toBeGreaterThan(scattered);
  });

  it("matches Chinese labels", () => {
    expect(fuzzyScore("分屏", "向右分屏")).not.toBeNull();
    expect(fuzzyScore("右分", "向右分屏")!).toBeGreaterThan(fuzzyScore("向屏", "向右分屏")!);
  });

  it("an empty query matches everything", () => {
    expect(fuzzyScore("", "anything")).toBe(0);
  });
});

describe("bestMatch", () => {
  it("prefers label hits and finds the strongest keyword regardless of field order", () => {
    expect(bestMatch("web", "web-01", ["root@10.0.0.1"])?.kind).toBe("prefix");
    expect(bestMatch("web", "w-e-b", ["web"])?.kind).toBe("fuzzy");
    expect(bestMatch("web", "prod", ["w-e-b", "root@web-01"])?.kind).toBe("detail");
    expect(bestMatch("web", "prod", [undefined, "w-e-b"])?.kind).toBe("fuzzyDetail");
    expect(bestMatch("zzz", "web", ["host"])).toBeNull();
  });

  it("only matches UUIDs in details contiguously, preserving ordinary username and host searches", () => {
    const login = "admin#12345678-1234-4123-ABCD-000000000030@gateway.test:22";
    expect(fuzzyScore("i302", login)).not.toBeNull();
    expect(bestMatch("i302", "r100", [login])).toBeNull();
    expect(bestMatch("4acd", "r100", [login])).toBeNull();
    expect(bestMatch("abcd-00", "r100", [login])?.kind).toBe("detail");
    expect(bestMatch("admn", "r100", [login])?.kind).toBe("fuzzyDetail");
    expect(bestMatch("gtwy", "r100", [login])?.kind).toBe("fuzzyDetail");
    expect(bestMatch("gateway.test", "r100", [login])?.kind).toBe("detail");
  });
});

describe("looksLikeAddress", () => {
  it("accepts addresses and connect commands", () => {
    for (const s of ["root@10.0.0.1", "ssh web-01", "ssh://a@b:2222", "tcp 127.0.0.1 47331", "telnet://router", "example.com", "10.0.0.1:22", "[::1]:22"]) {
      expect(looksLikeAddress(s), s).toBe(true);
    }
  });
  it("leaves plain search words alone", () => {
    for (const s of ["split", "new tab", "分屏", "web", ""]) {
      expect(looksLikeAddress(s), s).toBe(false);
    }
  });
});
