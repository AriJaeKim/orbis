const assert = require("node:assert/strict");
const test = require("node:test");

const { rankSlash, slashTier } = require("../web/assets/slash_score.js");
const fixture = require("./fixtures/slash_score_cases.json");

test("web slash ranking matches the shared cases", () => {
  for (const { name, query, expected } of fixture.cases) {
    assert.deepEqual(rankSlash(fixture.items, query).map((item) => item.id), expected, name);
  }
  for (const { id, query, tier } of fixture.tiers) {
    assert.equal(slashTier(query, fixture.items.find((item) => item.id === id)), tier, query);
  }
});
