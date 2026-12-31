import { describe, expect, it } from "vitest";

import fixture from "../../../tests/fixtures/slash_score_cases.json";
import { rankSlash, slashTier } from "./slashScore";

describe("slashScore", () => {
  it.each(fixture.cases)("$name", ({ query, expected }) => {
    expect(rankSlash(fixture.items, query, (item) => item).map((item) => item.id)).toEqual(expected);
  });

  it.each(fixture.tiers)("tier $tier for $query", ({ id, query, tier }) => {
    expect(slashTier(query, fixture.items.find((item) => item.id === id)!)).toBe(tier);
  });
});
