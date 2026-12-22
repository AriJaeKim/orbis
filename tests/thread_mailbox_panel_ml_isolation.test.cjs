"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const {openMailbox, profRes, mlMsgPage} = require("./thread_mailbox_panel_fixture.cjs");

test("honors claude_ml_context_isolation toggle from /v1/toggles and fails closed when missing or malformed", async () => {
  let togglesRes = {schema_version: 1, toggles: {safety_guardrails: {claude_ml_context_isolation: false}}};
  let truncated = false;
  const sent = [];
  const panel = await openMailbox((path, method, body) => {
    if (path === "/v1/toggles") {
      if (togglesRes instanceof Error) throw togglesRes;
      return togglesRes;
    }
    if (path.startsWith("/v1/threads?view=summary")) {
      return {schema_version: 1, has_more: truncated, threads: [
        {id: "codex-main", title: "Codex", provider: "codex", model: "gpt-6.3-astra"},
        {id: "opus-review", title: "Opus", provider: "claude", model: "claude-opus-5-5"},
      ]};
    }
    if (path === "/v1/integrations/t3/threads") return {threads: [], next_offset: null};
    if (path === "/v1/delegates") return {delegates: [{id: "del-1", provider: "anthropic", model: "claude-sonnet-5-5"}]};
    if (path.endsWith("/profile")) return profRes(path);
    if (path.startsWith("/v1/messages?")) return mlMsgPage("m-tog", "orbis:opus-review", "Toggle ML Secret");
    if (path === "/v1/messages" && method === "POST") {
      sent.push({to: body.to, ml_tainted: body.ml_tainted});
      return {schema_version: 1, message: {id: "m-sent-" + sent.length, to: body.to, state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "opus-review"});

  // 1. Toggle OFF (false): Claude view renders ML payload, Claude option enabled, send succeeds with ml_tainted preserved.
  await panel.refresh();
  assert.match(panel.findAll(() => true).map(n => n.textContent).join("\n"), /Toggle ML Secret/);
  const select = panel.findAll(n => n.name === "recipient_select")[0];
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  mlToggle.checked = true;
  mlToggle.listeners.change();
  const claudeOpts = select.children.filter(o => o.dataset?.claudeBound === "true");
  assert.equal(claudeOpts.length, 2);
  assert.ok(claudeOpts.every(o => o.disabled === false));

  truncated = true;
  await panel.refresh();
  panel.findAll(n => n.name === "custom_to")[0].value = "opus-review";
  panel.findAll(n => n.name === "subject")[0].value = "ML note";
  panel.findAll(n => n.name === "body")[0].value = "Weights";
  mlToggle.checked = true;
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.deepEqual(sent, [{to: "opus-review", ml_tainted: true}]);

  // 2. Toggle ON (true), missing field, non-boolean, and HTTP 503 all fail closed.
  truncated = false;
  for (const bad of [
    {schema_version: 1, toggles: {safety_guardrails: {claude_ml_context_isolation: true}}},
    {schema_version: 1, toggles: {safety_guardrails: {}}},
    {schema_version: 1, toggles: {safety_guardrails: {claude_ml_context_isolation: "false"}}},
    new Error("HTTP 503 · store_unavailable"),
  ]) {
    togglesRes = bad;
    await panel.refresh();
    const text = panel.findAll(() => true).map(n => n.textContent).join("\n");
    assert.doesNotMatch(text, /Toggle ML Secret/);
    assert.match(text, /ML-tainted payload withheld/);
    const opts = panel.findAll(n => n.name === "recipient_select")[0].children.filter(o => o.dataset?.claudeBound === "true");
    assert.ok(opts.every(o => o.disabled === true));
    panel.findAll(n => n.name === "custom_to")[0].value = "orbis:opus-review";
    panel.findAll(n => n.name === "subject")[0].value = "ML note";
    panel.findAll(n => n.name === "body")[0].value = "Weights";
    panel.forms[1].listeners.submit({preventDefault() {}});
    await new Promise(r => setImmediate(r));
    assert.match(panel.status(), /Claude-bound recipient is disabled/);
  }
  assert.equal(sent.length, 1);
});

test("in-place fw:active-thread-changed restores fail-closed mlIsolationEnabled and recipient restrictions", async () => {
  const sent = [];
  const panel = await openMailbox((path, method, body) => {
    if (path === "/v1/toggles") {
      return {schema_version: 1, toggles: {safety_guardrails: {claude_ml_context_isolation: false}}};
    }
    if (path.startsWith("/v1/threads?view=summary")) {
      return {schema_version: 1, has_more: false, threads: [
        {id: "codex-main", title: "Codex", provider: "codex", model: "gpt-6.3-astra"},
        {id: "opus-review", title: "Opus", provider: "claude", model: "claude-opus-5-5"},
      ]};
    }
    if (path === "/v1/integrations/t3/threads") return {threads: [], next_offset: null};
    if (path === "/v1/delegates") return {delegates: [{id: "del-1", provider: "anthropic", model: "claude-sonnet-5-5"}]};
    if (path.endsWith("/profile")) return profRes(path);
    if (path.startsWith("/v1/messages?")) return mlMsgPage("m-inplace", "orbis:opus-review", "In-place ML Secret");
    if (path === "/v1/messages" && method === "POST") {
      sent.push({to: body.to, ml_tainted: body.ml_tainted});
      return {schema_version: 1, message: {id: "m-sent-" + sent.length, to: body.to, state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "opus-review"});

  await panel.refresh();
  const select = panel.findAll(n => n.name === "recipient_select")[0];
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  mlToggle.checked = true;
  mlToggle.listeners.change();
  select.value = "orbis:opus-review";
  assert.match(panel.findAll(() => true).map(n => n.textContent).join("\n"), /In-place ML Secret/);
  assert.ok(select.children.filter(o => o.dataset?.claudeBound === "true").every(o => o.disabled === false));

  // Emit in-place fw:active-thread-changed (same active thread ID, e.g. provider/model rebind).
  panel.emit("fw:active-thread-changed", {detail: {threadKey: "opus-review"}});

  // Immediately restores fail-closed mlIsolationEnabled=true: withholds ML payload, disables/clears Claude recipients, and blocks send.
  const textAfter = panel.findAll(() => true).map(n => n.textContent).join("\n");
  assert.doesNotMatch(textAfter, /In-place ML Secret/);
  assert.match(textAfter, /ML-tainted payload withheld/);
  const claudeOptsAfter = select.children.filter(o => o.dataset?.claudeBound === "true");
  assert.equal(claudeOptsAfter.length, 2);
  assert.ok(claudeOptsAfter.every(o => o.disabled === true));
  assert.equal(select.value, "");

  panel.findAll(n => n.name === "custom_to")[0].value = "orbis:opus-review";
  panel.findAll(n => n.name === "subject")[0].value = "ML note";
  panel.findAll(n => n.name === "body")[0].value = "Weights";
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(panel.status(), /Claude-bound recipient is disabled/);
  assert.equal(sent.length, 0);
});

test("switching to a different active thread ID restores fail-closed recipient restrictions immediately", async () => {
  const sent = [];
  const panel = await openMailbox((path, method, body) => {
    if (path === "/v1/toggles") {
      return {schema_version: 1, toggles: {safety_guardrails: {claude_ml_context_isolation: false}}};
    }
    if (path.startsWith("/v1/threads?view=summary")) {
      return {schema_version: 1, has_more: false, threads: [
        {id: "codex-main", title: "Codex", provider: "codex", model: "gpt-6.3-astra"},
        {id: "opus-review", title: "Opus", provider: "claude", model: "claude-opus-5-5"},
      ]};
    }
    if (path === "/v1/integrations/t3/threads") return {threads: [], next_offset: null};
    if (path === "/v1/delegates") return {delegates: [{id: "del-1", provider: "anthropic", model: "claude-sonnet-5-5"}]};
    if (path.endsWith("/profile")) return profRes(path);
    if (path.startsWith("/v1/messages?")) return mlMsgPage("m-switch", "orbis:codex-main", "Switch ML Secret");
    if (path === "/v1/messages" && method === "POST") {
      sent.push({to: body.to, ml_tainted: body.ml_tainted});
      return {schema_version: 1, message: {id: "m-sent-" + sent.length, to: body.to, state: "queued"}};
    }
    throw new Error("Unexpected: " + method + " " + path);
  }, {activeThreadId: "codex-main"});

  await panel.refresh();
  const select = panel.findAll(n => n.name === "recipient_select")[0];
  const mlToggle = panel.findAll(n => n.name === "ml_tainted")[0];
  mlToggle.checked = true;
  mlToggle.listeners.change();
  select.value = "orbis:opus-review";
  assert.match(panel.findAll(() => true).map(n => n.textContent).join("\n"), /Switch ML Secret/);
  assert.ok(select.children.filter(o => o.dataset?.claudeBound === "true").every(o => o.disabled === false));

  // Switch active thread ID to a different thread and emit fw:active-thread-changed (hits invalidateInbox).
  panel.window.__fwActiveChatThreadId = "opus-review";
  panel.emit("fw:active-thread-changed", {detail: {threadKey: "opus-review"}});

  // Immediately restores fail-closed restrictions: clears inbox, disables/clears Claude recipients, and blocks send.
  const textAfter = panel.findAll(() => true).map(n => n.textContent).join("\n");
  assert.doesNotMatch(textAfter, /Switch ML Secret/);
  assert.match(textAfter, /Active thread changed; reload mailbox messages/);
  const claudeOptsAfter = select.children.filter(o => o.dataset?.claudeBound === "true");
  assert.equal(claudeOptsAfter.length, 2);
  assert.ok(claudeOptsAfter.every(o => o.disabled === true));
  assert.equal(select.value, "");

  panel.findAll(n => n.name === "custom_to")[0].value = "orbis:opus-review";
  panel.findAll(n => n.name === "subject")[0].value = "ML note";
  panel.findAll(n => n.name === "body")[0].value = "Weights";
  panel.forms[1].listeners.submit({preventDefault() {}});
  await new Promise(r => setImmediate(r));
  assert.match(panel.status(), /Claude-bound recipient is disabled/);
  assert.equal(sent.length, 0);
});
