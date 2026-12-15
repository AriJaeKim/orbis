const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const { V1_ROUTES } = require("../web/assets/generated/v1-routes.js");
const mod = require(path.join(__dirname, "../web/assets/runtime_badges.js"));
const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");

// Minimal DOM: elements know their children, class names, ids and tag names.
function fakeDoc() {
  const byId = {};
  class El {
    constructor(tag) { this.tagName = tag.toUpperCase(); this.children = []; this.dataset = {}; this.style = {};
      this.className = ""; this.textContent = ""; this.events = {}; }
    set id(v) { this._id = v; byId[v] = this; }
    get id() { return this._id; }
    append(...els) { for (const el of els) { el.parent = this; this.children.push(el); } }
    after(el) { const kids = this.parent.children; el.parent = this.parent; kids.splice(kids.indexOf(this) + 1, 0, el); }
    replaceChildren(...els) { this.children = []; this.append(...els); }
    all() { return this.children.flatMap((c) => [c, ...c.all()]); }
    matches(sel) {
      if (sel.startsWith("#")) return this.id === sel.slice(1);
      if (sel.startsWith(".")) return this.className.split(/\s+/).includes(sel.slice(1));
      if (sel.startsWith("[")) return this.dataset.settingsPage === "engine";
      return this.tagName === sel.toUpperCase();
    }
    querySelector(sel) { return this.all().find((el) => el.matches(sel)) || null; }
    addEventListener(type, fn) { (this.events[type] ??= []).push(fn); }
  }
  const root = new El("body");
  const doc = { root, createElement: (t) => new El(t), getElementById: (id) => byId[id] || null,
    querySelector: (sel) => root.querySelector(sel) };
  const add = (parent, tag, props = {}) => { const el = new El(tag); Object.assign(el, props); parent.append(el); return el; };
  for (const [group, tag, props] of [
    ["fwEngineLoopsGroup", "span", { id: "fwEngineLoopsStatusTag" }],
    ["settingsAutomationGroup", "summary", {}],
    ["fwxLimitsGroup", "div", { className: "setting-group-label" }],
    ["settingsEngineSafetyGroup", "span", { id: "uthHooksSummaryTag" }],
  ]) add(add(root, "div", { id: group }), tag, props);
  const tab = add(root, "button");
  tab.dataset.settingsPage = "engine";
  return { doc, tab, badges: (group) => doc.getElementById(group).querySelector(".fw-runtime-badges") };
}

const json = (status, body) => ({ ok: status >= 200 && status < 300, status, json: async () => body });
const RUNTIME = {
  harness: { status: "active" }, prs: { status: "active" },
  delegates: { status: "unconfigured", setup_hint: "Set delegate_runner.enabled to true and restart the daemon." },
  hook_timers: { status: "unavailable", setup_hint: "Check access to hook-timers.json and timer worker startup errors." },
  schedules: { status: "active" },
  slot_refill: { status: "disabled", setup_hint: "Set daemon_http.enabled to true and restart the daemon." },
};

test("index.html loads the runtime badge asset and the daemon embeds it", () => {
  assert.match(html, /<script defer src="assets\/runtime_badges\.js"><\/script>/);
  const embedded = fs.readFileSync(path.join(__dirname,
    "../rust/crates/fw-daemon/src/web_host_routes/web_ui/embedded_assets.rs"), "utf8");
  assert.match(embedded, /web\/assets\/runtime_badges\.js/);
  for (const spec of mod.GROUPS) assert.ok(html.includes('id="' + spec.group + '"') || html.includes('.id = "' + spec.group + '"'));
});

test("badges show daemon runtime state, not saved enabled flags", async () => {
  const calls = [];
  const h = fakeDoc();
  const api = mod.createRuntimeBadges(h.doc, async (url, opts) => {
    calls.push([url, opts.cache, opts.credentials]);
    if (url === V1_ROUTES.getCapabilities) return json(200, { runtime: RUNTIME });
    return json(200, { hooks: { available: true, host_registered: true, selected_count: 2, last_invocation: "2026-12-15T10:00:00Z" } });
  });
  await api.refresh();
  assert.deepEqual(calls, [["/v1/capabilities", "no-store", "same-origin"], ["/v1/live", "no-store", "same-origin"]]);
  const text = (g) => h.badges(g).children.map((c) => c.textContent);
  assert.deepEqual(text("fwEngineLoopsGroup"), ["Schedule runner: running", "Delegate runner: not set up"]);
  assert.deepEqual(text("settingsAutomationGroup"), ["Timer worker: not running"]);
  assert.deepEqual(text("fwxLimitsGroup"), ["Refill loop: off"]);
  assert.deepEqual(text("settingsEngineSafetyGroup"), ["Host hooks: registered · 2 selected"]);
  assert.equal(h.badges("fwEngineLoopsGroup").children[1].title, RUNTIME.delegates.setup_hint);
  assert.match(h.badges("fwEngineLoopsGroup").children[1].className, /amber/);
  assert.match(h.badges("fwEngineLoopsGroup").children[0].className, /\bok\b/);
  // The summary anchor holds its badges inside; other anchors get a sibling holder.
  assert.equal(h.doc.getElementById("settingsAutomationGroup").children[0].children[0].className, "fw-runtime-badges");
  await api.refresh();
  assert.equal(h.doc.getElementById("fwEngineLoopsGroup").children.length, 2, "refresh reuses the holder");
});

test("an unreachable daemon or unknown hook registration never shows as running", async () => {
  const h = fakeDoc();
  const api = mod.createRuntimeBadges(h.doc, async (url) => {
    if (url === V1_ROUTES.getCapabilities) throw new Error("offline");
    return json(200, { hooks: { available: true, host_registered: null } });
  });
  await api.refresh();
  for (const g of ["fwEngineLoopsGroup", "settingsAutomationGroup", "fwxLimitsGroup"]) {
    assert.deepEqual(h.badges(g).children.map((c) => c.textContent), ["Runtime: unknown"]);
  }
  assert.equal(h.badges("settingsEngineSafetyGroup").children[0].textContent, "Host hooks: unknown");
  const out = mod.badgesFor({ runtime: { schedules: { status: "bogus" } } }, { hooks: { available: true, host_registered: false } });
  assert.equal(out.fwEngineLoopsGroup[0].text, "Schedule runner: unknown");
  assert.equal(out.settingsEngineSafetyGroup[0].text, "Host hooks: not registered");
  assert.deepEqual(mod.badgesFor(null, null).settingsEngineSafetyGroup.map((b) => b.text), ["Host hooks: unknown"]);
});

test("opening the Engine tab refreshes the badges without polling", async () => {
  let n = 0;
  const h = fakeDoc();
  const api = mod.createRuntimeBadges(h.doc, async (url) => { n++; return json(503, {}); });
  api.start();
  await new Promise((r) => setImmediate(r));
  assert.equal(n, 2);
  h.tab.events.click[0]();
  await new Promise((r) => setImmediate(r));
  assert.equal(n, 4);
  assert.doesNotMatch(fs.readFileSync(path.join(__dirname, "../web/assets/runtime_badges.js"), "utf8"), /setInterval/);
});
