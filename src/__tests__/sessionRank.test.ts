import { describe, expect, it } from "vitest";
import { rankSessionsByUse, type SessionUsage } from "../utils/sessionTree";

const sessions = [{ id: "a" }, { id: "b" }, { id: "c" }, { id: "d" }];

const usage: SessionUsage = {
  a: { count: 3, lastUsed: 100 },
  b: { count: 9, lastUsed: 10 },
  c: { count: 3, lastUsed: 500 },
  d: { count: 1, lastUsed: 50 },
};

describe("sidebar use ranking", () => {
  it("ranks by how often sessions were opened", () => {
    expect(rankSessionsByUse(sessions, usage, "frequent")).toEqual(["b", "c", "a", "d"]);
  });

  it("ranks by last use", () => {
    expect(rankSessionsByUse(sessions, usage, "recent")).toEqual(["c", "a", "d", "b"]);
  });

  it("leaves out deleted sessions, sessions never used, and rows below the threshold", () => {
    expect(rankSessionsByUse(sessions, { ...usage, gone: { count: 7, lastUsed: 9 } }, "frequent")).toEqual([
      "b",
      "c",
      "a",
      "d",
    ]);
    expect(rankSessionsByUse(sessions, usage, "frequent", 3, 3)).toEqual(["b", "c", "a"]);
    expect(rankSessionsByUse(sessions, { d: { count: 0, lastUsed: 0 } }, "recent")).toEqual([]);
  });

  it("limits the list and keeps a stable order for ties", () => {
    expect(rankSessionsByUse(sessions, usage, "frequent", 2)).toEqual(["b", "c"]);
    const tie: SessionUsage = {
      a: { count: 2, lastUsed: 5 },
      b: { count: 2, lastUsed: 5 },
    };
    expect(rankSessionsByUse(sessions, tie, "frequent")).toEqual(["a", "b"]);
  });
});
