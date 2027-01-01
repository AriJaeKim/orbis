"use strict";
// What Settings says about a custom core: checked and reachable, never the core in use.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");

const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");
function between(start, end, from = 0) {
  const a = html.indexOf(start, from);
  assert.notEqual(a, -1, "missing start marker: " + start);
  const b = html.indexOf(end, a + start.length);
  assert.notEqual(b, -1, "missing end marker: " + end);
  return html.slice(a, b);
}

test("custom core: the probe path is one the page's own CSP allows", () => {
  const csp = fs.readFileSync("rust/crates/fw-daemon/src/web_host_routes/web_ui/boot.rs", "utf8");
  assert.match(csp, /http:\/\/127\.0\.0\.1:\*\/v1\/health;/);
  assert.match(html, /\+ V1_ROUTES\.getHealth, \{\s*cache: "no-store"/);
});

test("custom core: a verified core reads as reachable, never as the core in use", () => {
  const src = between("  function renderCoreConnect(", "  function setEncryptionMode(");
  const els = {};
  const el = () => ({ classList: { toggle() {} }, setAttribute() {}, style: {}, className: "", textContent: "" });
  for (const id of ["coreModeStatusTag", "uthCoreBadge", "coreCustomStatus"]) els[id] = el();
  const state = { coreConfig: { mode: "custom", endpoint: "http://127.0.0.1:7842", verified: true } };
  const render = vm.runInNewContext(src + "\nrenderCoreConnect", { state, document: {}, $: (id) => els[id] || null });
  render();
  assert.equal(els.coreModeStatusTag.textContent, "Custom · Verified, not active");
  assert.doesNotMatch(els.coreModeStatusTag.className, /\bok\b/);
  assert.match(els.coreCustomStatus.textContent, /^Verified, not active · .*This page still uses its own daemon\.$/);
  assert.doesNotMatch(html, /Custom · Connected|Verify (&amp;|&) Connect/);
  state.coreConfig.mode = "bundled";
  render();
  assert.match(els.coreModeStatusTag.className, /\bok\b/);
});

test("custom core: another port exposes liveness without credentials or a verified identity", async () => {
  const src = between("  function validateCoreEndpoint(", "  function setEncryptionMode(");
  const state = { coreConfig: {} };
  const els = {
    customCoreEndpoint: { value: "http://127.0.0.1:7843" },
    coreCustomStatus: {}, settingsCoreCustomStatus: {}, coreModeStatusTag: {}, uthCoreBadge: {}
  };
  const calls = [], toasts = [];
  let reply = { ok: true };
  const verify = vm.runInNewContext(src + "\nverifyCustomCoreEndpoint", {
    state, URL, location: new URL("http://127.0.0.1:7842"), AbortSignal,
    document: {}, $: (id) => els[id], savePass3State() {}, saveLivePrefs() {},
    showToast: (msg) => toasts.push(msg),
    fetch: async (url, opts) => {
      calls.push([url, opts]);
      return { ok: true, status: 200, json: async () => reply };
    }
  }, {
    filename: require.resolve("../web/index.html"),
    importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
  });
  await verify();
  assert.equal(calls.length, 1);
  const [[url, opts]] = calls;
  assert.equal(url, "http://127.0.0.1:7843/v1/health");
  assert.equal(opts.credentials, "omit");
  assert.equal(opts.mode, "cors");
  assert.equal(opts.redirect, "error");
  assert.equal(opts.referrerPolicy, "no-referrer");
  assert.deepEqual({ ...opts.headers }, { Accept: "application/vnd.orbis.liveness+json" });
  assert.equal(state.coreConfig.verified, false);
  assert.match(toasts.at(-1), /reachable.*identity unverified/i);
  for (const tag of [els.coreModeStatusTag, els.uthCoreBadge]) {
    assert.match(tag.textContent, /Reachable$/);
    assert.doesNotMatch(tag.className, /\bok\b/);
  }
  assert.deepEqual(els.coreCustomStatus, {}, "the old sheet is not a second status owner");
  assert.match(els.settingsCoreCustomStatus.textContent, /7843.*reachable.*identity unverified.*own daemon/i);
  assert.doesNotMatch(els.settingsCoreCustomStatus.className, /is-error|is-ok/);
  delete els.settingsCoreCustomStatus;
  await verify();
  assert.match(els.coreCustomStatus.textContent, /7843.*reachable.*identity unverified.*own daemon/i);
  assert.doesNotMatch(els.coreCustomStatus.className, /is-error|is-ok/);

  reply = { ok: true, service: "another-service" };
  await verify();
  assert.match(els.coreModeStatusTag.textContent, /Unverified$/);
  assert.match(els.coreCustomStatus.textContent, /unexpected health response/);
  reply = { ok: true };
  els.customCoreEndpoint.value = "http://127.0.0.1:7842";
  await verify();
  assert.equal(calls.at(-1)[1].headers.Accept, "application/json");
  assert.match(els.coreCustomStatus.textContent, /unexpected health response/);
});
