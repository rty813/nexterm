/**
 * Subsequence match for the command palette: every query character must appear in
 * order. Higher is better; null when it does not match. Consecutive hits, hits at the
 * start of a word and an exact prefix score extra. Case-insensitive; spaces in the
 * query are ignored so "new ps" finds "New PowerShell tab".
 */
export function fuzzyScore(query: string, text: string): number | null {
  const q = query.toLowerCase().replace(/\s+/g, "");
  if (!q) return 0;
  const s = text.toLowerCase();
  let score = 0;
  let from = 0;
  let prev = -2;
  for (const ch of q) {
    const i = s.indexOf(ch, from);
    if (i < 0) return null;
    score += 1;
    if (i === prev + 1) score += 3;
    if (i === 0 || /[\s\-_./@:>()（）]/.test(s[i - 1])) score += 2;
    prev = i;
    from = i + 1;
  }
  if (s.startsWith(query.toLowerCase().trim())) score += 6;
  // Shorter texts win ties.
  return score - s.length / 100;
}

const UUID = /[a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12}/i;

/** A label hit always wins over details, even if a keyword matches verbatim. */
export function bestMatch(query: string, label: string, keywords: (string | undefined)[] = []) {
  const q = query.trim().toLowerCase();
  const name = label.toLowerCase();
  const score = fuzzyScore(q, name);
  if (score !== null) {
    const kind = name === q ? "exact" : name.startsWith(q) ? "prefix" : name.includes(q) ? "substring" : "fuzzy";
    return { kind, score } as const;
  }

  let direct: number | null = null;
  let scattered: number | null = null;
  for (const field of keywords) {
    if (!field) continue;
    if (field.toLowerCase().includes(q)) {
      const hit = fuzzyScore(q, field)!;
      if (direct === null || hit > direct) direct = hit;
    } else if (direct === null) {
      // A bastion login can contain an opaque UUID. Only a contiguous query may
      // match it, never a subsequence spanning the login, UUID and port.
      for (const part of field.split(UUID)) {
        const hit = fuzzyScore(q, part);
        if (hit !== null && (scattered === null || hit > scattered)) scattered = hit;
      }
    }
  }
  if (direct !== null) return { kind: "detail", score: direct } as const;
  return scattered === null ? null : { kind: "fuzzyDetail", score: scattered } as const;
}
