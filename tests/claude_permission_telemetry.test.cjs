const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

const PERM_MODES = ["default", "acceptEdits", "dontAsk", "bypassPermissions"];
const PERM_KEY = "fw_orch_claude_permission_mode_v1";
const J = (v) => JSON.parse(JSON.stringify(v));

function permContext(store) {
  const selects = [0, 1].map(() => {
    const hint = { textContent: "" };
    const select = { value: "", listeners: {}, hint,
      parentElement: { querySelector: (q) => (q === "[data-claude-perm-hint]" ? hint : null) },
      addEventListener(name, fn) { this.listeners[name] = fn; } };
    return select;
  });
  const ctx = vm.createContext({
    window: {},
    document: { readyState: "complete", addEventListener() {}, querySelectorAll: () => selects },
    localStorage: { getItem: (k) => (k in store ? store[k] : null), setItem: (k, v) => { store[k] = String(v); } }
  });
  vm.runInContext(section("// --- Claude permission mode (composer) ---", "// --- end Claude permission mode ---"), ctx);
  return { ctx, selects, api: ctx.window.fwClaudePermissionMode };
}

test("composer Claude permission mode persists in localStorage and is sent only when chosen", () => {
  const store = {};
  const { selects, api } = permContext(store);
  // Never chosen: nothing is sent (daemon default / safe CLI default applies), UI shows Default.
  assert.deepEqual(J(api.promptFields()), {});
  assert.equal(selects[0].value, "default");
  assert.match(selects[0].hint.textContent, /With neither set, every tool runs without asking/);

  selects[0].value = "dontAsk";
  selects[0].listeners.change();
  assert.equal(store[PERM_KEY], "dontAsk");
  assert.deepEqual(J(api.promptFields()), { permission_mode: "dontAsk" });
  // Both composer menus stay in sync and show the plain-language hint.
  assert.equal(selects[1].value, "dontAsk");
  assert.match(selects[1].hint.textContent, /Never prompts/);

  // Unknown values are rejected and never persisted or sent.
  assert.equal(api.set("--dangerously-skip-permissions"), false);
  assert.equal(api.set("plan"), false);
  assert.equal(store[PERM_KEY], "dontAsk");

  // Default never sends the field, so a newer page stays compatible with an older daemon.
  assert.equal(api.set("default"), true);
  assert.equal(store[PERM_KEY], "default");
  assert.deepEqual(J(api.promptFields()), {});

  // Reload restores the saved choice; a tampered stored value fails closed to unset.
  assert.equal(api.set("bypassPermissions"), true);
  const reloaded = permContext(store);
  assert.equal(reloaded.selects[0].value, "bypassPermissions");
  assert.deepEqual(J(reloaded.api.promptFields()), { permission_mode: "bypassPermissions" });
  store[PERM_KEY] = "bogus";
  assert.deepEqual(J(permContext(store).api.promptFields()), {});
});

test("composer settings expose exactly the allow-listed modes and the prompt body sends them", () => {
  const menus = html.match(/<select class="tool-select" data-claude-perm[\s\S]*?<\/select>/g) || [];
  assert.equal(menus.length, 2, "orch + overview composer tools menus");
  for (const menu of menus) {
    const values = [...menu.matchAll(/<option value="([^"]*)"/g)].map((m) => m[1]);
    assert.deepEqual(values, PERM_MODES);
    assert.match(menu, /Accept Edits/);
    assert.match(menu, /Don't Ask/);
    assert.match(menu, /Bypass Permissions/);
  }
  assert.match(html, /<span class="fw-perm-label">Permission Mode<\/span>/);
  const body = section("let promptBody = JSON.stringify({", "const postBody = (body)");
  const { api } = permContext({ [PERM_KEY]: "acceptEdits" });
  function send(payload, recoverReply = true) {
    const promptPayload = { provider: "claude", log_in_thread: true, ...payload };
    return JSON.parse(vm.runInNewContext(body + "\npromptBody", {
      window: { fwClaudePermissionMode: api },
      promptPayload,
      liveTurn: { recoverReply, threadId: "thread", promptId: "prompt" },
      replyThreadId: "thread",
      activePromptId: "prompt"
    }));
  }
  assert.deepEqual(send({}), {
    provider: "claude", log_in_thread: true, async: true, permission_mode: "acceptEdits"
  });
  assert.deepEqual(send({}, false), {
    provider: "claude", log_in_thread: true, permission_mode: "acceptEdits"
  });
  assert.equal(send({ provider: "codex" }).permission_mode, undefined);
  for (const flag of ["ad_hoc", "save_to_backlog"]) {
    const serialized = send({ [flag]: true });
    assert.equal(serialized.permission_mode, undefined);
    assert.equal(serialized.async, undefined);
  }
});

function routeContext() {
  const els = {
    orchTargetLabel: { textContent: "Auto" }, orchTargetEffort: { textContent: "Auto" },
    orchDelegate: { textContent: "Auto-Delegate: Smart" }
  };
  const ctx = vm.createContext({
    window: {}, localStorage: { getItem: () => null },
    document: { getElementById: (id) => els[id] || null }
  });
  vm.runInContext(
    section("// --- Resolved route label (Thinking & Telemetry) ---", "// --- end Resolved route label ---") +
    section("function getLiveRoutingTelemetry(", "    // Every chat thread owns at most one live turn"), ctx);
  return ctx;
}

test("Thinking & Telemetry shows the executed provider/model instead of the pre-route guess", () => {
  const ctx = routeContext();
  // Before the daemon resolves a route, Auto stays pending.
  assert.match(ctx.getLiveRoutingTelemetry().modelChip, /^Auto · awaiting decision$/);

  // `Session · <model>` status event from the stream resolves the executed route.
  const route = ctx.fwRouteFromTraceEvent({ kind: "status", title: "Session · claude-sonnet-5-5", detail: "claude-sonnet-5-5" });
  assert.deepEqual({ ...route }, { provider: "", model: "claude-sonnet-5-5" });
  vm.runInContext("fwResolvedRoute = " + JSON.stringify(route), ctx);
  assert.equal(ctx.getLiveRoutingTelemetry().modelChip, "Auto → Claude · claude-sonnet-5-5");

  // Final response metadata carries the explicit provider.
  assert.equal(ctx.fwResolvedRouteLabel("claude", "claude-sonnet-5-5", true), "Auto → Claude · claude-sonnet-5-5");
  assert.equal(ctx.fwResolvedRouteLabel("codex", "gpt-6-luna", false), "Codex · gpt-6-luna");
  assert.equal(ctx.fwResolvedRouteLabel("", "", true), "");

  // The saved footer lines drop the stale guess.
  const lines = ctx.fwApplyRouteToTelemetryLines(
    ["Provider / Model: Auto → Gemini (pace-aware)", "Route: Smart · Scope: Ad-Hoc · Pace-aware", "Model: Auto → Gemini (pace-aware)"],
    "Auto → Claude · claude-sonnet-5-5");
  assert.deepEqual([...lines], [
    "Provider / Model: Auto → Claude · claude-sonnet-5-5",
    "Route: Smart · Scope: Ad-Hoc · Pace-aware",
    "Provider / Model: Auto → Claude · claude-sonnet-5-5"]);
  assert.deepEqual([...ctx.fwApplyRouteToTelemetryLines(["Model: x"], "")], ["Model: x"]);

  // Unrelated status events never change the route.
  assert.equal(ctx.fwRouteFromTraceEvent({ kind: "status", title: "System · init", detail: "" }), null);
  assert.equal(ctx.fwRouteFromTraceEvent({ kind: "delta", title: "Output", detail: "hi" }), null);
});

test("live trace ingestion and the finished reply footer both apply the executed route", () => {
  const ingest = section("function ingestTraceEvent(raw) {", "function acceptTrace(item, seq)");
  assert.match(ingest, /fwRouteFromTraceEvent\(/);
  assert.match(ingest, /if \(turn\.key === fwViewedTurnKey\(\)\) fwResolvedRoute = turn\.route;/);
  const footer = section("function createReplyActivityDetails(snap, meta) {", "const extraThink");
  assert.match(footer, /fwApplyRouteToTelemetryLines\(/);
  assert.match(footer, /meta\.provider \|\| meta\.model/);
  // A background turn must not clear the route displayed for the selected chat.
  assert.match(html, /if \(turn\.wrap\) return;\s*fwSetStoreOwner\(turn\);\s*if \(key === fwViewedTurnKey\(\)\) \{\s*fwResolvedRoute = null;/);
});

function fakeResponse(status, body) {
  return { status, ok: status >= 200 && status < 300,
    clone() { return this; }, json: async () => body };
}

test("an older daemon's 400 invalid_request retries once without permission_mode and shows a hint", async () => {
  const store = {};
  const { selects, api } = permContext(store);
  api.set("acceptEdits");
  const body = JSON.stringify({ prompt: "hi", ...api.promptFields(), mode: "default" });
  assert.match(body, /"permission_mode":"acceptEdits"/);

  const sent = [];
  const hints = [];
  const post = async (b) => {
    sent.push(b);
    return "permission_mode" in JSON.parse(b)
      ? fakeResponse(400, { ok: false, error: { code: "invalid_request" } })
      : fakeResponse(200, { ok: true });
  };
  const resp = await api.postWithFallback(post, body, (h) => hints.push(h));
  assert.equal(resp.status, 200);
  assert.equal(sent.length, 2);
  assert.ok(!("permission_mode" in JSON.parse(sent[1])));
  assert.deepEqual(JSON.parse(sent[1]), { prompt: "hi", mode: "default" });
  assert.deepEqual(hints, ["Daemon doesn't support Claude permission modes yet"]);
  assert.equal(selects[0].hint.textContent, "Daemon doesn't support Claude permission modes yet");
  // Later prompts in the session stop sending the unsupported field.
  assert.deepEqual(J(api.promptFields()), {});
  assert.equal(api.isUnsupported(), true);
  // The saved choice is untouched.
  assert.equal(store[PERM_KEY], "acceptEdits");
});

test("permission_mode fallback never retries unrelated failures or bodies without the field", async () => {
  const { api } = permContext({});
  const withMode = JSON.stringify({ prompt: "hi", permission_mode: "dontAsk" });
  for (const [status, error] of [[400, { code: "invalid_permission_mode" }], [403, { code: "runtime_mode_ceiling" }],
    [503, { code: "managed_policy_unavailable" }], [400, "invalid_request-ish"]]) {
    let calls = 0;
    const resp = await api.postWithFallback(async () => { calls++; return fakeResponse(status, { ok: false, error }); }, withMode);
    assert.equal(resp.status, status);
    assert.equal(calls, 1, `${status} ${JSON.stringify(error)}`);
  }
  let calls = 0;
  const resp = await api.postWithFallback(async () => { calls++; return fakeResponse(400, { error: { code: "invalid_request" } }); },
    JSON.stringify({ prompt: "hi" }));
  assert.equal(resp.status, 400);
  assert.equal(calls, 1);
  assert.equal(api.isUnsupported(), false);
  assert.match(html, /postWithFallback\(postBody, promptBody/);
});

test("permission_mode is Claude-only: ad-hoc, backlog and non-Claude sends omit a saved mode", () => {
  const { api } = permContext({ [PERM_KEY]: "acceptEdits" });
  const sent = { permission_mode: "acceptEdits" };
  assert.deepEqual(J(api.promptFields({ provider: "claude" })), sent);
  assert.deepEqual(J(api.promptFields({ provider: "auto" })), sent);
  assert.deepEqual(J(api.promptFields({ provider: "Claude", adHoc: false, backlog: false })), sent);
  assert.deepEqual(J(api.promptFields()), sent, "unspecified provider keeps the legacy behaviour");
  assert.deepEqual(J(api.promptFields({ provider: "claude", adHoc: true })), {});
  assert.deepEqual(J(api.promptFields({ provider: "auto", adHoc: true })), {});
  assert.deepEqual(J(api.promptFields({ provider: "claude", backlog: true })), {});
  for (const provider of ["codex", "gemini", "qwen4", "colab", "ollama"]) {
    assert.deepEqual(J(api.promptFields({ provider })), {}, provider);
  }
  // The send site derives these flags from the final payload.
  assert.match(html, /adHoc: promptPayload\.ad_hoc === true/);
});

test("a pinned project and its sent target override the Auto picker per turn", () => {
  const ctx = routeContext();
  const target = { provider: "codex", model: "gpt-6.3-astra" };
  ctx.window.FW_PROJECTS_API = { forThread: () => ({ target }) };
  const turn = { threadId: "pinned" };
  assert.equal(ctx.getLiveRoutingTelemetry(turn).modelChip, "Codex · gpt-6.3-astra");
  vm.runInContext('fwResolvedRoute = { provider:"codex", model:"gpt-6.3-astra" }', ctx);
  turn.sentTarget = { ...target };
  target.provider = "Auto";
  assert.equal(ctx.getLiveRoutingTelemetry(turn).modelChip, "Codex · gpt-6.3-astra");
  assert.equal(ctx.getLiveRoutingTelemetry(turn).isAuto, false);
  assert.equal(ctx.getLiveRoutingTelemetry({ sentTarget: { provider:"auto" } }).isAuto, true);
});
