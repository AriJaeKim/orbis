"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

async function editor() {
  const routesMod = await import("data:text/javascript;base64," +
    fs.readFileSync("web/assets/generated/v1-routes.js").toString("base64"));
  const source = fs.readFileSync("web/assets/thread_main_model.js", "utf8")
    .replace('import("./generated/v1-routes.js")', "Promise.resolve(routesMod)");
  const requests = [], targets = [];
  let field, select, status;
  const title = { parentElement: { after(node) { field = node; } } };
  const document = {
    getElementById(id) { return id === "orchPageTitle" ? title : null; },
    createElement() {
      return {
        append(a, b) { select = a; status = b; },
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
  const thread = { id: "links", provider: "agy", model: "gemini-helium" };
  const window = {
    FW_MODEL_CATALOG: { Antigravity: ["gemini-4-neon"], Codex: ["Auto", "gpt-6.3-astra"], Claude: ["claude-opus-5-5"] },
    __fwActiveChatThreadId: thread.id, __fwAllThreads: [thread],
    __fwSetComposerTarget(...args) { targets.push(args); },
    addEventListener(type, fn) { this[type] = fn; },
  };
  async function fetch(url, init) {
    const pair = JSON.parse(init.body);
    requests.push([url, init.method, pair]);
    const ok = pair.provider !== "claude";
    return { ok, json: async () => ok ? { thread: { id: "links", ...pair } }
      : { error: { code: "claude_ml_context_excluded" } } };
  }
  vm.runInNewContext(source, { window, document, Option, fetch, routesMod });
  window.fwThreadMainModel.show(thread);
  function pick(model) {
    select.selectedOptions = [select.options.find(o => o.value === model)];
    select.value = model;
    return select.change();
  }
  return { pick, select, status, window, requests, targets, thread, field };
}

test("native header saves a catalog pair and updates the composer and cached thread", async () => {
  const ui = await editor();
  assert.equal(ui.field.hidden, false);
  assert.match(ui.select["aria-label"], /Main model/);
  await ui.pick("gpt-6.3-astra");
  assert.deepEqual(ui.requests, [["/v1/threads/links", "PATCH", { provider: "codex", model: "gpt-6.3-astra" }]]);
  assert.deepEqual(ui.targets[0].slice(0, 2), ["Codex", "gpt-6.3-astra"]);
  assert.equal(ui.thread.model, "gpt-6.3-astra");
  assert.match(ui.select.options[0].text, /gpt-6.3-astra/);
  await ui.pick("gemini-4-neon");
  assert.equal(ui.thread.provider, "agy");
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
  assert.equal(ui.requests.length, 1);
});
