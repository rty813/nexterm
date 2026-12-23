import { bestMatch } from "./fuzzy";

const LIMIT = { connect: 1, tabs: 8, sessions: 8, shells: 4, actions: 40 };
type Section = keyof typeof LIMIT;

export interface PaletteEntry {
  section: Section;
  label: string;
  keywords?: (string | undefined)[];
  recentRank?: number;
}

// A saved name can itself look like an address. Prefer that exact match over
// creating a new connection, but keep explicit addresses ahead of partial hits.
const PRIORITY = { exact: 0, connect: 1, prefix: 2, substring: 3, fuzzy: 4, detail: 5, fuzzyDetail: 6 };

function sortedMatches<T extends PaletteEntry>(entries: T[], query: string): T[] {
  const hits: { item: T; kind: keyof typeof PRIORITY; score: number }[] = [];
  for (const item of entries) {
    if (item.section === "connect") {
      hits.push({ item, kind: "connect", score: 0 });
      continue;
    }
    const match = bestMatch(query, item.label, item.keywords);
    if (match) hits.push({ item, ...match });
  }

  hits.sort((a, b) =>
    PRIORITY[a.kind] - PRIORITY[b.kind] ||
    b.score - a.score ||
    Number(b.item.section === "tabs") - Number(a.item.section === "tabs") ||
    (a.item.recentRank ?? Number.MAX_SAFE_INTEGER) - (b.item.recentRank ?? Number.MAX_SAFE_INTEGER)
  );
  return hits.map(({ item }) => item);
}

export function rankPaletteItems<T extends PaletteEntry>(entries: T[], query: string, commandsOnly: boolean) {
  const ordered = query ? sortedMatches(entries, query) : entries;
  // Promote one result without duplicating it or using an extra slot. The
  // remaining sections follow their strongest remaining hit (insertion order).
  const best = query && !commandsOnly && ordered[0]?.section !== "connect" ? ordered[0] : undefined;
  const groups = new Map<Section, T[]>();
  for (const item of ordered) {
    if (item === best) continue;
    const section = item.section;
    let group = groups.get(section);
    if (!group) {
      group = [];
      groups.set(section, group);
    }
    if (group.length < LIMIT[section] - Number(best?.section === section)) group.push(item);
  }
  const items = Array.from(groups.values()).flat();
  if (best) items.unshift(best);
  return { items, best };
}
