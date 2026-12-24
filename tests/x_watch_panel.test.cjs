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

const triageState = (triage = {}) => ({...state(), triage: {
  source: "default", instructions: "Built-in <b>rules</b>", instructions_path: null,
  truncated: false, error: null, max_bytes: 4096, ...triage,
}});

test("shows and edits the triage instructions", async t => {
  let current = triageState();
  const {root, calls, click, input} = await open(t, (path, method, payload) => {
    if (method === "PATCH") {
      current = payload.triage_instructions
        ? triageState({source: "config", instructions: payload.triage_instructions})
        : payload.triage_instructions_path
          ? triageState({source: "file", instructions: "From a file", instructions_path: payload.triage_instructions_path})
          : triageState();
    }
    return current;
  });
  const text = root.querySelector('[name="triage_instructions"]');
  const file = root.querySelector('[name="triage_instructions_path"]');
  assert.match(root.textContent, /Using the built-in instructions · Limit 4096 bytes/);
  assert.match(root.textContent, /Built-in <b>rules<\/b>/);
  assert.equal(root.querySelector("b"), null);
  assert.equal(text.value, "", "saving must not pin the default text");

  input("triage_instructions", "Be brief.\nRate 1 to 5.");
  await click("Save instructions");
  assert.deepEqual(calls.at(-1), ["/v1/x-watch", "PATCH", {triage_instructions: "Be brief.\nRate 1 to 5."}]);
  assert.match(root.textContent, /Using your custom instructions/);
  assert.equal(text.value, "Be brief.\nRate 1 to 5.");

  input("triage_instructions_path", " triage/rules.md ");
  await click("Use file");
  assert.deepEqual(calls.at(-1), ["/v1/x-watch", "PATCH", {triage_instructions_path: "triage/rules.md"}]);
  assert.match(root.textContent, /Using an instructions file · triage\/rules\.md/);
  assert.deepEqual([text.value, file.value], ["", "triage/rules.md"]);

  await click("Use default");
  assert.deepEqual(calls.at(-1), ["/v1/x-watch", "PATCH",
    {triage_instructions: null, triage_instructions_path: null}]);
  assert.deepEqual([text.value, file.value], ["", ""]);
});

test("reports an unusable instructions file and keeps drafts", async t => {
  let current = triageState({instructions_path: "gone.md", error: "triage_instructions_unreadable", truncated: true});
  const {root, click, input, tick} = await open(t, (path, method, payload) =>
    method === "PATCH" && payload.triage_instructions ? {error: {code: "triage_instructions_too_large"}} : current);
  const text = root.querySelector('[name="triage_instructions"]');
  assert.match(root.textContent, /Your file could not be used \(triage_instructions_unreadable\)/);
  assert.match(root.textContent, /Cut at the size limit/);
  input("triage_instructions", "My draft");
  await click("Save instructions");
  assert.match(root.textContent, /triage_instructions_too_large/);
  await tick();
  await click("Save");
  assert.equal(text.value, "My draft", "refreshes and account saves keep the draft");
  current = state();
  await click("Refresh");
  assert.equal(text.closest("article").hidden, true, "a daemon without the contract shows no editor");
});
