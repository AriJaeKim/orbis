"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const {openPanel} = require("./operator_panel_fixture.cjs");

const open = (t, respond) => openPanel(t, "xWatchPanel", "x_watch_panel.js", respond);
const state = (overrides = {}) => ({
  status: "awaiting_sanctioned_feed",
  target_thread_id: "link-investigation-triage",
  interval_bounds_seconds: [900, 86400],
  accounts: [{
    handle: "dextune", enabled: true, interval_seconds: 3600, x_status: "awaiting_sanctioned_feed",
    sources: {rss_atom_url: null, github_atom_url: "https://github.com/dextune.atom",
      github_starred_url: null, x_api_v2_enabled: false, x_api_v2_token_present: null},
    last_checked_at: null, next_check_at: null, seen_status_count: 8, seen_feed_count: null,
    last_result: {github_atom: {ok: false, error: "<img src=x onerror=alert(1)>"}},
    ...overrides,
  }],
});

test("shows honest awaiting status, unknowns and edits sources", async t => {
  let current = state();
  const {root, calls, click} = await open(t, (path, method, payload) => {
    if (method === "PATCH") {
      current = state({sources: {...current.accounts[0].sources, rss_atom_url: payload.rss_atom_url},
        x_status: "active"});
      current.status = "active";
    }
    return current;
  });
  assert.deepEqual(calls[0], ["/v1/x-watch", "GET", undefined]);
  assert.match(root.textContent, /Awaiting a sanctioned X feed/);
  assert.match(root.textContent, /Last check unknown/);
  assert.match(root.textContent, /Seen posts 8 · Seen feed items unknown/);
  assert.match(root.textContent, /<img src=x onerror=alert\(1\)>/);
  assert.equal(root.querySelector("img"), null);
  const rss = root.querySelector('input[type="url"]');
  rss.value = " https://feeds.example.com/dextune.xml ";
  await click("Save");
  assert.deepEqual(calls.at(-1), ["/v1/x-watch", "PATCH", {
    handle: "dextune", interval_seconds: 3600, enabled: true,
    rss_atom_url: "https://feeds.example.com/dextune.xml",
    github_atom_url: "https://github.com/dextune.atom", github_starred_url: null,
  }]);
  assert.match(root.textContent, /Saved @dextune/);
  assert.match(root.textContent, /X: Active/);
});

test("adds a custom account handle", async t => {
  const {root, calls, click} = await open(t, () => state());
  const inputs = [...root.querySelectorAll("input")];
  inputs.at(-1).value = "@someone";
  await click("Add account");
  assert.deepEqual(calls.at(-1), ["/v1/x-watch", "PATCH", {handle: "@someone"}]);
});
