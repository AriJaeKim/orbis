const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const read = file => readFileSync(join(__dirname, "..", file), "utf8").replace(/\r\n/g, "\n");
const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");
const quickWins = read("web/assets/webview_quick_wins.js");
const layout = read("web/assets/styles/wave9e-layout.css");
const rules = require("../web/assets/agent_rules_editor.js");

function section(start, end, source = html) {
  const a = source.indexOf(start), b = source.indexOf(end, a);
  assert.ok(a >= 0 && b > a, start);
  return source.slice(a, b);
}

function node(id) {
  const classes = new Set();
  return {
    id, children: [], dataset: {}, listeners: {},
    addEventListener(type, fn) { this.listeners[type] = fn; },
    classList: {
      add(...names) { names.forEach(n => classes.add(n)); },
      remove(...names) { names.forEach(n => classes.delete(n)); },
      contains: name => classes.has(name),
      toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
    },
    style: {
      setProperty(key, v) { this[key] = v; },
      getPropertyValue(key) { return this[key]; },
      removeProperty(key) { delete this[key]; },
    },
    append(...items) { this.children.push(...items); },
    appendChild(item) { item.parentElement = this; this.append(item); },
    replaceChildren() { this.children = []; },
    setAttribute(name, value) { this[name] = value; },
    toggleAttribute(name, value) { this[name] = value; },
    hasAttribute(name) { return !!this[name]; },
    matches() { return false; }, querySelector() { return null; },
  };
}

test("desktop rail and edge opener navigate to Chats and mount inside a modal without changing saved collapse", () => {
  const shell = node("fwChatsShell"), sidebar = node("fwChatsSidebar"), backdrop = node("fwChatsBackdrop");
  const tabOverview = node("tab-overview"), dlg = node("orchPageOverlay");
  const ids = new Map([shell, sidebar, backdrop, tabOverview, dlg].map(el => [el.id, el]));
  shell.appendChild(backdrop);
  shell.appendChild(sidebar);
  const document = {
    body: node("body"), getElementById: id => ids.get(id), createElement: () => node(),
    querySelector: () => ({ insertBefore(el) { ids.set(el.id, el); } }),
  };
  const window = { innerWidth: 1280, switchTab(tab) {
    assert.equal(tab, "chats");
    tabOverview.classList.add("is-active");
  } };
  let saved = "1";
  const localStorage = { getItem: () => saved, setItem(key, v) { saved = v; } };
  vm.runInNewContext(section("  function activeDrawerHost()", "  // 1. Drawer header actions") +
    section("  const shell =", "  // 3. Gemini", quickWins), { window, document, tabOverview, sidebar, backdrop, localStorage });
  const rail = ids.get("orchDeskRailBtn");
  window.__fwOpenLeftDrawer();
  assert.ok(tabOverview.classList.contains("is-active"));
  assert.equal(saved, "0");
  rail.listeners.click();
  assert.equal(saved, "1");
  dlg.open = true;
  rail.listeners.click();
  assert.equal(sidebar.parentElement, dlg);
  assert.equal(backdrop.parentElement, dlg);
  assert.ok(sidebar.classList.contains("is-open"));
  assert.equal(backdrop.hidden, false);
  assert.equal(saved, "1");
  assert.equal(rail["aria-expanded"], "true");
  rail.listeners.click();
  assert.equal(sidebar.parentElement, shell);
  assert.equal(backdrop.hidden, true);
  assert.equal(saved, "1");
  assert.match(layout, /#orchPageOverlay > #fwChatsSidebar \{[^}]*display: flex !important/);
});

function gridHarness() {
  const grid = node("grid");
  grid.classList.add("fw-size-grid");
  const ctx = vm.createContext({ desktop: { matches: true }, GRID_ROW_H: 16, GRID_COLS: 24,
    getGridGaps: () => ({ rowGap: 8 }), sizes: {}, sizeKey: "test", store: { set() {} }, fullEdit: false, grid });
  vm.runInContext(section("  function clampInt(", "  function getGridGaps(") +
    section("  function cardMinCols(", "  function rectsOverlap(") +
    section("  const expandedRects =", "  function installResizeGrid()"), ctx);
  function card(id, row, h, col = 1, w = 24) {
    const el = node(id);
    el.dataset.sizeCard = id;
    el.offsetParent = grid;
    el.offsetHeight = 48;
    ctx.writeCardRect(el, { row, h, col, w, customH: true }, true);
    grid.append(el);
    return el;
  }
  return { card, ctx, sync: () => ctx.syncAutoRowSpans(grid), rect: ctx.readCardRect };
}

test("Settings headings span the grid without reserving a card-sized hole", () => {
  assert.match(html, /\.fw-settings-tier-head\s*\{[^}]*grid-column:\s*1\s*\/\s*-1/);
  const { card, ctx, sync, rect } = gridHarness();
  const heading = card("everyday", 1, 1);
  heading.classList.add("fw-settings-tier-head");
  heading.offsetHeight = 14;
  // A previously saved single-column size must not survive initialization.
  ctx.writeCardRect(heading, { row: 1, col: 9, w: 8, h: 12, customH: true }, false);
  const cards = [1, 9, 17].map(col => card("card" + col, 2, 4, col, 8));
  const advanced = card("advanced", 6, 1);
  advanced.classList.add("fw-settings-tier-head");
  advanced.offsetHeight = 14;
  const next = card("next", 7, 4);
  sync();
  assert.deepEqual({ ...rect(heading) }, { row: 1, col: 1, w: 24, h: 1, customH: false });
  assert.deepEqual(cards.map(el => rect(el).row), [2, 2, 2]);
  assert.equal(rect(advanced).row, 6);
  assert.equal(rect(next).row, 7);
});

test("multiple collapses compact only as far as the tallest overlapping column and restore expanded spans", () => {
  const { card, ctx, sync, rect } = gridHarness();
  const a = card("a", 1, 12, 1, 12), b = card("b", 1, 8, 13, 12), c = card("c", 13, 9);
  const saved = JSON.stringify(ctx.sizes);
  a.classList.add("is-minimized");
  sync();
  assert.equal(rect(a).h, 3);
  assert.equal(rect(c).row, 9);
  b.tagName = "DETAILS"; b.open = false;
  sync();
  assert.equal(rect(c).row, 4);
  a.classList.remove("is-minimized");
  sync();
  assert.equal(rect(a).h, 12);
  assert.equal(rect(c).row, 13);
  b.open = true;
  sync();
  assert.equal(rect(b).h, 8);
  assert.equal(rect(b).customH, true);
  assert.equal(JSON.stringify(ctx.sizes), saved);
});

test("resizing a neighbour while minimized does not persist the compact rows", () => {
  const { card, ctx, sync, rect } = gridHarness();
  const a = card("a", 1, 9), b = card("b", 10, 4);
  a.classList.add("is-minimized");
  a.offsetHeight = 35;
  sync();
  assert.equal(rect(a).h, 2);
  assert.equal(rect(b).row, 3);
  ctx.commitCompactResize(b, ctx.grid, "y", 24, 7);
  assert.equal(ctx.sizes.b.row, 10);
  assert.equal(ctx.sizes.b.h, 7);
  a.classList.remove("is-minimized");
  sync();
  assert.equal(rect(b).row, 10);
  assert.equal(rect(b).h, 7);
});

test("Full Edit starts with the saved layout and keeps deliberate changes across reflow", () => {
  const { card, ctx, sync, rect } = gridHarness();
  const a = card("a", 1, 12), b = card("b", 15, 4);
  a.classList.add("is-minimized");
  sync();
  assert.equal(rect(b).row, 4);
  ctx.fullEdit = true;
  sync();
  assert.equal(rect(b).row, 15);
  ctx.writeCardRect(b, { ...rect(b), row: 18 }, true);
  ctx.fullEdit = false;
  sync();
  a.classList.remove("is-minimized");
  sync();
  assert.equal(rect(b).row, 18);
});

test("Services and Skills keep natural list heights without individual grid spans", () => {
  const install = section("  function installResizeGrid()", "  function initDesktopGrid()");
  const lists = ["fleet-plugins", "fleet-skills"].map(id => ({ c: {
    id, getClientRects: () => [{}], matches: selector => selector.split(", ").includes("#" + id),
    classList: { contains: () => false },
  }, get items() { return [{ el: { offsetWidth: 50 }, id: "row" }]; } }));
  const noop = () => {};
  vm.runInNewContext(install + "\ninstallResizeGrid()", { desktop: { matches: true }, originalInner: new Map(),
    stampIds: noop, keyedContainers: () => lists, document: { getElementById: noop }, applyDetachedPlacements: noop });
  assert.match(layout, /#fleet-plugins\.is-active,\s*#fleet-skills\.is-active \{ gap: 4px/);
});

test("rules diff handles additions, removals, terminal newlines and CRLF re-sync", () => {
  const d = rules.lineDiff("a\nb\nc\n", "a\nB\nc\nd\n");
  assert.deepEqual(d.rows.map(r => r.op + r.text), ["-b", "+B", " c", "+d"]);
  assert.equal(rules.lineDiff("x\n", "x").removed, 1);
  assert.equal(rules.contentForSave("x\r\ny\n", "x\ny\n"), "x\r\ny\n");
  assert.equal(rules.contentForSave("x\r\n", "x\ny\n"), "x\r\ny\r\n");
});

test("editor loads through a scoped session, previews inert text and preserves a conflicted edit", async () => {
  const ids = {};
  const $ = id => ids[id] ??= node(id);
  const document = { getElementById: $, createElement: node };
  const calls = [];
  let denied = true, conflict = true, unavailable = false;
  const loaded = { content: "# Original", bytes: 10, path: "SHARED_AGENT_RULES.md", sha256: "a".repeat(64),
    harnesses: ["gemini", "codex", "claude"].map(harness => ({ harness, status: "source_matches" })) };
  const fetch = async (url, init) => {
    const reply = (status, value) => ({ status, ok: status === 200, json: async () => value });
    if (url === "/v1/file-policy/session") return denied ? reply(401) : reply(200, { bearer: "scoped" });
    assert.equal(init.headers.Authorization, "Bearer scoped");
    assert.equal(url, "/v1/agent-rules");
    calls.push(init);
    if (init.method === "GET") return unavailable ? reply(503, {}) : reply(200, loaded);
    if (conflict) return reply(409, { error: { code: "agent_rules_changed" } });
    return reply(200, { ...loaded, ...JSON.parse(init.body), sync: { ok: false, error: "missing script" } });
  };
  const source = read("web/assets/agent_rules_editor.js");
  const routes = await import("../web/assets/generated/v1-routes.js");
  vm.runInNewContext(source.replace('import("./generated/v1-routes.js")', "routes"), { routes, window: { document }, fetch });
  const reload = $("fwAgentRulesLoad").listeners.click;
  await reload();
  assert.equal(calls.length, 0);
  assert.equal($("fwAgentRulesSave").disabled, true);
  denied = false;
  await reload();
  const text = $("fwAgentRulesContent");
  assert.equal(text.value, loaded.content);
  text.value = "<img src=x>";
  text.listeners.input();
  assert.equal($("fwAgentRulesPreview").textContent, text.value);
  assert.equal($("fwAgentRulesDiff").hidden, false);
  const save = () => $("fwAgentRulesForm").listeners.submit({ preventDefault() {} });
  await save();
  assert.deepEqual(JSON.parse(calls[1].body), { content: text.value, base_sha256: loaded.sha256 });
  assert.equal(text.value, "<img src=x>");
  assert.match($("fwAgentRulesStatus").textContent, /changed on disk/);
  conflict = false;
  await save();
  assert.match($("fwAgentRulesStatus").textContent, /Saved, but sync failed/);
  assert.equal($("fwAgentRulesSave").textContent, "Re-sync");
  loaded.harnesses.forEach(h => { h.status = "in_sync"; });
  await reload();
  assert.equal($("fwAgentRulesBadge").textContent, "In sync");
  unavailable = true;
  await reload();
  assert.match($("fwAgentRulesBadge").textContent, /Stale/);
  assert.equal($("fwAgentRulesHarness").children.length, 0);
  assert.match($("fwAgentRulesStatus").textContent, /503/);
  assert.equal(text.value, loaded.content);
  assert.doesNotMatch(source, /innerHTML/);
  for (const id of Object.keys(ids)) assert.ok(html.includes('id="' + id + '"'), id);
});

test("agent rules editor preserves dirty edits across 401 and resumes clean load after auth recovery", async () => {
  const node = (id) => ({
    id, value: "", textContent: "", className: "", hidden: false, disabled: false, open: true, dataset: {},
    children: [], listeners: {},
    classList: { add() {} },
    addEventListener(type, fn) { this.listeners[type] = fn; },
    append(child) { this.children.push(child); },
    replaceChildren() { this.children = []; },
  });
  const ids = {};
  const $ = id => ids[id] ??= node(id);
  const windowListeners = {};
  const win = {
    document: { getElementById: $, createElement: node },
    addEventListener(type, fn) { windowListeners[type] = fn; },
  };
  let denied = true;
  let putCalls = 0;
  let getCalls = 0;
  const loaded = {
    content: "# Saved", bytes: 7, path: "SHARED_AGENT_RULES.md", sha256: "b".repeat(64),
    harnesses: ["gemini", "codex", "claude"].map(harness => ({ harness, status: "in_sync" })),
  };
  const fetch = async (url, init) => {
    const reply = (status, value) => ({ status, ok: status === 200, json: async () => value });
    if (url === "/v1/file-policy/session") return denied ? reply(401) : reply(200, { bearer: "ok" });
    if (init.method === "GET") { getCalls++; return reply(200, loaded); }
    putCalls++;
    return denied ? reply(401, {}) : reply(200, { ...loaded, ...JSON.parse(init.body), sync: { ok: true } });
  };
  const source = read("web/assets/agent_rules_editor.js");
  const routes = await import("../web/assets/generated/v1-routes.js");
  vm.runInNewContext(source.replace('import("./generated/v1-routes.js")', "routes"), { routes, window: win, fetch });
  await new Promise(r => setImmediate(r));
  await new Promise(r => setImmediate(r));
  assert.match($("fwAgentRulesStatus").textContent, /Sign in required/);
  assert.equal(getCalls, 0);

  // Recovering auth automatically reloads when initial load hit 401 and panel is open & clean.
  denied = false;
  windowListeners["fw:pairing-connected"]();
  await new Promise(r => setImmediate(r));
  await new Promise(r => setImmediate(r));
  assert.equal(getCalls, 1);
  assert.equal($("fwAgentRulesContent").value, "# Saved");

  // Dirty edit hitting 401 on save preserves text and never auto-replays PUT on auth recovery.
  const text = $("fwAgentRulesContent");
  text.value = "# Dirty edit";
  text.listeners.input();
  denied = true;
  await $("fwAgentRulesForm").listeners.submit({ preventDefault() {} });
  assert.equal(text.value, "# Dirty edit");
  assert.match($("fwAgentRulesStatus").textContent, /Session expired.*Unsaved edits are kept/);
  assert.equal($("fwAgentRulesSave").disabled, false);

  denied = false;
  const putsBefore = putCalls;
  windowListeners["fw:pairing-connected"]();
  assert.equal(putCalls, putsBefore, "auth recovery must not silently replay mutating PUT");
  assert.equal(text.value, "# Dirty edit");
  assert.match($("fwAgentRulesStatus").textContent, /Signed in.*Save & sync/);
});

test("rules warnings meet AA on both card backgrounds", () => {
  const css = read("web/assets/styles/agent-rules-editor.css");
  const colors = [...css.matchAll(/--rules-warning: #(\w{6})/g)].map(match => match[1]);
  const cards = [...html.matchAll(/--bg-card: #(\w{6})/g)].map(match => match[1]);
  function luminance(hex) {
    const [r,g,b] = hex.match(/../g).map(part => parseInt(part,16) / 255)
      .map(c => c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4);
    return .2126 * r + .7152 * g + .0722 * b;
  }
  assert.match(css, /data-theme="light".*--rules-warning/);
  for (const i of [0,1]) {
    const a = luminance(colors[i]), b = luminance(cards[i]);
    assert.ok((Math.max(a,b) + .05) / (Math.min(a,b) + .05) >= 4.5);
  }
});
