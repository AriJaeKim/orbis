/**
 * Tiered command ranking. Mirrors web/assets/slash_score.js;
 * tests/fixtures/slash_score_cases.json pins both.
 */

export interface SlashItem {
  id?: string;
  label: string;
  aliases?: readonly string[];
  description?: string;
}

/**
 * Compute a deterministic fuzzy match score (higher is better), or null when `query` does not match `text`.
 * Substring matches outrank scattered subsequence matches; word-boundary hits add a small bonus.
 */
export function fuzzyMatchScore(query: string, text: string): number | null {
  const q = query.trim().toLowerCase();
  if (!q) return 0;
  const target = text.toLowerCase();
  const exactIdx = target.indexOf(q);
  if (exactIdx !== -1) {
    return 1000 - exactIdx * 2 + (exactIdx === 0 ? 50 : 0);
  }

  let qi = 0;
  let score = 0;
  let consecutive = 0;
  for (let ti = 0; ti < target.length && qi < q.length; ti += 1) {
    if (target[ti] === q[qi]) {
      consecutive += 1;
      const atBoundary = ti === 0 || " /-".includes(target[ti - 1]);
      score += 10 + consecutive * 6 + (atBoundary ? 8 : 0);
      qi += 1;
    } else {
      consecutive = 0;
    }
  }
  return qi === q.length ? score : null;
}

const normalize = (query: string) => query.trim().replace(/^\//, "").toLowerCase();

/** 0 (best) to 6, or null. Names are the id, label and aliases. */
export function slashTier(query: string, item: SlashItem): number | null {
  const q = normalize(query);
  if (!q) return 0;
  const aliases = item.aliases ?? [];
  const names = [item.id ?? "", item.label, ...aliases].filter(Boolean).map((name) => name.toLowerCase());
  if (names.includes(q)) return 0;
  if (names.some((name) => name.startsWith(q))) return 1;
  if (names.some((name) => name.includes(q))) return 2;
  const words = (item.description ?? "").toLowerCase().split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  if (words.includes(q)) return 3;
  if (words.some((word) => word.startsWith(q))) return 4;
  if (words.some((word) => word.includes(q))) return 5;
  const haystack = [item.label, ...aliases, item.description ?? ""].join(" ");
  return fuzzyMatchScore(q, haystack) === null ? null : 6;
}

/** Matching items, best tier first; ties and an empty query keep the given order. */
export function rankSlash<T>(items: readonly T[], query: string, describe: (item: T) => SlashItem): T[] {
  if (!normalize(query)) return [...items];
  return items
    .map((item, index) => ({ item, index, tier: slashTier(query, describe(item)) }))
    .filter((row): row is { item: T; index: number; tier: number } => row.tier !== null)
    .sort((a, b) => a.tier - b.tier || a.index - b.index)
    .map((row) => row.item);
}
