import { describe, expect, it } from "vitest";
import { rankPaletteItems, type PaletteEntry } from "../utils/commandPalette";

const session = (label: string, recentRank?: number): PaletteEntry => ({ section: "sessions", label, recentRank });
const tab = (label: string, detail: string): PaletteEntry => ({ section: "tabs", label, keywords: [detail] });

describe("command palette ordering", () => {
  it("puts the exact session first, excludes UUID noise and groups the other hits by relevance", () => {
    const noise = tab("r100", "admin#12345678-1234-4123-ABCD-000000000030@gateway.test:22");
    const weak = tab("other", "i-3-0-2");
    const exact = session("i302");
    const partial = session("in302", 0);
    const { best, items } = rankPaletteItems([noise, weak, partial, exact], "I302", false);
    expect(best).toBe(exact);
    expect(items).toEqual([exact, partial, weak]);
  });

  it("ranks exact, prefix, substring and fuzzy names before direct and fuzzy details", () => {
    const entries = [
      session("web"), session("web-server"), session("prod-web"), session("w-e-b"),
      { ...session("prod"), keywords: ["web"] }, { ...session("test"), keywords: ["w-eb"] },
    ];
    expect(rankPaletteItems([...entries].reverse(), "web", false).items).toEqual(entries);
  });

  it("breaks equal matches by open tab, then recency, then original order", () => {
    const open = tab("prod", "example.test");
    const recent = session("prod", 0);
    const older = session("prod", 3);
    const other = session("prod");
    const { best, items } = rankPaletteItems([other, older, recent, open], "prod", false);
    expect(best).toBe(open);
    expect(items).toEqual([open, recent, older, other]);
  });

  it("promotes across sections and counts the winner once toward its section limit", () => {
    const action: PaletteEntry = { section: "actions", label: "split" };
    expect(rankPaletteItems([session("split-01"), action], "split", false).best).toBe(action);
    const entries = Array.from({ length: 12 }, (_, i) => session("web-" + i));
    const exact = session("web");
    const { items } = rankPaletteItems([...entries, exact], "web", false);
    expect(items).toEqual([exact, ...entries.slice(0, 7)]);
  });

  it("keeps quick connect ahead of partial hits but prefers an exact saved name", () => {
    const connect: PaletteEntry = { section: "connect", label: "Connect to a.test" };
    const partial = session("a.test-web");
    const exact = session("a.test");
    expect(rankPaletteItems([connect, partial], "a.test", false)).toEqual({ items: [connect, partial], best: undefined });
    expect(rankPaletteItems([connect, partial, exact], "a.test", false).items).toEqual([exact, connect, partial]);
  });

  it("preserves empty-query order and skips promotion for commands-only searches", () => {
    const entries = [tab("z", "server"), session("y", 0), session("a", 1)];
    expect(rankPaletteItems(entries, "", false)).toEqual({ items: entries, best: undefined });
    const action: PaletteEntry = { section: "actions", label: "split" };
    const other: PaletteEntry = { section: "actions", label: "split right" };
    expect(rankPaletteItems([other, action], "split", true)).toEqual({ items: [action, other], best: undefined });
    expect(rankPaletteItems(entries, "missing", false)).toEqual({ items: [], best: undefined });
  });
});
