"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const html = require("./support/web_page.cjs").dashboardPage().replaceAll("\r\n", "\n");
const settle = () => new Promise(resolve => setImmediate(resolve));

async function page(respond, extra = {}) {
  const routesMod = await import("data:text/javascript;base64," +
    fs.readFileSync("web/assets/generated/v1-routes.js").toString("base64"));
  const source = fs.readFileSync("web/assets/thread_main_model.js", "utf8")
    .replaceAll('import("./generated/v1-routes.js")', "Promise.resolve(routesMod)");
  const requests = [], elements = [], listeners = {};
  const composer = { value: "Medium" };
  let status;
  const title = { parentElement: { after() {} } };
  const document = {
    getElementById: id => id === "orchPageTitle" ? title : id === "composerEffort" ? composer : null,
    createElement() {
      const el = {
        options: [], style: {},
        append(a, b, c) { if (c) status = c; },
        after() {},
        addEventListener(type, fn) { this[type] = fn; },
        setAttribute(name, value) { this[name] = value; },
        replaceChildren(...options) { this.options = options; },
        add(option) { this.options.push(option); },
      };
      elements.push(el);
      return el;
    },
  };
  class Option {
    constructor(text, value) { Object.assign(this, { text, value, dataset: {} }); }
  }
  const threads = [
    { id: "a", provider: "codex", model: "gpt", effort: "low" },
    { id: "b", provider: "codex", model: "gpt", effort: "high" },
    { id: "c", provider: "agy", model: "flash" },
  ];
  const window = {
    FW_MODEL_CATALOG: { Antigravity: ["flash"], Codex: ["gpt"], Claude: [] },
    fwModelEfforts: (family, model) => model === "flash" ? ["Auto", "Low", "High"] : ["Auto", "Low", "Medium", "High", "XHigh"],
    __fwAllThreads: threads, __fwActiveChatThreadId: "",
    __fwShowComposerEffort(own) {
      const saved = window.fwThreadMainModel.composerEffort();
      const level = saved ? saved.level : null;
      composer.value = saved ? (level ? level[0].toUpperCase() + level.slice(1) : "Auto") : own;
    },
    addEventListener(type, fn) { (listeners[type] ||= []).push(fn); },
    ...extra,
  };
  async function fetch(url, init) {
    const body = JSON.parse(init.body);
    requests.push([url, init.method, body]);
    if (respond) return respond(url, body);
    return { ok: true, json: async () => ({ thread: { id: url.split("/").at(-1), ...body } }) };
  }
  vm.runInNewContext(source, { window, document, Option, fetch, routesMod });
  const select = elements.find(el => el["aria-label"] === "Reasoning effort for this thread");
  return {
    window, requests, select, composer, threads, status: () => status.textContent,
    open(id) {
      window.__fwActiveChatThreadId = id;
      for (const fn of listeners["fw:active-thread-changed"] || []) fn({ detail: { threadKey: id } });
    },
    pick(level) { select.value = level; return select.change(); },
  };
}

test("each thread shows its own saved effort as soon as it opens", async () => {
  const ui = await page();
  ui.open("a");
  assert.equal(ui.select.value, "low");
  assert.equal(ui.composer.value, "Low");
  ui.open("b");
  assert.equal(ui.select.value, "high");
  assert.equal(ui.composer.value, "High");
  ui.open("c");
  assert.equal(ui.select.value, "", "a thread without a saved level shows Default");
  assert.equal(ui.composer.value, "Auto");
  ui.open("a");
  assert.equal(ui.select.value, "low");
  ui.open("");
  assert.equal(ui.composer.value, "Medium", "the composer's own level returns when no thread is open");
  assert.equal(ui.requests.length, 0, "switching never saves");
});

test("only the active model's levels and Default are offered", async () => {
  const ui = await page();
  ui.open("a");
  assert.deepEqual(ui.select.options.map(o => o.value), ["", "low", "medium", "high", "xhigh"]);
  ui.open("c");
  assert.deepEqual(ui.select.options.map(o => o.value), ["", "low", "high"]);
  ui.threads[2].effort = "xhigh";
  ui.open("b");
  ui.open("c");
  const saved = ui.select.options.at(-1);
  assert.equal(saved.disabled, true);
  assert.match(saved.text, /not supported, uses default/);
});

test("a choice is saved to its own thread and Default clears it", async () => {
  const ui = await page();
  ui.open("a");
  await ui.pick("xhigh");
  await ui.pick("");
  assert.deepEqual(ui.requests, [
    ["/v1/threads/a", "PATCH", { effort: "xhigh" }],
    ["/v1/threads/a", "PATCH", { effort: null }],
  ]);
  assert.equal(ui.threads[0].effort, null);
  assert.equal(ui.threads[1].effort, "high");
  assert.equal(ui.status(), "Saved");
});

test("a failed save restores the last saved level and reports the error", async () => {
  const ui = await page(async () => ({ ok: false, status: 400, json: async () => ({ error: { code: "invalid_effort" } }) }));
  ui.open("a");
  const save = ui.pick("high");
  assert.equal(ui.select.value, "high", "the choice shows at once");
  assert.equal(ui.composer.value, "High");
  await save;
  assert.equal(ui.select.value, "low");
  assert.equal(ui.composer.value, "Low");
  assert.equal(ui.threads[0].effort, "low");
  assert.match(ui.status(), /Could not save effort: invalid_effort/);
});

test("a save that ends after a switch never changes the thread now open", async () => {
  const replies = [];
  const ui = await page((url, body) => new Promise(resolve => replies.push(ok => resolve(
    ok ? { ok, json: async () => ({ thread: { id: "a", ...body } }) } : { ok, status: 500, json: async () => ({}) }))));
  ui.open("a");
  const save = ui.pick("medium");
  await settle();
  ui.open("b");
  assert.equal(ui.select.value, "high");
  replies[0](false);
  await save;
  assert.equal(ui.select.value, "high");
  assert.equal(ui.composer.value, "High");
  assert.doesNotMatch(ui.status(), /Could not save/);
  ui.open("a");
  assert.equal(ui.select.value, "low");
});

test("quick changes are saved in order and end at the newest choice", async () => {
  const replies = [];
  const ui = await page((url, body) => new Promise(resolve => replies.push(() => resolve(
    { ok: true, json: async () => ({ thread: { id: "a", ...body } }) }))));
  ui.open("a");
  const save = ui.pick("medium");
  ui.pick("high");
  ui.pick("xhigh");
  await settle();
  assert.equal(replies.length, 1);
  assert.ok(ui.window.fwThreadMainModel.pendingEffort("a"), "a prompt can wait for the save");
  replies[0]();
  await settle();
  replies[1]();
  await save;
  assert.deepEqual(ui.requests.map(r => r[2].effort), ["medium", "xhigh"]);
  assert.equal(ui.select.value, "xhigh");
  assert.equal(ui.window.fwThreadMainModel.pendingEffort("a"), undefined);
});

test("prompts leave a saved thread's level to the daemon", async () => {
  const ui = await page();
  const { promptEffort } = ui.window.fwThreadMainModel;
  const plain = value => ({ ...value });
  assert.deepEqual(plain(promptEffort("a", "High")), { effort: "Auto", saved: true });
  assert.deepEqual(plain(promptEffort("c", "High")), { effort: "Auto", saved: false });
  assert.deepEqual(plain(promptEffort("", "High")), { effort: "High", saved: false });
  assert.deepEqual(plain(promptEffort("t3:x", "High")), { effort: "High", saved: false });
});

test("feeds, unsaved threads and project leads keep the composer's own effort", async () => {
  const ui = await page(undefined, {
    FW_PROJECTS_API: { forThread: id => id === "lead" ? { mainThreadId: "lead", orchestrator: "codex" } : null },
  });
  const api = ui.window.fwThreadMainModel;
  ui.threads.push(
    { id: "feed", provider: "codex", model: "gpt", role: "project_feed", effort: "low" },
    { id: "draft", provider: "codex", model: "gpt", persisted: false },
    { id: "lead", provider: "codex", model: "gpt", effort: "low" },
  );
  for (const id of ["feed", "draft", "lead", "not-loaded"]) {
    ui.open("a");
    assert.equal(ui.composer.value, "Low");
    ui.open(id);
    assert.equal(ui.composer.value, "Medium", id);
    assert.equal(api.composerEffort(), undefined, id);
    await api.saveEffort("High");
    if (id !== "not-loaded") {
      assert.deepEqual({ ...api.promptEffort(id, "High") }, { effort: "High", saved: false }, id);
    }
  }
  assert.equal(ui.requests.length, 0);
  ui.open("b");
  assert.equal(ui.composer.value, "High");
});

test("the page saves composer choices and uses the saved level when it sends", () => {
  assert.match(html, /state\.composer\.effort = normalizeComposerEffort\(e\.target\.value\);\n\s+\}\n\s+window\.fwThreadMainModel\?\.saveEffort\?\.\(e\.target\.value\);/);
  assert.match(html, /window\.fwThreadMainModel\?\.saveEffort\?\.\(norm\);/);
  assert.match(html, /if \(savingEffort\) await savingEffort;/);
  assert.match(html, /effort: threadEffort\.effort && threadEffort\.effort !== "Auto" \? threadEffort\.effort/);
  assert.match(html, /if \(createEffort !== "auto"\) createBody\.effort = createEffort;/);
});
