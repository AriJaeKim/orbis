"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const SCRIPT = "context_lifecycle_panel.js";
const html = require("./support/web_page.cjs").dashboardPage();
const generatedRoutes = fs.readFileSync("web/assets/generated/v1-routes.js", "utf8");

function makeNode(tag, text) {
  const _dataset = {};
  const self = {
    tag, textContent: text ?? "", value: "", checked: false, disabled: false, hidden: false,
    name: "", placeholder: "", children: [], listeners: {}, parent: null,
    append(...items) { for (const item of items) { if (typeof item === "string") continue; item.parent = self; self.children.push(item); } },
    replaceChildren(...items) { self.children.length = 0; self.append(...items); },
    addEventListener(type, handler) { self.listeners[type] = handler; },
  };
  Object.defineProperty(self, "dataset", { get() { return _dataset; }, enumerable: true });
  return self;
}
function findAll(root, pred, out = []) {
  if (pred(root)) out.push(root);
  for (const child of root.children || []) findAll(child, pred, out);
  return out;
}
const loadRoutesModule = () => import("data:text/javascript;base64," + Buffer.from(generatedRoutes, "utf8").toString("base64"));

async function openPanel(respond, opts = {}) {
  const routesMod = await loadRoutesModule();
  const calls = [], content = makeNode("div");
  let setup, status = "", confirmCalls = [], copied = null, privateFetchCalls = 0;
  const run = async action => {
    try { status = await action(); } catch (err) { status = "failed: " + err.message; }
  };
  const button = (label, action) => { const btn = makeNode("button", label); btn.click = action; return btn; };
  const fwPrivateFetch = () => { privateFetchCalls++; throw new Error("Unexpected private API route"); };
  const fetch = async (path, init = {}) => {
    const method = init.method || "GET";
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push({path, method, body, init});
    try {
      const res = await respond(path, method, body);
      if (res && typeof res.__status === "number") {
        return {
          status: res.__status,
          ok: res.__status >= 200 && res.__status < 300,
          json: async () => res.data,
        };
      }
      return {status: 200, ok: true, json: async () => res};
    } catch (err) {
      const m = /\bHTTP (\d{3})\b/.exec(err?.message || "");
      const code = err?.status || (m ? Number(m[1]) : 500);
      return {status: code, ok: false, json: async () => ({error: {message: err.message}})};
    }
  };
  const request = async () => fwPrivateFetch();
  const window = {
    __fwActiveChatThreadId: opts.activeThreadId ?? "thr-alpha",
    confirm: msg => { confirmCalls.push(msg); return opts.confirmResult ?? true; },
    navigator: {clipboard: {writeText: async txt => { copied = txt; }}},
    fetch,
    fwPrivateFetch,
    FWOperatorPanel: {
      el: makeNode, button, request,
      mount(id, fn) {
        assert.equal(id, "contextLifecyclePanel");
        setup = fn;
      },
    },
  };
  const source = fs.readFileSync("web/assets/" + SCRIPT, "utf8")
    .replaceAll('import("./generated/v1-routes.js")', "Promise.resolve(routesMod)");
  vm.runInNewContext(source, {
    window, routesMod, Promise, Number, Array, Object, Set, Error, String, Boolean,
  });
  const refresh = await setup(content, run);
  const forms = findAll(content, n => n.tag === "form");
  return {
    content, calls, refresh, confirmCalls, window,
    privateFetchCalls: () => privateFetchCalls,
    copied: () => copied,
    status: () => status,
    forms,
    findAll: pred => findAll(content, pred),
  };
}

function baseProfile(key, extra = {}) {
  return {
    schema_version: 1, revision: 2, thread_key: key,
    overrides: {auto_compact_threshold_pct: 72, compact_rearm_pct: 55, ...extra.overrides},
    bindings: {ml_claude_excluded: extra.mlExcluded ?? false},
    effective_policy: {auto_compact_threshold_pct: 72, compact_rearm_pct: 55, auto_clear_threshold_pct: 92},
    overridden_fields: extra.overridden ?? ["auto_compact_threshold_pct", "compact_rearm_pct"],
    runtime: {observed_context_pct: extra.pct === undefined ? null : extra.pct, prior_compactions: 3, generation: 1, last_clear_blocked_reason: extra.blocked ?? null},
  };
}
function baseHealth(key, extra = {}) {
  return {
    schema_version: 1, revision: 2, thread_key: key, effective_policy: {},
    runtime: {observed_context_pct: extra.pct === undefined ? null : extra.pct, prior_compactions: 3, generation: 1, last_clear_blocked_reason: extra.blocked ?? null},
    warnings: extra.warnings ?? [],
  };
}

function baseBookmark(key, sha = "abc123def456") {
  return {
    schema_version: 2, thread_key: key,
    bookmark: {thread_key: key, generation: 1, summary: "Current state", content_sha256: sha},
    content_sha256: sha,
    markdown_path: "sessions/bookmarks/" + key + ".md",
    markdown_preview: "# Bookmark\nCurrent state",
    restore_state: {needs_restore: true},
  };
}

test("index.html mounts contextLifecyclePanel and loads the script", () => {
  assert.ok(html.includes('id="contextLifecyclePanel"'));
  assert.ok(html.includes('src="/assets/' + SCRIPT + '"'));
  assert.ok(generatedRoutes.includes('postThreadsIdClear: "/v1/threads/{id}/clear"'));
});

test("renders unknown observed_context_pct as em-dash, ML badge, overridden markers, and warnings", async () => {
  const panel = await openPanel(path => {
    if (path.endsWith("/profile")) return baseProfile("orbis:thr-alpha", {mlExcluded: true, pct: null, blocked: "bookmark_stale"});
    if (path.endsWith("/health")) return baseHealth("orbis:thr-alpha", {pct: null, blocked: "bookmark_stale", warnings: ["clear_blocked"]});
    if (path.endsWith("/bookmark")) return baseBookmark("orbis:thr-alpha");
    throw new Error("Unexpected path: " + path);
  });
  await panel.refresh();
  const mlBadge = panel.findAll(n => n.textContent === "ML-Isolated (Claude Excluded)")[0];
  assert.equal(mlBadge.hidden, false);
  const summary = panel.findAll(n => n.textContent.includes("Observed context:"))[0];
  assert.match(summary.textContent, /Observed context: —/);
  assert.match(summary.textContent, /Compactions: 3/);
  assert.match(summary.textContent, /Clears: 1/);
  assert.match(summary.textContent, /Last clear blocked: bookmark_stale/);
  const warn = panel.findAll(n => n.textContent.startsWith("Warnings:"))[0];
  assert.equal(warn.textContent, "Warnings: clear_blocked");
  const overLabels = panel.findAll(n => n.dataset?.overridden === "true").map(n => n.dataset.field);
  assert.deepEqual(overLabels, ["auto_compact_threshold_pct", "compact_rearm_pct"]);
});

test("t3 thread key encodes lifecycle evaluate via threadKey and disables native clear", async () => {
  const panel = await openPanel((path, method) => {
    if (path.endsWith("/profile")) return baseProfile("t3:mcp:1");
    if (path.endsWith("/health")) return baseHealth("t3:mcp:1", {pct: 84});
    if (path.endsWith("/bookmark")) return baseBookmark("t3:mcp:1");
    if (path.endsWith("/lifecycle/evaluate") && method === "POST") {
      return {
        decision: "compact", trigger_hit: true, next_armed: false,
        rearm_tokens: 110000, hard_clear_tokens: 184000,
        reason_codes: ["threshold_crossed"],
        cost_comparison: {compact_effective_tokens: 20000, clear_restore_effective_tokens: 14000, estimated_savings_tokens: 6000, estimated_savings_pct: 30},
      };
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "t3:mcp:1"});
  await panel.refresh();
  const clearBtn = panel.findAll(n => n.textContent === "Clear native thread")[0];
  assert.equal(clearBtn.disabled, true);

  const evalForm = panel.forms[2];
  evalForm.listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  const evalCall = panel.calls.find(c => c.path.includes("/lifecycle/evaluate"));
  assert.equal(evalCall.path, "/v1/threads/t3%3Amcp%3A1/lifecycle/evaluate");
  const pre = panel.findAll(n => n.tag === "pre" && n.textContent.includes("decision: compact"))[0];
  assert.ok(pre);
  assert.match(pre.textContent, /rearm_tokens: 110000/);
  assert.match(pre.textContent, /hard_clear_tokens: 184000/);
  assert.match(pre.textContent, /reason_codes: threshold_crossed/);
});

test("surfaces 409 invalid_effective_policy on profile save and confirms native clear + restore copy", async () => {
  const panel = await openPanel((path, method, body) => {
    if (path.endsWith("/profile") && method === "GET") return baseProfile("orbis:thr-1");
    if (path.endsWith("/profile") && method === "PATCH") {
      throw new Error("HTTP 409 · invalid_effective_policy");
    }
    if (path.endsWith("/health")) return baseHealth("orbis:thr-1", {pct: 40});
    if (path.endsWith("/bookmark")) return baseBookmark("orbis:thr-1", "sha999");
    if (path === "/v1/threads/thr-1/clear" && method === "POST") {
      assert.deepEqual({...body}, {expected_last_message_id: "m-9", handoff_summary: "Handoff note"});
      return {schema_version: 1, thread: {id: "thr-1", messages: [{id: "h-1", role: "system", content: "Handoff note"}], clear_events: [{handoff_message_id: "h-1"}]}};
    }
    if (path.endsWith("/restore") && method === "POST") {
      assert.deepEqual({...body}, {expected_sha256: "sha999"});
      return {
        ...baseBookmark("orbis:thr-1", "sha999"),
        restore_prompt: "RESUME FROM BOOKMARK sha999",
      };
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-1", confirmResult: true});
  await panel.refresh();

  // Trigger 409 policy conflict after editing a profile field
  const compactPct = panel.findAll(n => n.name === "auto_compact_threshold_pct")[0];
  compactPct.value = "90";
  compactPct.listeners.input();
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  const errBox = panel.findAll(n => n.textContent.includes("409 invalid_effective_policy"))[0];
  assert.ok(errBox && errBox.hidden === false);

  // Trigger native clear with confirm
  const clearForm = panel.forms[4];
  const [lastMsg, handoff] = findAll(clearForm, n => n.tag === "input" || n.tag === "textarea");
  lastMsg.value = "m-9";
  handoff.value = "Handoff note";
  clearForm.listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(panel.confirmCalls.length, 1);
  assert.ok(panel.calls.some(c => c.path === "/v1/threads/thr-1/clear" && c.method === "POST"));

  // Trigger restore and copy
  panel.forms[5].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  const copyBtn = panel.findAll(n => n.textContent === "Copy restore prompt")[0];
  assert.equal(copyBtn.disabled, false);
  await copyBtn.click();
  assert.equal(panel.copied(), "RESUME FROM BOOKMARK sha999");
});

test("supports resetting overrides, saving manual bookmark, and canceling native clear", async () => {
  const panel = await openPanel((path, method, body) => {
    if (path.endsWith("/profile") && method === "GET") return baseProfile("orbis:thr-2");
    if (path.endsWith("/profile") && method === "PATCH") {
      assert.deepEqual({...body}, {overrides: null});
      return baseProfile("orbis:thr-2", {overrides: {}, overridden: []});
    }
    if (path.endsWith("/health")) return baseHealth("orbis:thr-2", {pct: 25});
    if (path.endsWith("/bookmark") && method === "GET") return baseBookmark("orbis:thr-2", "sha1");
    if (path.endsWith("/bookmark") && method === "POST") {
      assert.equal(body.source, "manual");
      assert.equal(body.summary, "Saved progress");
      return baseBookmark("orbis:thr-2", "sha2");
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-2", confirmResult: false});
  await panel.refresh();

  const resetBtn = panel.findAll(n => n.textContent === "Reset overrides")[0];
  await resetBtn.click();
  assert.ok(panel.calls.some(c => c.method === "PATCH" && c.path === "/v1/threads/orbis%3Athr-2/profile"));

  const bmForm = panel.forms[3];
  const [summaryInput] = findAll(bmForm, n => n.tag === "textarea");
  summaryInput.value = "Saved progress";
  bmForm.listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.ok(panel.calls.some(c => c.method === "POST" && c.path === "/v1/threads/orbis%3Athr-2/bookmark"));

  const clearForm = panel.forms[4];
  const [lastMsg, handoff] = findAll(clearForm, n => n.tag === "input" || n.tag === "textarea");
  lastMsg.value = "m-1";
  handoff.value = "Should cancel";
  clearForm.listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(panel.status(), "Clear canceled");
  assert.equal(panel.calls.some(c => c.path.endsWith("/clear")), false);
});

test("makeNode enforces read-only dataset getter matching browser DOM", () => {
  const node = makeNode("label", "Field");
  assert.throws(() => { node.dataset = {field: "x"}; }, TypeError);
  node.dataset.field = "x";
  assert.equal(node.dataset.field, "x");
});

test("clears restore prompt and disables mutation controls on thread switch and failed load", async () => {
  let failThread = false;
  const panel = await openPanel((path, method) => {
    if (failThread && path.includes("thr-broken")) throw new Error("HTTP 500 · daemon_error");
    if (path.endsWith("/profile")) return baseProfile(path.includes("thr-2") ? "orbis:thr-2" : "orbis:thr-1");
    if (path.endsWith("/health")) return baseHealth(path.includes("thr-2") ? "orbis:thr-2" : "orbis:thr-1", {pct: 35});
    if (path.endsWith("/bookmark")) return baseBookmark(path.includes("thr-2") ? "orbis:thr-2" : "orbis:thr-1", "sha-ok");
    if (path.endsWith("/restore") && method === "POST") {
      return {...baseBookmark("orbis:thr-1", "sha-ok"), restore_prompt: "SECRET THREAD 1 RESTORE PROMPT"};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-1"});
  await panel.refresh();

  // Populate restore prompt for thr-1
  panel.forms[5].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  const copyBtn = panel.findAll(n => n.textContent === "Copy restore prompt")[0];
  const restorePre = panel.findAll(n => n.tag === "pre" && n.textContent.includes("SECRET THREAD 1"))[0];
  assert.ok(restorePre);
  assert.equal(copyBtn.disabled, false);

  // Switch to a thread whose load fails -> stale prompt cleared and mutation controls disabled
  failThread = true;
  const keyInput = panel.findAll(n => n.name === "thread_key")[0];
  keyInput.value = "orbis:thr-broken";
  panel.forms[0].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(restorePre.textContent, "");
  assert.equal(copyBtn.disabled, true);
  for (const label of ["Save profile", "Reset overrides", "Save bookmark", "Clear native thread", "Restore bookmark"]) {
    const btn = panel.findAll(n => n.textContent === label)[0];
    assert.equal(btn.disabled, true, label + " should be disabled after failed load");
  }
  const patchCountBefore = panel.calls.filter(c => c.method === "PATCH").length;
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(panel.calls.filter(c => c.method === "PATCH").length, patchCountBefore);

  // Switch to thr-2 which loads -> mutation controls re-enabled, old restore prompt stays cleared
  keyInput.value = "orbis:thr-2";
  panel.forms[0].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(restorePre.textContent, "");
  assert.equal(copyBtn.disabled, true);
  for (const label of ["Save profile", "Reset overrides", "Save bookmark", "Clear native thread", "Restore bookmark"]) {
    const btn = panel.findAll(n => n.textContent === label)[0];
    assert.equal(btn.disabled, false, label + " should re-enable after successful load");
  }
});

test("surfaces HTTP 400 validation errors inline in profileError with 400 prefix", async () => {
  const panel = await openPanel((path, method) => {
    if (path.endsWith("/profile") && method === "GET") return baseProfile("orbis:thr-400");
    if (path.endsWith("/profile") && method === "PATCH") {
      throw new Error("HTTP 400 · compact_rearm_pct must be less than auto_compact_threshold_pct");
    }
    if (path.endsWith("/health")) return baseHealth("orbis:thr-400", {pct: 50});
    if (path.endsWith("/bookmark")) return baseBookmark("orbis:thr-400");
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-400"});
  await panel.refresh();

  const compactPct = panel.findAll(n => n.name === "auto_compact_threshold_pct")[0];
  compactPct.value = "50";
  compactPct.listeners.input();
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  const errBox = panel.findAll(n => n.textContent.includes("Validation error (400)"))[0];
  assert.ok(errBox && errBox.hidden === false);
  assert.match(errBox.textContent, /compact_rearm_pct/);
  assert.doesNotMatch(errBox.textContent, /409/);
});

test("uses same-origin host.fetch without Authorization and never invokes window.fwPrivateFetch", async () => {
  const panel = await openPanel((path, method) => {
    if (path.endsWith("/profile") && method === "GET") return baseProfile("orbis:thr-fetch");
    if (path.endsWith("/health")) return baseHealth("orbis:thr-fetch", {pct: 42});
    if (path.endsWith("/bookmark") && method === "GET") return baseBookmark("orbis:thr-fetch", "sha-f");
    if (path.endsWith("/lifecycle/evaluate") && method === "POST") {
      return {decision: "defer", trigger_hit: false, next_armed: true, reason_codes: []};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-fetch"});
  await panel.refresh();
  panel.forms[2].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));

  assert.equal(panel.privateFetchCalls(), 0);
  assert.ok(panel.calls.length >= 4);
  for (const call of panel.calls) {
    assert.equal(call.init.credentials, "same-origin");
    assert.equal(call.init.cache, "no-store");
    assert.equal(call.init.redirect, "error");
    assert.equal(call.init.headers?.Authorization, undefined);
  }
});

test("invalidates previous thread state and disables controls before throwing on invalid thread key", async () => {
  const panel = await openPanel((path, method) => {
    if (path.endsWith("/profile")) return baseProfile("orbis:thr-1");
    if (path.endsWith("/health")) return baseHealth("orbis:thr-1", {pct: 30});
    if (path.endsWith("/bookmark")) return baseBookmark("orbis:thr-1", "sha-1");
    if (path.endsWith("/restore") && method === "POST") return {...baseBookmark("orbis:thr-1", "sha-1"), restore_prompt: "PREVIOUS PROMPT"};
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-1"});
  await panel.refresh();

  // Populate restore prompt and verify enabled state
  panel.forms[5].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  const copyBtn = panel.findAll(n => n.textContent === "Copy restore prompt")[0];
  const restorePre = panel.findAll(n => n.tag === "pre" && n.textContent === "PREVIOUS PROMPT")[0];
  assert.ok(restorePre);
  assert.equal(copyBtn.disabled, false);

  // Submit invalid thread key -> resets state BEFORE throwing
  const keyInput = panel.findAll(n => n.name === "thread_key")[0];
  keyInput.value = "t3:../escape";
  const callsBefore = panel.calls.length;
  panel.forms[0].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));

  assert.match(panel.status(), /Invalid t3 thread key/);
  assert.equal(restorePre.textContent, "");
  assert.equal(copyBtn.disabled, true);
  for (const label of ["Save profile", "Reset overrides", "Save bookmark", "Clear native thread", "Restore bookmark"]) {
    const btn = panel.findAll(n => n.textContent === label)[0];
    assert.equal(btn.disabled, true, label + " should be disabled after invalid thread key");
  }
  // Background refresh and profile mutation must not resurrect old thread
  await panel.refresh();
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(panel.calls.length, callsBefore);
});

test("saving bookmark without restore_state clears old restore prompt and displays Needs restore", async () => {
  const panel = await openPanel((path, method) => {
    if (path.endsWith("/profile")) return baseProfile("orbis:thr-bm");
    if (path.endsWith("/health")) return baseHealth("orbis:thr-bm", {pct: 55});
    if (path.endsWith("/bookmark") && method === "GET") return baseBookmark("orbis:thr-bm", "oldsha000001");
    if (path.endsWith("/restore") && method === "POST") {
      return {...baseBookmark("orbis:thr-bm", "oldsha000001"), restore_prompt: "STALE RESTORE PROMPT"};
    }
    if (path.endsWith("/bookmark") && method === "POST") {
      // Exact ThreadBookmarkSaveResponse shape (omits restore_state)
      return {
        schema_version: 2,
        thread_key: "orbis:thr-bm",
        content_sha256: "newsha999999",
        markdown_sha256: "mdsha999999",
        paths: {markdown_path: "sessions/bookmarks/orbis:thr-bm.md"},
        markdown_preview: "# Fresh bookmark",
        bookmark: {thread_key: "orbis:thr-bm", generation: 2, summary: "Fresh bookmark", content_sha256: "newsha999999"},
      };
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-bm"});
  await panel.refresh();

  // Populate restore prompt first
  panel.forms[5].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  const copyBtn = panel.findAll(n => n.textContent === "Copy restore prompt")[0];
  const restorePre = panel.findAll(n => n.tag === "pre" && n.textContent === "STALE RESTORE PROMPT")[0];
  assert.ok(restorePre);
  assert.equal(copyBtn.disabled, false);

  // Save new bookmark -> clears old restore prompt and shows "Needs restore"
  const bmForm = panel.forms[3];
  const [summaryInput] = findAll(bmForm, n => n.tag === "textarea");
  summaryInput.value = "Fresh bookmark";
  bmForm.listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));

  assert.equal(restorePre.textContent, "");
  assert.equal(copyBtn.disabled, true);
  const bmInfo = panel.findAll(n => n.tag === "p" && n.textContent.includes("newsha999999"))[0];
  assert.ok(bmInfo);
  assert.match(bmInfo.textContent, /Needs restore/);
  assert.doesNotMatch(bmInfo.textContent, /Restored\/current/);
  const restoreSha = findAll(panel.forms[5], n => n.tag === "input")[0];
  assert.equal(restoreSha.value, "newsha999999");
});

test("background refresh preserves dirty profile, bookmark, and handoff drafts until save or thread switch", async () => {
  let serverPct = 40;
  let serverThreshold = 72;
  const panel = await openPanel((path, method, body) => {
    const key = path.includes("thr-other") ? "orbis:thr-other" : "orbis:thr-draft";
    if (path.endsWith("/profile") && method === "GET") {
      return baseProfile(key, {overrides: {auto_compact_threshold_pct: serverThreshold}});
    }
    if (path.endsWith("/profile") && method === "PATCH") {
      serverThreshold = body.overrides.auto_compact_threshold_pct;
      return baseProfile(key, {overrides: {auto_compact_threshold_pct: serverThreshold}});
    }
    if (path.endsWith("/health")) return baseHealth(key, {pct: serverPct});
    if (path.endsWith("/bookmark")) return baseBookmark(key, "sha-same");
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-draft"});
  await panel.refresh();

  // User edits profile threshold, bookmark draft, handoff text, and restore SHA
  const pctInput = panel.findAll(n => n.name === "auto_compact_threshold_pct")[0];
  pctInput.value = "64";
  pctInput.listeners.input();
  const [bmSummary] = findAll(panel.forms[3], n => n.tag === "textarea");
  bmSummary.value = "Unsaved bookmark draft";
  bmSummary.listeners.input();
  const [clearMsg, clearHandoff] = findAll(panel.forms[4], n => n.tag === "input" || n.tag === "textarea");
  clearMsg.value = "m-42";
  clearMsg.listeners.input();
  clearHandoff.value = "Unsaved handoff summary";
  clearHandoff.listeners.input();

  // Background refresh updates health without clobbering dirty inputs
  serverPct = 81;
  await panel.refresh();
  const healthSummary = panel.findAll(n => n.textContent.includes("Observed context:"))[0];
  assert.match(healthSummary.textContent, /Observed context: 81%/);
  assert.equal(pctInput.value, "64");
  assert.equal(bmSummary.value, "Unsaved bookmark draft");
  assert.equal(clearMsg.value, "m-42");
  assert.equal(clearHandoff.value, "Unsaved handoff summary");

  // Saving profile clears profile dirty flag so later refresh updates profile inputs
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  serverThreshold = 68;
  await panel.refresh();
  assert.equal(pctInput.value, "68");
  assert.equal(bmSummary.value, "Unsaved bookmark draft");
  assert.equal(clearHandoff.value, "Unsaved handoff summary");

  // Explicit thread switch clears remaining drafts
  const keyInput = panel.findAll(n => n.name === "thread_key")[0];
  keyInput.value = "orbis:thr-other";
  panel.forms[0].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(bmSummary.value, "");
  assert.equal(clearMsg.value, "");
  assert.equal(clearHandoff.value, "");
});

test("POST /restore syncs bookmark status to Restored/current and clears stale prompt on 409 conflict", async () => {
  let restoreAttempt = 0;
  const panel = await openPanel((path, method) => {
    if (path.endsWith("/profile")) return baseProfile("orbis:thr-restore");
    if (path.endsWith("/health")) return baseHealth("orbis:thr-restore", {pct: 52});
    if (path.endsWith("/bookmark") && method === "GET") return baseBookmark("orbis:thr-restore", "sha123456789abc");
    if (path.endsWith("/restore") && method === "POST") {
      restoreAttempt++;
      if (restoreAttempt === 1) {
        return {
          schema_version: 2,
          thread_key: "orbis:thr-restore",
          generation: 1,
          content_sha256: "sha123456789abc",
          bookmark: {thread_key: "orbis:thr-restore", generation: 1, summary: "Current state", content_sha256: "sha123456789abc"},
          paths: {markdown_path: "sessions/bookmarks/orbis:thr-restore.md"},
          restore_prompt: "RESTORE PROMPT V1",
        };
      }
      return {
        __status: 409,
        data: {error: {code: "bookmark_sha_mismatch", message: "Bookmark changed since load"}},
      };
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-restore"});
  await panel.refresh();

  const bmInfo = panel.findAll(n => n.tag === "p" && n.textContent.includes("sha123456789"))[0];
  const bmPreview = panel.findAll(n => n.tag === "pre" && n.textContent.includes("Current state"))[0];
  const copyBtn = panel.findAll(n => n.textContent === "Copy restore prompt")[0];
  assert.ok(bmInfo && bmPreview);
  assert.match(bmInfo.textContent, /Needs restore/);
  assert.equal(copyBtn.disabled, true);

  // 1) Successful POST /restore -> immediately flips status to Restored/current, preserves SHA and summary
  panel.forms[5].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(bmInfo.textContent, /Restored\/current/);
  assert.doesNotMatch(bmInfo.textContent, /Needs restore/);
  assert.match(bmInfo.textContent, /SHA sha123456789/);
  assert.match(bmPreview.textContent, /Current state/);
  const restorePre = panel.findAll(n => n.tag === "pre" && n.textContent === "RESTORE PROMPT V1")[0];
  assert.ok(restorePre);
  assert.equal(copyBtn.disabled, false);

  // 2) Subsequent POST /restore returning HTTP 409 -> invalidates bookmark, clears stale restore prompt, and disables Copy & Restore
  panel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(panel.status(), /HTTP 409/); assert.equal(restorePre.textContent, ""); assert.equal(copyBtn.disabled, true);
  assert.equal(findAll(panel.forms[5], n => n.tag === "button")[0].disabled, true);
  assert.doesNotMatch(panel.findAll(n => n.tag === "p").map(n => n.textContent).join("\n"), /Restored\/current/);
});

test("restore with changed SHA discards stale preview/path, and editing thread key blocks mutations", async () => {
  const panel = await openPanel((path, method) => {
    if (path.endsWith("/profile")) return baseProfile("orbis:thr-alpha");
    if (path.endsWith("/health")) return baseHealth("orbis:thr-alpha", {pct: 50});
    if (path.endsWith("/bookmark") && method === "GET") {
      return {
        ...baseBookmark("orbis:thr-alpha", "sha111111111111"),
        markdown_path: "sessions/bookmarks/old-gen1.md",
        markdown_preview: "OLD GEN 1 SUMMARY",
      };
    }
    if (path.endsWith("/restore") && method === "POST") {
      return {
        schema_version: 2,
        thread_key: "orbis:thr-alpha",
        generation: 2,
        content_sha256: "sha222222222222",
        bookmark: {thread_key: "orbis:thr-alpha", generation: 2, summary: "NEW GEN 2 SUMMARY", content_sha256: "sha222222222222"},
        restore_prompt: "RESTORE PROMPT GEN 2",
      };
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-alpha"});
  await panel.refresh();

  const bmInfo = panel.findAll(n => n.tag === "p" && n.textContent.includes("sha111111111"))[0];
  const bmPreview = panel.findAll(n => n.tag === "pre" && n.textContent.includes("OLD GEN 1 SUMMARY"))[0];
  panel.findAll(n => n.placeholder && n.placeholder.includes("Expected SHA-256"))[0].value = "";
  panel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmInfo.textContent, /Generation 2/); assert.match(bmInfo.textContent, /SHA sha222222222/);
  assert.doesNotMatch(bmInfo.textContent, /old-gen1\.md/); assert.equal(bmPreview.textContent, "NEW GEN 2 SUMMARY");

  const keyInput = panel.findAll(n => n.name === "thread_key")[0], saveProfileBtn = panel.findAll(n => n.textContent === "Save profile")[0];
  keyInput.value = "orbis:thr-beta"; keyInput.listeners.input(); assert.equal(saveProfileBtn.disabled, true);
  panel.forms[1].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(panel.status(), /Load a thread before modifying lifecycle state/); assert.equal(panel.calls.some(c => c.method === "PATCH"), false);
});

test("tracks dirty profile fields individually across refresh and PATCHes only edited fields", async () => {
  let profileFetch = 0;
  let patchedBody = null;
  const panel = await openPanel((path, method, body) => {
    if (path.endsWith("/profile") && method === "GET") {
      profileFetch++;
      const p = baseProfile("orbis:thr-dirty");
      p.overrides.auto_clear_enabled = profileFetch === 1 ? true : false;
      p.overrides.auto_compact_threshold_pct = 75;
      return p;
    }
    if (path.endsWith("/profile") && method === "PATCH") {
      patchedBody = body;
      return baseProfile("orbis:thr-dirty");
    }
    if (path.endsWith("/health")) return baseHealth("orbis:thr-dirty", {pct: 40});
    if (path.endsWith("/bookmark")) return baseBookmark("orbis:thr-dirty", "sha999");
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-dirty"});
  await panel.refresh();

  const compactPct = panel.findAll(n => n.name === "auto_compact_threshold_pct")[0];
  const autoClear = panel.findAll(n => n.name === "auto_clear_enabled")[0];
  assert.equal(autoClear.value, "true");
  compactPct.value = "88";
  compactPct.listeners.input();

  // Background refresh updates untouched auto_clear_enabled from server while keeping dirty compactPct
  await panel.refresh(); assert.equal(compactPct.value, "88"); assert.equal(autoClear.value, "false");
  // Submitting PATCHes only the edited field, not untouched auto_clear_enabled
  panel.forms[1].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.deepEqual(patchedBody, {overrides: {auto_compact_threshold_pct: 88}});
  // Submitting again with zero dirty fields skips PATCH (no-op)
  const patchCountBefore = panel.calls.filter(c => c.method === "PATCH").length;
  panel.forms[1].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.equal(panel.calls.filter(c => c.method === "PATCH").length, patchCountBefore); assert.match(panel.status(), /No profile changes to save/);
});

test("keeps Reset overrides enabled when GET /profile fails with 409 invalid_effective_policy", async () => {
  let resetDone = false;
  const panel = await openPanel((path, method, body) => {
    if (path.endsWith("/profile") && method === "GET") {
      if (!resetDone) throw new Error("HTTP 409 · invalid_effective_policy");
      return baseProfile("orbis:thr-drift");
    }
    if (path.endsWith("/profile") && method === "PATCH") { assert.deepEqual({...body}, {overrides: null}); resetDone = true; return baseProfile("orbis:thr-drift"); }
    if (path.endsWith("/health")) return baseHealth("orbis:thr-drift", {pct: 40});
    if (path.endsWith("/bookmark")) return baseBookmark("orbis:thr-drift", "sha-ok");
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-drift"});
  await assert.rejects(() => panel.refresh(), /409/);
  const resetBtn = panel.findAll(n => n.textContent === "Reset overrides")[0];
  const saveBtn = panel.findAll(n => n.textContent === "Save profile")[0];
  assert.equal(resetBtn.disabled, false, "Reset overrides must remain enabled for 409 recovery");
  assert.equal(saveBtn.disabled, true, "Save profile remains disabled while thread is unloaded");
  await resetBtn.click();
  await new Promise(r => setImmediate(r));
  assert.equal(resetDone, true);
  // 409 recovery where PATCH commits but subsequent health GET returns 503 must report committed reset
  let r503 = false, resetGate = null;
  const p503 = await openPanel(async (path, method) => {
    if (path.includes("thr-b/profile")) return baseProfile("orbis:thr-b");
    if (path.includes("thr-b/health")) return baseHealth("orbis:thr-b", {pct: 12});
    if (path.includes("thr-b/bookmark")) return baseBookmark("orbis:thr-b", "sha-b");
    if (path.endsWith("/profile") && method === "GET") { if (!r503) throw new Error("HTTP 409 · invalid_effective_policy"); return baseProfile("orbis:thr-drift"); }
    if (path.endsWith("/profile") && method === "PATCH") { if (resetGate) await resetGate; r503 = true; return baseProfile("orbis:thr-drift"); }
    if (path.endsWith("/health")) return {__status: 503, data: {error: "health down"}};
    return baseBookmark("orbis:thr-drift", "sha-ok");
  }, {activeThreadId: "orbis:thr-drift"});
  await assert.rejects(() => p503.refresh(), /409/); await p503.findAll(n => n.textContent === "Reset overrides")[0].click(); await new Promise(r => setImmediate(r));
  assert.match(p503.status(), /^Overrides reset for orbis:thr-drift \(reload failed:/);
  assert.equal(p503.findAll(n => n.textContent === "Save profile")[0].disabled, true);
  assert.equal(p503.findAll(n => n.textContent === "Reset overrides")[0].disabled, true);
  // Delayed 409-recovery Reset while switching active thread to thr-b switches panel to thr-b
  r503 = false; await assert.rejects(() => p503.refresh(), /409/);
  let releaseReset; resetGate = new Promise(r => { releaseReset = r; });
  const resetClick = p503.findAll(n => n.textContent === "Reset overrides")[0].click();
  await new Promise(r => setImmediate(r)); p503.window.__fwActiveChatThreadId = "orbis:thr-b"; releaseReset(); await resetClick; await new Promise(r => setImmediate(r));
  assert.equal(p503.findAll(n => n.name === "thread_key")[0].value, "orbis:thr-b");
  await p503.refresh(); assert.equal(p503.findAll(n => n.name === "thread_key")[0].value, "orbis:thr-b");
  assert.equal(saveBtn.disabled, false, "Panel recovers and re-enables controls after reset");
});

test("default lifecycle evaluator submits supported codex/gpt-6.3-astra payload", async () => {
  let evalPayload = null;
  const panel = await openPanel((path, method, body) => {
    if (path.endsWith("/profile")) return baseProfile("orbis:thr-eval");
    if (path.endsWith("/health")) return baseHealth("orbis:thr-eval", {pct: 55});
    if (path.endsWith("/bookmark")) return baseBookmark("orbis:thr-eval", "sha-eval");
    if (path.endsWith("/lifecycle/evaluate") && method === "POST") {
      evalPayload = {...body};
      return {
        decision: "keep", trigger_hit: false, next_armed: true, rearm_tokens: 130000,
        hard_clear_tokens: 180000, reason_codes: ["below_threshold"], cost_comparison: {},
      };
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-eval"});
  await panel.refresh();
  panel.forms[2].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(evalPayload?.provider, "codex");
  assert.equal(evalPayload?.model, "gpt-6.3-astra");
  const expectedBounds = {
    auto_compact_threshold_pct: ["50", "95"],
    auto_compact_threshold_tokens: ["4000", "2000000"],
    compact_rearm_pct: ["30", "94"],
    auto_clear_threshold_pct: ["25", "94"],
    auto_clear_threshold_tokens: ["4000", "2000000"],
  };
  for (const [name, pair] of Object.entries(expectedBounds)) {
    const inp = panel.findAll(n => n.type === "number" && n.name === name)[0];
    assert.deepEqual([inp?.min, inp?.max], pair, name);
  }
  const trigSel = panel.findAll(n => n.tag === "select" && n.name === "auto_clear_trigger")[0];
  const idleInp = panel.findAll(n => n.name === "auto_clear_idle_minutes")[0];
  assert.equal(idleInp.disabled, true);
  trigSel.value = "after_idle_minutes"; trigSel.listeners.change(); assert.equal(idleInp.disabled, false);
  idleInp.value = "0"; trigSel.value = "manual"; trigSel.listeners.change();
  assert.equal(idleInp.hidden, true); assert.equal(idleInp.disabled, true);
  // Editing keyInput without reloading must block evaluation against the stale thread
  evalPayload = null;
  panel.findAll(n => n.tag === "input" && n.value === "orbis:thr-eval")[0].value = "orbis:thr-other";
  panel.forms[2].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(evalPayload, null);
  assert.match(panel.status(), /Load a thread before modifying lifecycle state/);
});

test("preserves unsupported %3A T3 child key and disables mutations without falling back to main-console", async () => {
  const unsupported = "t3:thread:delegated-task:command%3A1";
  const panel = await openPanel((path) => {
    if (path.includes("thr-valid/profile")) return baseProfile("orbis:thr-valid");
    if (path.includes("thr-valid/health")) return baseHealth("orbis:thr-valid", {pct: 25});
    if (path.includes("thr-valid/bookmark")) return baseBookmark("orbis:thr-valid", "sha-v");
    throw new Error("Unexpected request: " + path);
  }, {activeThreadId: unsupported});
  const keyInput = panel.findAll(n => n.name === "thread_key")[0];
  assert.equal(keyInput.value, unsupported);
  const msg = await panel.refresh();
  assert.match(msg, /Unsupported thread key/);
  assert.equal(panel.calls.length, 0, "must not query orbis:main-console on unsupported active key");
  assert.equal(panel.findAll(n => n.textContent === "Save profile")[0].disabled, true);
  assert.equal(panel.findAll(n => n.textContent === "Save bookmark")[0].disabled, true);
  assert.equal(panel.findAll(n => n.textContent === "Clear native thread")[0].disabled, true);
  assert.equal(panel.findAll(n => n.textContent === "Restore bookmark")[0].disabled, true);
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(panel.status(), /Load a thread before modifying lifecycle state/);
  assert.equal(panel.calls.length, 0);
  // Explicitly loading a valid thread recovers controls
  keyInput.value = "orbis:thr-valid";
  panel.forms[0].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(panel.findAll(n => n.textContent === "Save profile")[0].disabled, false);
  // Cached panel reopened after switching active thread to unsupported %3A child must not query previous thread
  let mainCalls = 0;
  const cached = await openPanel((path) => {
    if (path.includes("main-console")) {
      mainCalls++;
      return {__status: 409, data: {error: {code: "invalid_effective_policy", message: "drift"}}};
    }
    throw new Error("Unexpected request: " + path);
  }, {activeThreadId: "orbis:main-console"});
  await assert.rejects(() => cached.refresh(), /409/);
  const resetBtn = cached.findAll(n => n.textContent === "Reset overrides")[0];
  assert.equal(resetBtn.disabled, false);
  const beforeSwitch = mainCalls;
  cached.window.__fwActiveChatThreadId = unsupported;
  const msg2 = await cached.refresh();
  assert.match(msg2, /Unsupported thread key/);
  assert.equal(mainCalls, beforeSwitch, "must not re-query main-console after switching to unsupported child");
  assert.equal(cached.findAll(n => n.name === "thread_key")[0].value, unsupported);
  assert.equal(resetBtn.disabled, true, "Reset overrides must be disabled after switching to unsupported child");

  // Delayed in-flight main-console load must not enable Reset overrides after switching to unsupported %3A child
  let releaseDelayed = null;
  const raced = await openPanel((path) => {
    if (path.includes("main-console/profile")) {
      return new Promise(r => { releaseDelayed = () => r({__status: 409, data: {error: {code: "invalid_effective_policy", message: "drift"}}}); });
    }
    if (path.includes("main-console/health")) return baseHealth("orbis:main-console", {pct: 20});
    if (path.includes("main-console/bookmark")) return baseBookmark("orbis:main-console", "sha-m");
    throw new Error("Unexpected request: " + path);
  }, {activeThreadId: "orbis:main-console"});
  const inflight = raced.refresh();
  await Promise.resolve();
  raced.window.__fwActiveChatThreadId = unsupported;
  releaseDelayed();
  const raceMsg = await inflight;
  assert.match(raceMsg, /Unsupported thread key/);
  assert.equal(raced.findAll(n => n.name === "thread_key")[0].value, unsupported);
  assert.equal(raced.findAll(n => n.textContent === "Reset overrides")[0].disabled, true);

  // Malformed POST/PATCH/GET envelopes must fail closed without mutating drafts or reporting success
  let clearRes = {schema_version: 1, thread: {id: "thr-wrong"}}, restoreRes = {}, patchRes = {}, clearGate = null, restoreGate = null, healthGate = null;
  let failReloadAfterClear = false, failHealth = false, evalRes = {}, saveBmRes = {}, getBmRes = null;
  const bmPanel = await openPanel(async (path, method) => {
    if (path.includes("thr-b/profile")) return baseProfile("orbis:thr-b");
    if (path.includes("thr-b/health")) return baseHealth("orbis:thr-b", {pct: 10});
    if (path.includes("thr-b/bookmark")) return baseBookmark("orbis:thr-b", "sha-b");
    if (path.endsWith("/profile") && method === "PATCH") return patchRes;
    if (path.endsWith("/profile")) return failReloadAfterClear ? {__status: 503, data: {error: "down"}} : baseProfile("orbis:thr-a");
    if (path.endsWith("/health")) { if (healthGate) await healthGate; return failHealth ? {__status: 503, data: {error: "health down"}} : baseHealth("orbis:thr-a", {pct: 30}); }
    if (path.endsWith("/bookmark") && method === "GET") return getBmRes || baseBookmark("orbis:thr-a", "sha-a");
    if (path.endsWith("/bookmark") && method === "POST") return saveBmRes;
    if (path.endsWith("/lifecycle/evaluate") && method === "POST") return evalRes;
    if (path.endsWith("/clear") && method === "POST") { if (clearGate) await clearGate; return clearRes; }
    if (path.endsWith("/restore") && method === "POST") { if (restoreGate) await restoreGate; return restoreRes; }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "orbis:thr-a"});
  const clearedHooks = []; bmPanel.window.__fwApplyClearedThread = (tid, res) => clearedHooks.push({tid, res});
  await bmPanel.refresh(); bmPanel.forms[2].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Invalid daemon evaluate response/);
  const compactInp = bmPanel.findAll(n => n.name === "auto_compact_threshold_pct")[0];
  compactInp.value = "81"; compactInp.listeners.input();
  bmPanel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Invalid daemon profile response/);
  assert.equal(compactInp.value, "81");
  const bmSummary = findAll(bmPanel.forms[3], n => n.tag === "textarea")[0];
  bmSummary.value = "Keep this bookmark draft"; bmSummary.listeners.input();
  saveBmRes = {thread_key: "orbis:thr-a", bookmark: baseBookmark("orbis:thr-a", "sha-a").bookmark};
  bmPanel.forms[3].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.equal(bmSummary.value, "Keep this bookmark draft"); assert.match(bmPanel.status(), /Invalid daemon bookmark response/);
  restoreRes = {thread_key: "orbis:thr-a", bookmark: baseBookmark("orbis:thr-a", "sha-a").bookmark, restore_prompt: "NO OUTER SHA"};
  bmPanel.forms[5].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Invalid daemon restore response/); assert.equal(bmPanel.findAll(n => n.textContent === "Copy restore prompt")[0].disabled, true);
  restoreRes = {...baseBookmark("orbis:thr-wrong", "sha-a"), restore_prompt: "WRONG THREAD PROMPT"};
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Invalid daemon restore response/); assert.equal(bmPanel.findAll(n => n.textContent === "Copy restore prompt")[0].disabled, true);
  // Explicit expected SHA precondition mismatch & contradictory nested bookmark identity must fail closed
  const restoreShaInp = findAll(bmPanel.forms[5], n => n.tag === "input")[0]; restoreShaInp.value = "sha-a";
  restoreRes = {...baseBookmark("orbis:thr-a", "sha-b"), restore_prompt: "MISMATCHED SHA PROMPT"};
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Invalid daemon restore response/); assert.equal(bmPanel.findAll(n => n.textContent === "Copy restore prompt")[0].disabled, true);
  // Malformed nested bookmark / restore envelopes must fail closed
  restoreRes = {...baseBookmark("orbis:thr-a", "sha-a"), bookmark: {...baseBookmark("orbis:thr-wrong", "sha-wrong").bookmark}, restore_prompt: "NESTED MISMATCH PROMPT"};
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Invalid daemon restore response/); assert.equal(bmPanel.findAll(n => n.textContent === "Copy restore prompt")[0].disabled, true);
  restoreRes = {...baseBookmark("orbis:thr-a", "sha-a"), bookmark: {summary: "missing nested"}, restore_prompt: "MISSING NESTED PROMPT"};
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Invalid daemon restore response/); assert.equal(bmPanel.findAll(n => n.textContent === "Copy restore prompt")[0].disabled, true);
  // Restore succeeds -> Copy enabled; then valid clear with failed reload must invalidate committed state
  restoreRes = {...baseBookmark("orbis:thr-a", "sha-a"), restore_prompt: "VALID RESTORE PROMPT"};
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  const copyBtn = bmPanel.findAll(n => n.textContent === "Copy restore prompt")[0], restoreBtn = findAll(bmPanel.forms[5], n => n.tag === "button")[0];
  assert.equal(copyBtn.disabled, false);

  // Wrong-thread clear fails; valid clear syncs native thread cache & invalidates committed bookmark/prompt even if reload fails
  const [lastMsgInp, handoffInp] = findAll(bmPanel.forms[4], n => n.tag === "input" || n.tag === "textarea");
  lastMsgInp.value = "m-7"; handoffInp.value = "Done"; bmPanel.forms[4].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Invalid daemon clear response/); assert.equal(copyBtn.disabled, false); assert.equal(clearedHooks.length, 0);
  const badClears = [{id: "thr-a"}, {id: "thr-a", messages: [{id: "h-1"}], clear_events: [{handoff_message_id: "  "}]},
    {id: "thr-a", messages: [{id: "h-1"}], clear_events: [{handoff_message_id: 123}]}, {id: "thr-a", messages: [{id: "h-1"}], clear_events: [{handoff_message_id: "h-miss"}]},
    {id: "thr-a", messages: [{id: "m-old"}, {id: "h-1"}], clear_events: [{handoff_message_id: "h-1"}]}];
  for (const bad of badClears) { clearRes = {schema_version: 1, thread: bad}; bmPanel.forms[4].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
    assert.match(bmPanel.status(), /Invalid daemon clear response/); assert.equal(handoffInp.value, "Done"); assert.equal(clearedHooks.length, 0); }
  clearRes = {schema_version: 1, thread: {id: "thr-a", messages: [{id: "h-1", role: "system", content: "Done"}], clear_events: [{handoff_message_id: "h-1"}]}};
  failReloadAfterClear = true; bmPanel.forms[4].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /^Cleared orbis:thr-a \(reload failed:/); assert.equal(clearedHooks.length, 1);
  assert.equal(clearedHooks[0].tid, "thr-a"); assert.equal(clearedHooks[0].res.thread.id, "thr-a"); assert.equal(copyBtn.disabled, true); assert.equal(restoreBtn.disabled, true);
  // Editing keyInput with trailing space must NOT re-enable restoreBtn while bookmarkStale is true
  const keyInp = bmPanel.findAll(n => n.name === "thread_key")[0];
  keyInp.value = "orbis:thr-a "; keyInp.listeners.input(); assert.equal(restoreBtn.disabled, true, "trailing space on thread_key must not re-enable cleared restoreBtn");
  keyInp.value = "orbis:thr-a"; keyInp.listeners.input(); assert.equal(restoreBtn.disabled, true);
  // Truncated GET /bookmark ({thread_key}) fails closed; explicit null bookmark keeps Restore disabled
  failReloadAfterClear = false; getBmRes = {thread_key: "orbis:thr-a"};
  await assert.rejects(() => bmPanel.refresh(), /Invalid daemon lifecycle response/); assert.equal(restoreBtn.disabled, true);
  getBmRes = {thread_key: "orbis:thr-a", bookmark: null, content_sha256: null}; await bmPanel.refresh();
  assert.equal(restoreBtn.disabled, true); bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Bookmark state cleared/); getBmRes = null; failReloadAfterClear = true;
  // Health 503 after committed bookmark/profile/restore mutations reports committed success with warning
  failHealth = true; saveBmRes = baseBookmark("orbis:thr-a", "sha-a2");
  bmPanel.forms[3].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /^Saved bookmark for orbis:thr-a \(health refresh failed:/);
  assert.equal(restoreBtn.disabled, false, "saving fresh bookmark clears bookmarkStale and re-enables restore");
  patchRes = baseProfile("orbis:thr-a");
  bmPanel.forms[1].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /^Saved profile for orbis:thr-a \(health refresh failed:/);
  restoreRes = {...baseBookmark("orbis:thr-a", "sha-a2"), restore_prompt: "RESTORED AFTER HEALTH 503"};
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /^Restored bookmark for orbis:thr-a \(health refresh failed:/);
  assert.equal(copyBtn.disabled, false); failHealth = false;
  compactInp.value = "81"; compactInp.listeners.input();
  bmSummary.value = "Keep this bookmark draft"; bmSummary.listeners.input();
  failReloadAfterClear = false; lastMsgInp.value = "m-8"; handoffInp.value = "Done 2";
  bmPanel.window.__fwApplyClearedThread = () => { throw new Error("hook boom"); };
  bmPanel.forms[4].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  bmPanel.window.__fwApplyClearedThread = null; assert.equal(bmPanel.status(), "Cleared orbis:thr-a"); assert.equal(copyBtn.disabled, true);
  assert.equal(bmPanel.findAll(n => n.name === "thread_key")[0].value, "orbis:thr-a"); assert.equal(compactInp.value, "81"); assert.equal(bmSummary.value, "Keep this bookmark draft");
  assert.equal(lastMsgInp.value, ""); assert.equal(handoffInp.value, "");
  let releaseRestore; restoreGate = new Promise(r => { releaseRestore = r; });
  restoreRes = {...baseBookmark("orbis:thr-a", "sha-a"), restore_prompt: "STALE THREAD-A PROMPT"};
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  bmPanel.window.__fwActiveChatThreadId = "orbis:thr-b"; releaseRestore(); restoreGate = null; await new Promise(r => setImmediate(r));
  assert.equal(bmPanel.findAll(n => n.name === "thread_key")[0].value, "orbis:thr-b"); assert.equal(copyBtn.disabled, true);
  assert.doesNotMatch(bmPanel.findAll(n => n.tag === "pre").map(n => n.textContent).join("\n"), /STALE THREAD-A PROMPT/);
  bmPanel.window.__fwActiveChatThreadId = "orbis:thr-a"; await bmPanel.refresh();
  let releaseHealth; healthGate = new Promise(r => { releaseHealth = r; });
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  bmPanel.window.__fwActiveChatThreadId = "orbis:thr-b"; releaseHealth(); healthGate = null; await new Promise(r => setImmediate(r));
  assert.equal(bmPanel.findAll(n => n.name === "thread_key")[0].value, "orbis:thr-b"); assert.equal(copyBtn.disabled, true);
  bmPanel.window.__fwActiveChatThreadId = "orbis:thr-a"; await bmPanel.refresh();
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r)); assert.equal(copyBtn.disabled, false);
  // Editing keyInput to B without loading clears prompt and blocks Copy; switching active thread before Restore blocks Restore
  keyInp.value = "orbis:thr-b"; keyInp.listeners.input(); assert.equal(copyBtn.disabled, true);
  await copyBtn.click(); await new Promise(r => setImmediate(r)); assert.match(bmPanel.status(), /Active thread changed/);
  keyInp.value = "orbis:thr-a"; keyInp.listeners.input(); bmPanel.window.__fwActiveChatThreadId = "orbis:thr-b";
  keyInp.value = "orbis:thr-a "; keyInp.listeners.input(); keyInp.value = "orbis:thr-a"; keyInp.listeners.input(); assert.equal(restoreBtn.disabled, true);
  bmPanel.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(bmPanel.status(), /Load a thread before modifying/); assert.equal(copyBtn.disabled, true);
  bmPanel.window.__fwActiveChatThreadId = "orbis:thr-a"; await bmPanel.refresh();
  // Native load auto-populates clearLastMsg; manual bookmark save with stale profile SHA stays valid; torn/503/removal/404/profile drift invalidates
  let hSha = "sha-a", bmSha = "sha-a", pSha = "sha-a", failR31Reload = false, failR31Bm = false, failR31Health = false, r31RestoreSha = "sha-a", r31Restore404 = false;
  const r31 = await openPanel((p, m) => p === "/v1/threads/thr-a" ? {thread: {id: "thr-a", messages: [{id: "m-1"}, {id: "m-42"}]}}
    : p.endsWith("/profile") ? (m === "PATCH" ? {...baseProfile("orbis:thr-a"), runtime: pSha ? {last_bookmark_sha: pSha} : {}}
      : (failR31Reload ? {__status: 503, data: {error: {message: "down"}}} : {...baseProfile("orbis:thr-a"), runtime: pSha ? {last_bookmark_sha: pSha} : {}}))
    : p.endsWith("/health") ? (failR31Health ? {__status: 503, data: {error: {message: "health down"}}}
      : {...baseHealth("orbis:thr-a"), runtime: {...baseHealth("orbis:thr-a").runtime, ...(hSha ? {last_bookmark_sha: hSha} : {})}})
    : p.endsWith("/bookmark") ? (m === "POST" ? (hSha = "sha-saved", baseBookmark("orbis:thr-a", "sha-saved")) : failR31Bm ? {__status: 503, data: {error: {message: "bm down"}}}
      : (bmSha === null ? {thread_key: "orbis:thr-a", bookmark: null, content_sha256: null} : baseBookmark("orbis:thr-a", bmSha)))
    : m === "POST" && p.endsWith("/restore") ? (r31Restore404 ? {__status: 404, data: {error: {message: "not_found"}}}
      : {...baseBookmark("orbis:thr-a", r31RestoreSha), restore_prompt: "PROMPT " + r31RestoreSha}) : {}, {activeThreadId: "orbis:thr-a"});
  const r31Copy = r31.findAll(n => n.textContent === "Copy restore prompt")[0], r31Rest = findAll(r31.forms[5], n => n.tag === "button")[0], r31Sha = findAll(r31.forms[5], n => n.tag === "input")[0];
  await r31.refresh(); assert.equal(findAll(r31.forms[4], n => n.tag === "input")[0].value, "m-42");
  findAll(r31.forms[3], n => n.tag === "textarea")[0].value = "Manual save B"; r31.forms[3].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.equal(r31Rest.disabled, false); assert.equal(r31Sha.value, "sha-saved");
  hSha = "sha-2"; r31RestoreSha = "sha-2"; r31Sha.value = ""; r31.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.equal(r31Rest.disabled, false); assert.equal(r31Copy.disabled, false);
  pSha = "sha-2"; bmSha = "sha-2"; hSha = "sha-torn"; await r31.refresh(); assert.equal(r31Rest.disabled, true); assert.equal(r31Copy.disabled, true);
  assert.doesNotMatch(r31.findAll(n => n.tag === "p").map(n => n.textContent).join("\n"), /Restored\/current/);
  bmSha = pSha = r31RestoreSha = "sha-torn"; await r31.refresh(); r31.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.equal(r31Copy.disabled, false); hSha = "sha-503"; failR31Bm = true;
  await assert.rejects(() => r31.refresh(), /bm down/); assert.equal(r31Copy.disabled, true); assert.equal(r31Rest.disabled, true);
  failR31Bm = false; bmSha = hSha = pSha = r31RestoreSha = "sha-503"; await r31.refresh(); r31.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.equal(r31Copy.disabled, false); hSha = pSha = ""; failR31Bm = true;
  await assert.rejects(() => r31.refresh(), /bm down/); assert.equal(r31Copy.disabled, true); assert.equal(r31Rest.disabled, true);
  failR31Bm = false; bmSha = hSha = pSha = r31RestoreSha = "sha-503"; await r31.refresh(); hSha = ""; failR31Reload = true;
  r31.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(r31.status(), /Bookmark changed during restore/); assert.equal(r31Copy.disabled, true); assert.equal(r31Rest.disabled, true);
  failR31Reload = false; hSha = pSha = "sha-503"; await r31.refresh(); r31Restore404 = true;
  r31.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(r31.status(), /HTTP 404/); assert.equal(r31Copy.disabled, true); assert.equal(r31Rest.disabled, true); r31Restore404 = false;
  await r31.refresh(); r31.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.equal(r31Copy.disabled, false); failR31Health = true; bmSha = "sha-non-null-drift"; await assert.rejects(() => r31.refresh(), /health down/); assert.equal(r31Copy.disabled, true);
  failR31Health = false; bmSha = hSha = pSha = r31RestoreSha = "sha-503"; await r31.refresh(); r31.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  failR31Health = true; bmSha = null; await assert.rejects(() => r31.refresh(), /health down/); assert.equal(r31Copy.disabled, true); assert.equal(r31Rest.disabled, true);
  failR31Health = false; bmSha = "sha-503"; await r31.refresh(); hSha = bmSha = pSha = "sha-newer"; r31RestoreSha = "sha-503"; failR31Reload = true;
  r31.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.match(r31.status(), /Bookmark changed during restore.*reload failed/); assert.equal(r31Copy.disabled, true); assert.equal(r31Rest.disabled, true);
  failR31Reload = false; r31RestoreSha = "sha-newer"; await r31.refresh(); assert.equal(r31Sha.value, "sha-newer");
  r31.forms[5].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r)); assert.equal(r31Copy.disabled, false);
  pSha = "sha-ext"; failR31Health = true; const r31Num = findAll(r31.forms[1], n => n.name === "auto_compact_threshold_pct")[0];
  r31Num.value = "75"; r31Num.listeners.input(); r31.forms[1].listeners.submit({preventDefault() {}}); await new Promise(r => setImmediate(r));
  assert.equal(r31Copy.disabled, true); assert.equal(r31Rest.disabled, true);
  let releaseClear; clearGate = new Promise(r => { releaseClear = r; }); lastMsgInp.value = "m-9"; handoffInp.value = "Done 3"; bmPanel.forms[4].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r)); bmPanel.window.__fwActiveChatThreadId = "orbis:thr-b"; releaseClear(); clearGate = null; await new Promise(r => setImmediate(r));
  assert.equal(bmPanel.findAll(n => n.name === "thread_key")[0].value, "orbis:thr-b"); await bmPanel.refresh(); assert.equal(bmPanel.findAll(n => n.name === "thread_key")[0].value, "orbis:thr-b");
  const c409 = {__status: 409, data: {error: {code: "invalid_effective_policy", message: "bad"}}}, c503 = {__status: 503, data: {error: "down"}};
  let relReset, reset409 = true, prof503 = false, h503 = false, ev409 = false, resetLoads = 0;
  const pSeq = await openPanel(async (p, m) => {
    if (m === "PATCH") { if (relReset !== null) await new Promise(r => { relReset = r; }); reset409 = prof503 = false; return baseProfile("orbis:thr-seq"); }
    if (p.endsWith("/evaluate")) return ev409 ? c409 : {decision: "allow", trigger_hit: false, next_armed: false, rearm_tokens: 1, hard_clear_tokens: 2, reason_codes: []};
    if (p.endsWith("/bookmark") && m === "POST") return baseBookmark("orbis:thr-seq", "sha-s2");
    resetLoads++; return p.endsWith("/profile") ? (prof503 ? c503 : reset409 ? c409 : baseProfile("orbis:thr-seq"))
      : p.endsWith("/health") ? (h503 ? c503 : ev409 || (prof503 && reset409) ? c409 : baseHealth("orbis:thr-seq", {pct: 10})) : baseBookmark("orbis:thr-seq", "sha-s");
  }, {activeThreadId: "orbis:thr-seq"}); await assert.rejects(() => pSeq.refresh(), /HTTP 409/);
  const byTxt = t => pSeq.findAll(n => n.textContent.includes(t))[0], seqSave = byTxt("Save profile"), seqReset = byTxt("Reset overrides"), seqErr = byTxt("Policy conflict");
  const seqEval = byTxt("Evaluate lifecycle"), evIn = findAll(pSeq.forms[2], n => n.tag === "input")[0], sub = f => f.listeners.submit({preventDefault() {}});
  seqReset.click(); await new Promise(r => setImmediate(r)); reset409 = false; await pSeq.refresh(); const seqSum = findAll(pSeq.forms[3], n => n.tag === "textarea")[0], loadsBefore = resetLoads;
  seqSum.value = "Keep draft"; seqSum.listeners.input(); relReset(); relReset = null; await new Promise(r => setImmediate(r)); assert.equal(seqSum.value, "Keep draft");
  assert.equal(resetLoads, loadsBefore); reset409 = true; await assert.rejects(() => pSeq.refresh(), /HTTP 409/); await assert.rejects(() => pSeq.refresh(), /HTTP 409/);
  assert.equal(seqSum.value, "Keep draft"); reset409 = false; await pSeq.refresh(); assert.equal(seqSum.value, "Keep draft"); assert.equal(seqSave.disabled, false); assert.equal(seqErr.hidden, true);
  prof503 = reset409 = true; await assert.rejects(() => pSeq.refresh(), /HTTP 409/); assert.equal(seqSave.disabled, true); assert.equal(seqErr.hidden, false);
  h503 = true; seqReset.click(); await new Promise(r => setTimeout(r, 0)); assert.equal(seqSave.disabled, true); assert.equal(seqReset.disabled, true);
  h503 = false; await pSeq.refresh(); assert.equal(seqSum.value, "Keep draft"); assert.equal(seqSave.disabled, false); assert.equal(seqErr.hidden, true);
  ev409 = true; sub(pSeq.forms[2]); await new Promise(r => setImmediate(r)); assert.deepEqual([seqSave.disabled, seqReset.disabled, seqEval.disabled, evIn.disabled], [true, false, true, true]);
  ev409 = false; await pSeq.refresh(); assert.deepEqual([seqEval.disabled, evIn.disabled], [false, false]); seqSum.value = "Bm"; seqSum.listeners.input(); ev409 = true; sub(pSeq.forms[3]);
  await new Promise(r => setImmediate(r)); assert.deepEqual([seqSave.disabled, seqReset.disabled, seqErr.hidden, seqEval.disabled, evIn.disabled], [true, false, false, true, true]);
  bmPanel.window.__fwActiveChatThreadId = "orbis:thr-c"; bmPanel.findAll(n => n.name === "thread_key")[0].value = "orbis:thr-b"; bmPanel.forms[0].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r)); await bmPanel.refresh(); assert.equal(bmPanel.findAll(n => n.name === "thread_key")[0].value, "orbis:thr-b");
  const mis = await openPanel(p => p.endsWith("/profile") ? baseProfile("orbis:thr-a")
    : p.endsWith("/health") ? baseHealth("orbis:thr-a", {pct: 15}) : baseBookmark("orbis:thr-a", "sha-a"), {activeThreadId: "orbis:thr-b"});
  await assert.rejects(() => mis.refresh(), /Invalid daemon lifecycle response/); assert.equal(mis.findAll(n => n.textContent === "Save profile")[0].disabled, true);
  await assert.rejects(() => openPanel(() => [], {activeThreadId: "orbis:thr-b"}).then(p => p.refresh()), /Invalid daemon response/);
});
