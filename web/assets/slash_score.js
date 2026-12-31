/* Tiered command ranking. Mirrors desktop/src/components/slashScore.ts;
 * tests/fixtures/slash_score_cases.json pins both. */
(function (root) {
  "use strict";

  /** Higher is better; null when `query` is not a subsequence of `text`. */
  function fuzzyMatchScore(query, text) {
    const q = query.trim().toLowerCase();
    if (!q) return 0;
    const target = text.toLowerCase();
    const exactIdx = target.indexOf(q);
    if (exactIdx !== -1) return 1000 - exactIdx * 2 + (exactIdx === 0 ? 50 : 0);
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

  const normalize = (query) => query.trim().replace(/^\//, "").toLowerCase();

  /** 0 (best) to 6, or null. Names are the id, label and aliases. */
  function slashTier(query, item) {
    const q = normalize(query);
    if (!q) return 0;
    const aliases = item.aliases || [];
    const names = [item.id, item.label, ...aliases].filter(Boolean).map((name) => name.toLowerCase());
    if (names.includes(q)) return 0;
    if (names.some((name) => name.startsWith(q))) return 1;
    if (names.some((name) => name.includes(q))) return 2;
    const words = (item.description || "").toLowerCase().split(/[^\p{L}\p{N}]+/u).filter(Boolean);
    if (words.includes(q)) return 3;
    if (words.some((word) => word.startsWith(q))) return 4;
    if (words.some((word) => word.includes(q))) return 5;
    const haystack = [item.label, ...aliases, item.description || ""].join(" ");
    return fuzzyMatchScore(q, haystack) === null ? null : 6;
  }

  /** Matching items, best tier first; ties and an empty query keep the given order. */
  function rankSlash(items, query, describe = (item) => item) {
    if (!normalize(query)) return [...items];
    return items
      .map((item, index) => ({ item, index, tier: slashTier(query, describe(item)) }))
      .filter((row) => row.tier !== null)
      .sort((a, b) => a.tier - b.tier || a.index - b.index)
      .map((row) => row.item);
  }

  const api = { fuzzyMatchScore, slashTier, rankSlash };
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.fwSlashScore = api;
})(typeof window === "object" ? window : globalThis);
