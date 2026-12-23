"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

async function editor(respond) {
  const routesMod = await import("data:text/javascript;base64," +
    fs.readFileSync("web/assets/generated/v1-routes.js").toString("base64"));
  const source = fs.readFileSync("web/assets/thread_main_model.js", "utf8")
    .replaceAll('import("./generated/v1-routes.js")', "Promise.resolve(routesMod)");
  const requests = [], targets = [];
  let field, select, permSelect, status;
  const title = { parentElement: { after(node) { field = node; } } };
  const document = {
    getElementById(id) { return id === "orchPageTitle" ? title : null; },
    createElement() {
      return {
        options: [],
        style: {},
        append(a, b, c) { select = a; permSelect = b; status = c; },
        addEventListener(type, fn) { this[type] = fn; },
        setAttribute(name, value) { this[name] = value; },
        replaceChildren(...options) { this.options = options; },
        add(option) { this.options.push(option); },
      };
    },
  };
  class Option {
    constructor(text, value) { Object.assign(this, { text, value, dataset: {} }); }
  }
  const thread = { id: "links", provider: "agy", model: "gemini-helium", permission_ceiling: "supervised" };
  const window = {
    FW_MODEL_CATALOG: { Antigravity: ["gemini-4-neon", "claude-opus-5-5"], Codex: ["Auto", "gpt-6.3-astra"], Claude: ["claude-opus-5-5"] },
    __fwActiveChatThreadId: thread.id, __fwAllThreads: [thread],
    __fwSetComposerTarget(...args) { targets.push(args); },
    addEventListener(type, fn) { this[type] = fn; },
  };
  async function fetch(url, init) {
    const pair = JSON.parse(init.body);
    requests.push([url, init.method, pair]);
    if (respond) return respond(pair);
    const ok = pair.provider !== "claude";
    return { ok, json: async () => ok ? { thread: { id: "links", provider: thread.provider, model: thread.model, permission_ceiling: thread.permission_ceiling, ...pair } }
      : { error: { code: "claude_ml_context_excluded" } } };
  }
  vm.runInNewContext(source, { window, document, Option, fetch, routesMod });
  window.fwThreadMainModel.show(thread);
  function pick(model) {
    select.selectedOptions = [select.options.find(o => o.value === model)];
    select.value = model;
    return select.change();
  }
  function pickPerm(mode) {
    permSelect.value = mode;
    return permSelect.change();
  }
  function permLabel() {
    return permSelect.options.find(o => o.value === permSelect.value && !o.hidden).text;
  }
  return { pick, pickPerm, permLabel, select, permSelect, status, window, requests, targets, thread, field };
}

test("native header saves a catalog pair and updates the composer and cached thread", async () => {
  const ui = await editor();
  assert.equal(ui.field.hidden, false);
  assert.match(ui.select["aria-label"], /Main model/);
  assert.match(ui.permSelect["aria-label"], /Permission ceiling/);
  assert.match(ui.permSelect.title, /delegates stay supervised/i);
  assert.match(ui.permSelect.title, /X watch posts.*auto-accept edits/i);
  assert.equal(ui.permLabel(), "Permission: Full Access (default)");
  await ui.pick("gpt-6.3-astra");
  assert.deepEqual(ui.requests, [["/v1/threads/links", "PATCH", { provider: "codex", model: "gpt-6.3-astra" }]]);
  assert.deepEqual(ui.targets[0].slice(0, 2), ["Codex", "gpt-6.3-astra"]);
  assert.equal(ui.thread.model, "gpt-6.3-astra");
  assert.match(ui.select.options[0].text, /gpt-6.3-astra/);
  await ui.pick("gemini-4-neon");
  assert.equal(ui.thread.provider, "agy");
});

test("permission selector saves ceiling and handles policy rejection", async () => {
  const ui = await editor(pair => Promise.resolve(
    pair.permission_ceiling === "full_access"
      ? { ok: true, json: async () => ({ thread: { id: "links", provider: "agy", model: "gemini-helium", permission_ceiling: "full_access" } }) }
      : { ok: false, status: 403, json: async () => ({ error: { code: "runtime_mode_ceiling_exceeded" } }) }
  ));
  await ui.pickPerm("full_access");
  assert.deepEqual(ui.requests[0], ["/v1/threads/links", "PATCH", { permission_ceiling: "full_access" }]);
  assert.equal(ui.thread.permission_ceiling, "full_access");
  assert.equal(ui.permSelect.value, "full_access");
  assert.equal(ui.status.textContent, "Saved");
  await ui.pickPerm("auto");
  assert.match(ui.status.textContent, /runtime_mode_ceiling_exceeded/);
  assert.equal(ui.permSelect.value, "full_access");
});

test("permission selector tells the default from a chosen Supervised limit", async () => {
  const ui = await editor(pair => Promise.resolve({ ok: true, json: async () => ({
    thread: { id: "links", provider: "agy", model: "gemini-helium", permission_ceiling_user_selected: true, ...pair },
  }) }));
  assert.equal(ui.permLabel(), "Permission: Full Access (default)");
  const [state, ...choices] = ui.permSelect.options;
  assert.equal(state.disabled, true);
  assert.deepEqual(choices.map(o => o.value),
    ["read_only", "supervised", "auto_accept_edits", "auto", "full_access"]);
  await ui.pickPerm("");
  assert.equal(ui.requests.length, 0);

  // One selection applies Supervised.
  await ui.pickPerm("supervised");
  assert.deepEqual(ui.requests, [["/v1/threads/links", "PATCH", { permission_ceiling: "supervised" }]]);
  assert.equal(ui.permLabel(), "Permission: Supervised");
  assert.equal(state.hidden, true);
  assert.equal(ui.thread.permission_ceiling_user_selected, true);
  ui.window.fwThreadMainModel.show({ ...ui.thread });
  assert.equal(ui.permLabel(), "Permission: Supervised");
});

test("permission selector does not show an invalid saved value as Supervised", async () => {
  const ui = await editor();
  for (const [permission_ceiling, permission_ceiling_user_selected, label] of [
    ["read_only", true, "Read only"],
    ["read_only", false, "Read only (saved value missing or invalid)"],
    ["full", false, "Unrecognized: full (runs Read only)"],
    [undefined, undefined, "Not reported"],
    ["supervised", false, "Full Access (default)"],
    ["supervised", true, "Supervised"],
    ["full_access", true, "Full access"],
  ]) {
    ui.window.fwThreadMainModel.show({ ...ui.thread, permission_ceiling, permission_ceiling_user_selected });
    assert.equal(ui.permLabel(), "Permission: " + label);
  }
});

test("ML conflict leaves the original model selected and T3 cannot patch", async () => {
  const ui = await editor();
  await ui.pick("claude-opus-5-5");
  assert.match(ui.status.textContent, /claude_ml_context_excluded/);
  assert.equal(ui.select.selectedIndex, 0);
  assert.equal(ui.targets.length, 0);
  assert.equal(ui.thread.model, "gemini-helium");
  ui.window.__fwActiveChatThreadId = "t3:external";
  ui.window["fw:active-thread-changed"]();
  ui.window.fwThreadMainModel.show({ id: "t3:external" });
  assert.equal(ui.field.hidden, true);
  await ui.pick("gemini-4-neon");
  await ui.pickPerm("full_access");
  assert.equal(ui.requests.length, 1);
});

test("filter cross-family entries, feeds and enforced project leads", async () => {
  const ui = await editor();
  assert.deepEqual(ui.select.options.filter(o => o.value === "claude-opus-5-5")
    .map(o => o.dataset.family), ["Claude"]);
  const { show } = ui.window.fwThreadMainModel;
  show({ ...ui.thread, role: "project_feed" });
  assert.equal(ui.field.hidden, true);
  const project = { orchestrator_thread_id: "links", target: { provider: "codex" } };
  ui.window.FW_PROJECTS_API = { forThread: () => project };
  show(ui.thread);
  assert.equal(ui.select.hidden, true);
  assert.equal(ui.field.hidden, false);
  project.orchestrator_thread_id = "another";
  show(ui.thread);
  assert.equal(ui.select.hidden, false);
  assert.equal(ui.field.hidden, false);
});

test("late PATCH success and error cannot overwrite a newer selection", async () => {
  const pending = [];
  const ui = await editor(pair => new Promise(resolve => pending.push(ok =>
    resolve({ ok, status: 502, json: async () => {
      if (!ok) throw new SyntaxError("HTML");
      return { thread: { id: "links", permission_ceiling: "supervised", ...pair } };
    } }))));
  const first = ui.pick("gpt-6.3-astra");
  await Promise.resolve();
  ui.window.fwThreadMainModel.show(ui.thread);
  const second = ui.pick("claude-opus-5-5");
  const last = ui.pick("gemini-4-neon");
  await Promise.resolve();
  pending[2](true);
  await last;
  pending[1](false);
  pending[0](true);
  await Promise.all([first, second]);
  assert.equal(ui.targets.length, 1);
  assert.equal(ui.thread.model, "gemini-4-neon");
  assert.match(ui.select.options[0].text, /gemini-4-neon/);
  assert.equal(ui.status.textContent, "Saved");
  const failed = ui.pick("gpt-6.3-astra");
  await Promise.resolve();
  pending[3](false);
  await failed;
  assert.match(ui.status.textContent, /HTTP 502/);
});

test("same-thread history refresh preserves a pending save and applies its result", async () => {
  let finish;
  const ui = await editor(pair => new Promise(resolve => {
    finish = () => resolve({ ok: true, json: async () => ({ thread: { id: "links", permission_ceiling: "supervised", ...pair } }) });
  }));
  const save = ui.pick("gpt-6.3-astra");
  await Promise.resolve();
  const options = ui.select.options;
  ui.window["fw:active-thread-changed"]({ detail: { threadKey: "links" } });
  ui.window.fwThreadMainModel.show({ ...ui.thread });
  assert.equal(ui.field.hidden, false);
  assert.equal(ui.select.disabled, true);
  assert.equal(ui.select.options, options);
  assert.equal(ui.select.value, "gpt-6.3-astra");
  assert.equal(ui.status.textContent, "Saving...");
  finish();
  await save;
  assert.deepEqual(ui.window.__fwAllThreads, [{ id: "links", provider: "codex", model: "gpt-6.3-astra", permission_ceiling: "supervised" }]);
  assert.deepEqual(ui.targets.map(args => args.slice(0, 2)), [["Codex", "gpt-6.3-astra"]]);
  assert.equal(ui.select.disabled, false);
  assert.match(ui.select.options[0].text, /gpt-6.3-astra/);
  assert.equal(ui.status.textContent, "Saved");
});

test("switching away and back invalidates an in-flight PATCH", async () => {
  let finish;
  const ui = await editor(pair => new Promise(resolve => {
    finish = () => resolve({ ok: true, json: async () => ({ thread: { id: "links", permission_ceiling: "supervised", ...pair } }) });
  }));
  const save = ui.pick("gpt-6.3-astra");
  await Promise.resolve();
  ui.window.__fwActiveChatThreadId = "other";
  ui.window["fw:active-thread-changed"]({ detail: { threadKey: "other" } });
  assert.equal(ui.field.hidden, true);
  assert.equal(ui.select.disabled, false);
  ui.window.__fwActiveChatThreadId = "links";
  ui.window["fw:active-thread-changed"]({ detail: { threadKey: "links" } });
  ui.window.fwThreadMainModel.show({ ...ui.thread });
  finish();
  await save;
  assert.equal(ui.thread.model, "gemini-helium");
  assert.equal(ui.targets.length, 0);
  assert.equal(ui.status.textContent, "");
});

test("concurrent model and permission PATCHes: permission finishes first, stale model response keeps new ceiling", async () => {
  const pending = {};
  const ui = await editor(pair => new Promise(resolve => {
    const key = pair.permission_ceiling ? "perm" : "model";
    pending[key] = () => resolve({
      ok: true,
      json: async () => ({
        thread: key === "perm"
          ? { id: "links", provider: "agy", model: "gemini-helium", permission_ceiling: "full_access" }
          : { id: "links", provider: "codex", model: "gpt-6.3-astra", permission_ceiling: "supervised" },
      }),
    });
  }));
  const modelSave = ui.pick("gpt-6.3-astra");
  const permSave = ui.pickPerm("full_access");
  await Promise.resolve();
  assert.equal(ui.select.disabled, true);
  assert.equal(ui.permSelect.disabled, true);
  assert.equal(ui.status.textContent, "Saving...");
  pending.perm();
  await permSave;
  assert.equal(ui.permSelect.disabled, false);
  assert.equal(ui.select.disabled, true);
  assert.equal(ui.status.textContent, "Saving...");
  assert.equal(ui.thread.permission_ceiling, "full_access");
  assert.equal(ui.permSelect.value, "full_access");
  pending.model();
  await modelSave;
  assert.equal(ui.select.disabled, false);
  assert.equal(ui.permSelect.disabled, false);
  assert.equal(ui.status.textContent, "Saved");
  assert.equal(ui.thread.provider, "codex");
  assert.equal(ui.thread.model, "gpt-6.3-astra");
  assert.equal(ui.thread.permission_ceiling, "full_access");
  assert.equal(ui.permSelect.value, "full_access");
  assert.match(ui.select.options[0].text, /gpt-6\.3-astra/);
});

test("concurrent model and permission PATCHes: model finishes first, stale permission response keeps new model", async () => {
  const pending = {};
  const ui = await editor(pair => new Promise(resolve => {
    const key = pair.permission_ceiling ? "perm" : "model";
    pending[key] = () => resolve({
      ok: true,
      json: async () => ({
        thread: key === "perm"
          ? { id: "links", provider: "agy", model: "gemini-helium", permission_ceiling: "full_access" }
          : { id: "links", provider: "codex", model: "gpt-6.3-astra", permission_ceiling: "supervised" },
      }),
    });
  }));
  const modelSave = ui.pick("gpt-6.3-astra");
  const permSave = ui.pickPerm("full_access");
  await Promise.resolve();
  pending.model();
  await modelSave;
  assert.equal(ui.select.disabled, false);
  assert.equal(ui.permSelect.disabled, true);
  assert.equal(ui.status.textContent, "Saving...");
  assert.equal(ui.thread.provider, "codex");
  assert.equal(ui.thread.model, "gpt-6.3-astra");
  assert.match(ui.select.options[0].text, /gpt-6\.3-astra/);
  pending.perm();
  await permSave;
  assert.equal(ui.select.disabled, false);
  assert.equal(ui.permSelect.disabled, false);
  assert.equal(ui.status.textContent, "Saved");
  assert.equal(ui.thread.provider, "codex");
  assert.equal(ui.thread.model, "gpt-6.3-astra");
  assert.equal(ui.thread.permission_ceiling, "full_access");
  assert.equal(ui.permSelect.value, "full_access");
  assert.match(ui.select.options[0].text, /gpt-6\.3-astra/);
});

test("concurrent PATCHes retain model error when permission PATCH succeeds afterward", async () => {
  const pending = {};
  let nextModelOk = false;
  const ui = await editor(pair => new Promise(resolve => {
    const key = pair.permission_ceiling ? "perm" : "model";
    if (key === "model" && nextModelOk) {
      resolve({
        ok: true,
        json: async () => ({
          thread: { id: "links", provider: pair.provider, model: pair.model, permission_ceiling: ui.thread.permission_ceiling },
        }),
      });
      return;
    }
    pending[key] = () => resolve(
      key === "model"
        ? { ok: false, status: 409, json: async () => ({ error: { code: "claude_ml_context_excluded" } }) }
        : { ok: true, json: async () => ({ thread: { id: "links", provider: "agy", model: "gemini-helium", permission_ceiling: "full_access" } }) }
    );
  }));
  const modelSave = ui.pick("claude-opus-5-5");
  const permSave = ui.pickPerm("full_access");
  await Promise.resolve();
  pending.model();
  await modelSave;
  assert.equal(ui.select.disabled, false);
  assert.equal(ui.select.selectedIndex, 0);
  assert.equal(ui.permSelect.disabled, true);
  assert.match(ui.status.textContent, /Saving\.\.\./);
  assert.match(ui.status.textContent, /claude_ml_context_excluded/);
  pending.perm();
  await permSave;
  assert.equal(ui.permSelect.disabled, false);
  assert.equal(ui.thread.permission_ceiling, "full_access");
  assert.equal(ui.permSelect.value, "full_access");
  assert.notEqual(ui.status.textContent, "Saved");
  assert.match(ui.status.textContent, /claude_ml_context_excluded/);

  // Retrying the failed model field clears the retained error once it succeeds.
  nextModelOk = true;
  await ui.pick("gpt-6.3-astra");
  assert.equal(ui.thread.model, "gpt-6.3-astra");
  assert.equal(ui.status.textContent, "Saved");
});

test("concurrent PATCHes retain permission error when model PATCH succeeds afterward", async () => {
  const pending = {};
  let nextPermOk = false;
  const ui = await editor(pair => new Promise(resolve => {
    const key = pair.permission_ceiling ? "perm" : "model";
    if (key === "perm" && nextPermOk) {
      resolve({
        ok: true,
        json: async () => ({
          thread: { id: "links", provider: ui.thread.provider, model: ui.thread.model, permission_ceiling: pair.permission_ceiling },
        }),
      });
      return;
    }
    pending[key] = () => resolve(
      key === "perm"
        ? { ok: false, status: 403, json: async () => ({ error: { code: "runtime_mode_ceiling_exceeded" } }) }
        : { ok: true, json: async () => ({ thread: { id: "links", provider: "codex", model: "gpt-6.3-astra", permission_ceiling: "supervised" } }) }
    );
  }));
  const modelSave = ui.pick("gpt-6.3-astra");
  const permSave = ui.pickPerm("full_access");
  await Promise.resolve();
  pending.perm();
  await permSave;
  assert.equal(ui.permSelect.disabled, false);
  assert.equal(ui.permLabel(), "Permission: Full Access (default)");
  assert.equal(ui.select.disabled, true);
  assert.match(ui.status.textContent, /Saving\.\.\./);
  assert.match(ui.status.textContent, /runtime_mode_ceiling_exceeded/);
  pending.model();
  await modelSave;
  assert.equal(ui.select.disabled, false);
  assert.equal(ui.thread.provider, "codex");
  assert.equal(ui.thread.model, "gpt-6.3-astra");
  assert.match(ui.select.options[0].text, /gpt-6\.3-astra/);
  assert.notEqual(ui.status.textContent, "Saved");
  assert.match(ui.status.textContent, /runtime_mode_ceiling_exceeded/);

  // Retrying the failed permission field clears the retained error once it succeeds.
  nextPermOk = true;
  await ui.pickPerm("auto_accept_edits");
  assert.equal(ui.thread.permission_ceiling, "auto_accept_edits");
  assert.equal(ui.permSelect.value, "auto_accept_edits");
  assert.equal(ui.status.textContent, "Saved");
});

test("hide clears inline display so hidden is not overridden, and show restores inline-flex", async () => {
  const ui = await editor();
  assert.equal(ui.field.hidden, false);
  assert.equal(ui.field.style.display, "inline-flex");

  // Hiding via switching to an external thread sets display: none alongside hidden: true.
  ui.window.__fwActiveChatThreadId = "t3:external";
  ui.window["fw:active-thread-changed"]({ detail: { threadKey: "t3:external" } });
  assert.equal(ui.field.hidden, true);
  assert.equal(ui.field.style.display, "none");

  // Hiding via project_feed also keeps display: none.
  ui.window.__fwActiveChatThreadId = ui.thread.id;
  ui.window.fwThreadMainModel.show({ ...ui.thread, role: "project_feed" });
  assert.equal(ui.field.hidden, true);
  assert.equal(ui.field.style.display, "none");

  // Showing a native thread again restores inline-flex and clears hidden.
  ui.window.fwThreadMainModel.show(ui.thread);
  assert.equal(ui.field.hidden, false);
  assert.equal(ui.field.style.display, "inline-flex");
});
