const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const web = path.join(__dirname, "../web");
const html = require("./support/web_page.cjs").dashboardPage();
const sources = [...html.matchAll(/<script(?: id="[^"]+")?(?: defer)? src="([^"]+\.js)"(?: defer)?><\/script>/g)]
  .map(match => match[1]);
const scripts = sources.map(src => path.basename(src, ".js"));

function element() {
  const classes = new Set();
  return {
    listeners: {}, attrs: {},
    style: { setProperty(key, val) { this[key] = val; }, removeProperty(key) { delete this[key]; } },
    addEventListener(type, fn) { this.listeners[type] = fn; },
    setAttribute(key, val) { this.attrs[key] = val; },
    querySelector: () => null,
    classList: {
      contains: key => classes.has(key),
      add: (...keys) => keys.forEach(key => classes.add(key)),
      remove: (...keys) => keys.forEach(key => classes.delete(key)),
      toggle: (key, on) => on ? classes.add(key) : classes.delete(key),
    },
  };
}

// Evaluate classic scripts in the actual document order and a shared global lexical scope.
function dashboard(group, nodes = {}) {
  const storage = new Map();
  const context = vm.createContext({
    document: {
      ...element(), readyState: "loading", documentElement: { getAttribute: () => "default" },
      getElementById: id => nodes[id] || null, createElement: element,
    },
    localStorage: {
      getItem: key => storage.get(key) ?? null,
      setItem: (key, value) => storage.set(key, value),
    },
    setTimeout() {}, addEventListener() {}, dispatchEvent() {},
    CustomEvent: class { constructor(type, options) { this.type = type; this.detail = options.detail; } },
  });
  context.window = context;
  assert.deepEqual(scripts.filter(name => group.includes(name)), group);
  for (const name of group) {
    const filename = path.join(web, "assets", name + ".js");
    vm.runInContext(fs.readFileSync(filename, "utf8"), context, { filename });
  }
  return context;
}

const fleet = ["fleet_graph", "fleet_visualizer"];
const sheet = ["model_sheet_catalog", "model_sheet_gestures", "model_sheet"];
const projects = ["project_overview", "project_create"];

test("dashboard scripts resolve from the site root on nested thread routes", () => {
  const route = "https://dashboard.example/threads/abc";
  for (const name of [...fleet, ...sheet, ...projects]) {
    const src = sources[scripts.indexOf(name)];
    assert.equal(new URL(src, route).href, "https://dashboard.example/assets/" + name + ".js");
  }
});

test("graph joins queued gates to live PRs without inventing missing providers", () => {
  const { fwUxW3 } = dashboard(fleet);
  const { nodes, links } = fwUxW3.buildGraphModel({
    providers: { codex: { session_pct: null } },
    open_prs: { items: [{ number: 17 }] },
    gate_queue: { queued: [{ id: "a", pr: 17 }] },
  });
  assert.deepEqual(Array.from(nodes.filter(n => n.kind === "provider"), n => n.id), ["prov-codex"]);
  assert.match(nodes.find(n => n.id === "prov-codex").title, /unknown/);
  assert.ok(links.some(([from, to]) => from === "gate-a" && to === "pr-17"));
});

test("visualizer keeps missing metrics unknown and bounds live sample history", () => {
  const { fwUxW3: viz } = dashboard(fleet);
  viz.onLive({});
  assert.equal(viz.metrics().burn, null);
  for (let i = 0; i < viz.config.sampleMax; i++) {
    viz.onLive({ providers: { claude: { session_pct: 0 }, codex: { session_pct: 40 } } });
  }
  assert.equal(viz.metrics().burn, 20);
  assert.equal(viz.state().samples, viz.config.sampleMax);
});

test("catalog filters disabled aliases and keeps custom models unique", () => {
  const ui = dashboard(sheet);
  ui.FW_T3_MODEL_CATALOG = [{ provider: "Gemini", id: "gone" }];
  ui.state = { providers: [
    { id: "antigravity", enabledOnOverview: false },
    { id: "demo", custom: true, models: ["one", "one"] },
  ] };
  const catalog = vm.runInContext("fwSheetCatalog.getCatalog()", ui);
  assert.equal(catalog.some(m => m.id === "gone"), false);
  assert.equal(catalog.filter(m => m.provider === "demo" && m.id === "one").length, 1);
});

test("IME Escape leaves the model sheet open until an ordinary Escape", () => {
  const dialog = element();
  const ui = dashboard(sheet, { fwModelSheet: dialog, fwMsProviders: element() });
  dialog.classList.add("is-open");
  const escape = opts => {
    let handled = false;
    ui.document.listeners.keydown({ key: "Escape", ...opts, preventDefault() { handled = true; } });
    return handled;
  };
  assert.equal(escape({ isComposing: true }), false);
  assert.equal(escape({ keyCode: 229 }), false);
  assert.equal(escape({ defaultPrevented: true }), false);
  assert.ok(dialog.classList.contains("is-open"));
  assert.equal(escape({}), true);
  assert.equal(dialog.classList.contains("is-open"), false);
});

test("IME, handled and Shift+Enter leave both prompt drafts and inline traces alone", t => {
  const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
  const { window: w } = new JSDOM(
    '<div id="promptComposer"><textarea id="composerTextarea"></textarea></div>' +
    '<input id="orbitPromptInput"><button id="composerOutputClose"></button><button id="composerClarifyToggle"></button>',
    { runScripts: "outside-only" },
  );
  t.after(() => w.close());
  const sent = [];
  w.$ = id => w.document.getElementById(id);
  w.submitComposer = prompt => sent.push(prompt ?? w.composerTextarea.value);
  w.fwVisibleInterval = () => {};
  w.eval(fs.readFileSync(path.join(web, "assets/bundles/dashboard/45-ingest-attached-files.js"), "utf8"));
  w.eval(fs.readFileSync(path.join(web, "assets/default_overview.js"), "utf8"));
  const traces = w.composerInlineTraces.classList;
  for (const field of [w.orbitPromptInput, w.composerTextarea]) {
    field.value = "入力中";
    const enter = (options, handled = false) => {
      const event = new w.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...options });
      if (handled) event.preventDefault();
      return field.dispatchEvent(event);
    };
    assert.equal(enter({ isComposing: true }), true);
    assert.equal(enter({ keyCode: 229 }), true);
    assert.equal(enter({ shiftKey: true }), true);
    enter({}, true);
    assert.deepEqual(sent, []);
    assert.equal(traces.contains("is-active"), false);
    assert.equal(enter({}), false);
    assert.deepEqual(sent, ["入力中"]);
    sent.length = 0;
    assert.equal(traces.contains("is-active"), field === w.composerTextarea);
  }
});

test("model sheet cancel closes the dialog and restores trigger state", () => {
  const dialog = element(), trigger = element();
  const ui = dashboard(sheet, { fwModelSheet: dialog, fwMsProviders: element(), composerTargetPill: trigger });
  dialog.open = true;
  dialog.close = () => { dialog.open = false; };
  dialog.classList.add("is-open");
  assert.equal(typeof ui.fwPickProjectModel, "function");
  dialog.listeners.cancel({ preventDefault() {} });
  assert.equal(dialog.open, false);
  assert.equal(dialog.attrs["aria-hidden"], "true");
  assert.equal(trigger.attrs["aria-expanded"], "false");
});

test("model sheet drag ignores scrolling lists and dismisses from the top", () => {
  const panel = element(), list = element(), dialog = element();
  list.contains = () => true;
  dialog.classList.add("is-open");
  dialog.querySelector = () => panel;
  const ui = dashboard(sheet, { fwModelSheet: dialog, fwMsList: list, fwMsProviders: element() });
  ui.matchMedia = () => ({ matches: true });
  const drag = () => {
    const touch = clientY => ({ target: list, touches: [{ clientX: 0, clientY }] });
    panel.listeners.touchstart(touch(0));
    panel.listeners.touchmove(touch(180));
    panel.listeners.touchend();
  };
  list.scrollTop = 25;
  drag();
  assert.ok(dialog.classList.contains("is-open"));
  list.scrollTop = 0;
  drag();
  assert.equal(dialog.classList.contains("is-open"), false);
});

test("overview project switch follows external changes and persists clicks", () => {
  let toggle;
  const ui = dashboard(projects, { composerClarifyToggle: { after(btn) { toggle = btn; } } });
  assert.equal(toggle.attrs["aria-checked"], "false");
  toggle.listeners.click();
  assert.equal(ui.localStorage.getItem("fw_project_create_v1"), "1");
  ui.FW_PROJECT_CREATE.set(false);
  assert.equal(toggle.attrs["aria-checked"], "false");
});

test("project creation requires opt-in and carries clarifications to the project thread", async () => {
  const ui = dashboard(projects);
  const api = ui.FW_PROJECT_CREATE;
  let input, loaded;
  ui.FW_PROJECTS_API = { addProject(payload) { input = payload; return { mainThreadId: "new" }; } };
  ui.__fwLoadChatThread = id => { loaded = id; };
  ui.__fwPromptRouting = { projectMode: "create" };
  assert.equal(await api.preparePrompt("goal"), null);
  api.set(true);
  await api.preparePrompt("goal\n\nClarifications:\n1. When?\nAnswer:\nToday");
  assert.equal(input.goal, "goal");
  assert.equal(input.designDoc[0].a, "Today");
  assert.equal(input.milestones.length, 0);
  assert.equal(loaded, "new");
});

test("project settings select a real model from the sheet without changing the composer", t => {
  const { createRequire } = require("node:module");
  const { JSDOM, VirtualConsole } = createRequire(require.resolve("../desktop/package.json"))("jsdom");
  const dom = new JSDOM(html, {
    url: "https://example.test/", runScripts: "outside-only", virtualConsole: new VirtualConsole(),
  });
  const w = dom.window;
  t.after(() => w.close());
  const errors = [];
  w.addEventListener("error", event => errors.push(event.error));
  w.matchMedia = () => ({ matches: true });
  w.FW_PROJECTS_API = { list: () => [], targetLabel: target => target.model };
  w.FW_T3_MODEL_CATALOG = [{ provider: "Codex", id: "example", efforts: ["low"] }];
  for (const name of scripts.filter(name => [...sheet, ...projects].includes(name))) {
    const file = path.join(web, "assets", name + ".js");
    new vm.Script(fs.readFileSync(file, "utf8"), { filename: file }).runInContext(dom.getInternalVMContext());
  }
  const get = id => w.document.getElementById(id);
  const original = get("composerModel").value;
  get("fwDefaultProjOrchSelect").click();
  w.document.querySelector('[data-ms-model-id="example"]').click();
  assert.deepEqual(errors, []);
  assert.equal(w.FW_PROJECT_CREATE.defaultTarget().model, "example");
  assert.equal(get("fwDefaultProjOrchSelect").textContent, "example");
  assert.equal(get("composerModel").value, original);
  get("fwMsDoneBtn").click();
  assert.equal(get("fwModelSheet").getAttribute("aria-hidden"), "true");
});

test("chat pings bypass project creation even with Create selected", async () => {
  const ui = dashboard(projects);
  ui.__fwPromptRouting = { projectMode: "create" };
  ui.FW_PROJECTS_API = { addProject: () => assert.fail("unexpected project write") };
  for (const text of ["Jus ttesting it", "Hello!", "ping", "just testing", "test 123", "👋"]) {
    ui.FW_PROJECT_CREATE.set(true);
    assert.equal(await ui.FW_PROJECT_CREATE.createFromPrompt(text), null);
    assert.equal(await ui.FW_PROJECT_CREATE.preparePrompt(text), null);
    assert.equal(ui.FW_PROJECT_CREATE.isOn(), false);
  }
});
