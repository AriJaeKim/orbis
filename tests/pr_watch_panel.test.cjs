"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const {openPanel} = require("./operator_panel_fixture.cjs");

const open = (t, respond) => openPanel(t, "prWatchPanel", "pr_watch_panel.js", respond);
const active = {runtime: {prs: {status: "active"}}};
const watch = () => ({id: "pr_abc", repository: "owner/repo", number: 7, last_polled_at: "now",
  snapshot: {title: "<img>", head_sha: "abc", checks: {overall: "failed", passed: 2, pending: 1, failed: 1, skipped: 0},
    failed_checks: ["lint"], failed_runs: [42]}});

test("watch, inspect live CI and failed jobs, confirm rerun, then unwatch", async t => {
  const watches = [];
  const {root, calls, click, win} = await open(t, (path, method, payload) => {
    if (path === "/v1/capabilities") return active;
    if (method === "DELETE") watches.pop();
    if (path === "/v1/prs/watch") {
      watches.push(watch());
      return {watching: true, url: payload.url};
    }
    if (path.endsWith("/ci-logs")) return {runs: [{run_id: 42, log: "<img src=x>", truncated: true},
      {run_id: 43, error: "gh_timeout"}], omitted_runs: 1};
    if (path.endsWith("/ci-rerun")) return {rerun: [42], errors: [{run_id: 43, error: "gh_failed"}]};
    return {watches};
  });
  assert.match(root.textContent, /No pull requests/);
  const url = "https://github.com/owner/repo/pull/7";
  root.querySelector("input").value = url;
  win.__fwActiveChatThreadId = "thr_parent";
  await click("Watch PR");
  assert.deepEqual(calls[2], ["/v1/prs/watch", "POST", {url, thread_id: "thr_parent"}]);
  assert.match(root.textContent, /2 passed · 1 pending · 1 failed/);
  await click("Failure logs");
  assert.deepEqual(calls.at(-1), ["/v1/prs/pr_abc/ci-logs", "GET", undefined]);
  assert.match(root.textContent, /<img src=x>\n\[truncated\]\nRun 43\ngh_timeout\nOmitted runs: 1/);
  assert.equal(root.querySelector("img"), null);
  win.confirm = () => false;
  const count = calls.length;
  await click("Rerun failed jobs");
  await click("Stop watching");
  assert.equal(calls.length, count);
  win.confirm = () => true;
  await click("Rerun failed jobs");
  assert.deepEqual(calls.at(-3), ["/v1/prs/pr_abc/ci-rerun", "POST", {}]);
  assert.match(root.textContent, /42 · 43 · gh_failed/);
  await click("Stop watching");
  assert.deepEqual(calls.at(-3), ["/v1/prs/watch/pr_abc", "DELETE", undefined]);
  assert.equal(root.querySelector("article"), null);
});

test("shows daemon setup hints when disabled and retries only while open", async t => {
  let capabilities = {runtime: {prs: {status: "disabled", setup_hint: "Enable pr_watch.enabled"}}};
  const {root, calls, tick, flush} = await open(t, path =>
    path === "/v1/capabilities" ? capabilities : {watches: [watch()]});
  assert.match(root.textContent, /Enable pr_watch.enabled/);
  assert.equal(calls.length, 1);
  capabilities = active;
  await tick();
  assert.match(root.textContent, /owner\/repo/);
  root.open = false;
  await flush();
  await tick();
  assert.equal(calls.length, 3);
});

test("shows fallback checks, discards stale logs on head changes and rejects unsafe IDs", async t => {
  const row = watch();
  const {root, click, tick} = await open(t, path => path === "/v1/capabilities" ? active :
    path.endsWith("/ci-logs") ? {checks: "check output", runs: []} : {watches: [row]});
  await click("Failure logs");
  assert.match(root.textContent, /check output/);
  row.snapshot.head_sha = "def";
  await tick();
  assert.doesNotMatch(root.textContent, /check output/);
  row.id = "../elsewhere";
  await tick();
  assert.match(root.textContent, /Invalid watch identifier/);
  assert.equal(root.querySelector("article"), null);
});

test("enable and disable PR Watch live using the primary daemon setting", async t => {
  let enabled = false;
  const {root, calls, click} = await open(t, (path, method, payload) => {
    if (path === "/v1/capabilities") return {runtime: {prs: {
      configurable: true, enabled, status: enabled ? "active" : "disabled"
    }}};
    if (path === "/v1/prs/settings") {
      assert.equal(method, "PUT");
      enabled = payload.enabled;
      return {enabled};
    }
    assert.equal(enabled, true);
    return {watches: [watch()]};
  });
  await click("Enable PR Watch");
  assert.match(root.textContent, /owner\/repo/);
  await click("Disable PR Watch");
  assert.equal(root.querySelector("article"), null);
  assert.deepEqual(calls.filter(c => c[1] === "PUT").map(c => c[2]), [{enabled:true}, {enabled:false}]);
});

test("omit synthetic and placeholder chat IDs from watch requests", async t => {
  const {root, calls, click, win} = await open(t, path =>
    path === "/v1/capabilities" ? active : {watches: []});
  const url = "https://github.com/owner/repo/pull/7";
  for (const id of ["schedule:123", "subs-console", "-invalid", "a".repeat(65)]) {
    win.__fwActiveChatThreadId = id;
    root.querySelector("input").value = url;
    await click("Watch PR");
    assert.deepEqual(calls.filter(([path]) => path === "/v1/prs/watch").at(-1)[2], {url});
  }
});

test("link a PR to a thread, list it after unwatch, then remove the link", async t => {
  const links = [];
  const link = {id: "prl_0123456789ab", repository: "owner/repo", number: 7, title: "<b>x</b>",
    thread_id: "thr_parent", state: "merged", last_event: "merged", watching: false};
  const {root, calls, click, win} = await open(t, (path, method, payload) => {
    if (path === "/v1/capabilities") return active;
    if (path === "/v1/prs/links") {
      links.push(link);
      return {...link, url: payload.url, created: true};
    }
    if (method === "DELETE") links.pop();
    return {watches: [], links};
  });
  assert.match(root.textContent, /No thread PR links/);
  const [, linkUrl, linkThread] = root.querySelectorAll("input");
  linkUrl.value = "https://github.com/owner/repo/pull/7";
  linkThread.value = "thr_parent";
  await click("Link PR");
  assert.deepEqual(calls.find(([path]) => path === "/v1/prs/links").slice(1),
    ["POST", {url: "https://github.com/owner/repo/pull/7", thread_id: "thr_parent"}]);
  assert.match(root.textContent, /owner\/repo #7 · <b>x<\/b> · thr_parent · merged · last merged · not watching/);
  assert.equal(root.querySelector("b"), null);
  win.confirm = () => false;
  const count = calls.length;
  await click("Remove link");
  assert.equal(calls.length, count);
  win.confirm = () => true;
  await click("Remove link");
  assert.ok(calls.some(c => c[0] === "/v1/prs/links/prl_0123456789ab" && c[1] === "DELETE"));
  assert.match(root.textContent, /No thread PR links/);
});
