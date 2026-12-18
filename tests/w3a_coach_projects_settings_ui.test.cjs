"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.resolve(__dirname, "..");
const HTML = fs.readFileSync(path.join(ROOT, "web", "index.html"), "utf8");
const { V1_ROUTES } = require(path.join(ROOT, "web", "assets", "generated", "v1-routes.js"));
const mcpPanel = require(path.join(ROOT, "web", "assets", "mcp_servers_panel.js"));

test("W3-A Coach Loop gates: static HTML is neutral unknown and pollCoach renders authoritative readings", async () => {
  const rowMatch = HTML.match(/id="fwCoachGatesRow">([\s\S]*?)<\/div>/);
  assert.ok(rowMatch, "#fwCoachGatesRow must exist");
  assert.doesNotMatch(rowMatch[1], /class="tag ok mono"/, "no static green gate tags in initial HTML");
  assert.doesNotMatch(rowMatch[1], /eval_gate|secret_redactor|crash_recovery/, "no hardcoded PR-number gate tags");
  assert.match(rowMatch[1], /mode: unknown/);

  const source = HTML.match(/\(function initFleetCoachLoopCard\(\)[\s\S]*?\}\)\(\);/)[0];
  const elements = {};
  let poll;
  const makeNode = (id) => ({
    id,
    className: "",
    textContent: "",
    children: [],
    addEventListener(name, fn) { this[name] = fn; },
    replaceChildren(...nodes) { this.children = [...nodes]; },
    appendChild(node) { this.children.push(node); },
  });
  const document = {
    getElementById(id) { return (elements[id] ??= makeNode(id)); },
    createElement(tag) { return makeNode(tag); },
  };
  let nextPayload = {
    coach_loop: {
      enabled: true,
      mode: "closed_loop",
      closed_loop: true,
      tick_enabled: true,
      refresh_enabled: false,
      lessons_available: true,
      tick_state: "active",
      last_outcome: "success",
      active_count: 2,
      approved_count: 1,
      pending_l2_count: 0,
    },
  };
  const fetch = async () => ({ ok: true, json: async () => nextPayload });
  vm.runInNewContext(source, {
    fetch,
    document,
    window: { addEventListener() {}, fwOnReconnect() {} },
    AbortController,
    clearTimeout,
    fwPanelReadsInvalidate() {},
    fwPanelRead: async (p) => ({ data: await (await fetch(p)).json() }),
    setTimeout(fn) { poll ??= fn; },
    fwVisibleInterval() {},
  });

  await poll();
  const labels = elements.fwCoachGatesRow.children.map((n) => [n.textContent, n.className]);
  assert.deepEqual(labels, [
    ["mode: closed_loop", "tag ok mono"],
    ["auto_tick: on", "tag ok mono"],
    ["auto_refresh: off", "tag mono"],
    ["lessons_store: ready", "tag ok mono"],
  ]);

  nextPayload = { coach_loop: { lessons_available: false } };
  await poll();
  const unknownLabels = elements.fwCoachGatesRow.children.map((n) => [n.textContent, n.className]);
  assert.deepEqual(unknownLabels, [
    ["mode: unknown", "tag mono"],
    ["auto_tick: unknown", "tag mono"],
    ["auto_refresh: unknown", "tag mono"],
    ["lessons_store: unknown", "tag mono"],
  ]);
});

test("W3-A Project Milestones: bound to real p.timeline keyed by p.id with zero fake demo defaults", () => {
  assert.doesNotMatch(HTML, /fw_project_milestones_v1/, "fake milestone localStorage key removed");
  assert.doesNotMatch(HTML, /function initProjectMilestones\b/, "fake standalone milestone widget removed");
  assert.doesNotMatch(HTML, /ms-web-1|ms-api-1/, "fake sample-web/api-service demo milestones removed");
  assert.match(HTML, /id="fwProjMsProgressTag">0\/0 Done<\/span>/);
  assert.match(HTML, /if \(msCard\) msCard\.dataset\.projectId = p\.id;/);
  assert.match(HTML, /const msAddBtn = byId\("fwProjMsAddBtn"\);/);
});

test("W3-A Generated routes & /v1/hook-modules/toggle: explicit V1_ROUTES imports and zero /api/hooks/toggle", () => {
  for (const rel of [
    "web/assets/hooks_loops_controller.js",
    "web/assets/settings_persistence_bridge.js",
    "web/assets/project_orchestrator.js",
    "web/assets/remote_access_status.js",
  ]) {
    const src = fs.readFileSync(path.join(ROOT, rel), "utf8");
    assert.match(src, /const\s*\{\s*V1_ROUTES\s*\}\s*=\s*[\s\S]*?import\("\.\/generated\/v1-routes\.js"\)/, rel + " must explicitly import V1_ROUTES");
  }
  const hooksSrc = fs.readFileSync(path.join(ROOT, "web/assets/hooks_loops_controller.js"), "utf8");
  assert.doesNotMatch(hooksSrc, /\/api\/hooks\/toggle/, "hooks_loops_controller.js must not use /api/hooks/toggle");
  assert.match(hooksSrc, /postHookModulesToggle/, "hooks_loops_controller.js must use V1_ROUTES.postHookModulesToggle");
  assert.doesNotMatch(HTML, /\/api\/hooks\/toggle/, "web/index.html must not contain /api/hooks/toggle");
  assert.match(HTML, /V1_ROUTES\.postHookModulesToggle/, "web/index.html must use V1_ROUTES.postHookModulesToggle");
  assert.equal(V1_ROUTES.postHookModulesToggle, "/v1/hook-modules/toggle");
});

test("W3-A Settings UX: auth_init_card refreshes fwRemoteAccess, MCP edit preserves fields & shows notice, config_error & updater {}", async () => {
  // 1. auth_init_card.js calls window.fwRemoteAccess?.refresh()
  const authSrc = fs.readFileSync(path.join(ROOT, "web/assets/auth_init_card.js"), "utf8");
  assert.match(authSrc, /window\.fwRemoteAccess\?\.refresh\(\);/);

  // 2. MCP edit preserves command/args/url when provided and shows #mcpEditNotice
  assert.match(HTML, /id="mcpEditNotice"/);
  const byIdMap = new Map();
  const mk = (id) => {
    const el = {
      id,
      value: "",
      checked: false,
      disabled: false,
      hidden: true,
      readOnly: false,
      inert: false,
      textContent: "",
      dataset: {},
      children: [],
      listeners: {},
      append(...n) { this.children.push(...n); },
      replaceChildren(...n) { this.children = [...n]; },
      addEventListener(t, fn) { (this.listeners[t] ??= []).push(fn); },
      focus() {},
      querySelectorAll() { return []; },
    };
    byIdMap.set(id, el);
    return el;
  };
  const panel = mk("mcpServersPanel");
  const form = mk("mcpForm");
  form.elements = {
    serverName: mk("fName"),
    transport: Object.assign(mk("fTr"), { value: "stdio" }),
    command: mk("fCmd"),
    args: mk("fArgs"),
    url: mk("fUrl"),
    headers: mk("fHdr"),
    env: mk("fEnv"),
    enabled: mk("fEn"),
  };
  const notice = mk("mcpEditNotice");
  mk("mcpStatus");
  const listEl = mk("mcpList");
  mk("mcpAdd");
  mk("mcpLoad");
  mk("mcpConnect");
  mk("mcpBearer");
  mk("mcpStdioFields");
  mk("mcpRemoteFields");
  mk("mcpCancel");
  const doc = {
    getElementById: (id) => byIdMap.get(id) || null,
    createElement: (tag) => mk(tag + "-" + Math.random()),
  };
  const ctrl = mcpPanel.setup({
    document: doc,
    host: "127.0.0.1",
    routes: V1_ROUTES,
    fetch: async () => ({
      ok: true,
      status: 200,
      json: async () => ({
        servers: [{
          name: "my-mcp",
          target: "codex",
          transport: "stdio",
          command: "npx",
          args: ["-y", "@org/pkg"],
          env: { API_KEY: "***" },
          enabled: true,
        }],
        errors: [],
      }),
    }),
  });
  await ctrl.load();
  const editBtn = listEl.children[0].children.find((n) => n.textContent === "Edit");
  assert.ok(editBtn, "Edit button rendered");
  editBtn.listeners.click[0]();
  assert.equal(form.elements.command.value, "npx");
  assert.equal(form.elements.args.value, "-y\n@org/pkg");
  assert.equal(form.elements.env.value, "API_KEY=***");
  assert.equal(notice.hidden, false);
  assert.match(notice.textContent, /Editing my-mcp \(codex\)/);
  assert.match(notice.textContent, /keep \*\*\* in env or header lines/);

  // 3. #fwxRefillStatus surfaces config_error instead of "Refill disabled"
  assert.match(HTML, /const refillConfigError = refillSource === "config_error" \|\| refillDispatch === "config_error";/);
  assert.match(HTML, /Refill config_error/);
  assert.match(HTML, /Refill status unknown/);

  // 4. Updater removal sends {} instead of { confirm: true }
  const removeCall = HTML.match(/apiJson\("\/v1\/updater\/remove"[^\n]+/);
  assert.ok(removeCall, "updater remove call exists");
  assert.match(removeCall[0], /body: JSON\.stringify\(\{\}\)/);
  assert.doesNotMatch(removeCall[0], /confirm:\s*true/);
});

test("W3-A Complex Mode: optional 'Create technical spec first' toggle persists and prefixes only in Complex mode", () => {
  assert.match(HTML, /:root:not\(\[data-mode="complex"\]\) \.complex-only \{ display: none !important; \}/);
  assert.match(HTML, /id="composerTechSpecWrap"[\s\S]*?id="composerTechSpecToggle"[\s\S]*?Create technical spec first/);

  const source = HTML.match(/\(function initComplexTechSpecFirst\(\)[\s\S]*?\}\)\(\);/)[0];
  const store = new Map();
  const listeners = {};
  const attrs = new Map();
  const classes = new Set();
  const box = {
    checked: false,
    setAttribute(k, v) { attrs.set(k, v); },
    addEventListener(t, fn) { listeners[t] = fn; },
  };
  const wrap = {
    classList: {
      toggle(c, on) { if (on) classes.add(c); else classes.delete(c); },
    },
  };
  let mode = "default";
  const win = {};
  vm.runInNewContext(source, {
    $: (id) => (id === "composerTechSpecToggle" ? box : id === "composerTechSpecWrap" ? wrap : null),
    localStorage: {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => store.set(k, String(v)),
    },
    document: { documentElement: { getAttribute: () => mode } },
    window: win,
  });

  const api = win.fwComplexTechSpecFirst;
  assert.ok(api, "window.fwComplexTechSpecFirst exposed");
  assert.equal(api.getPreference(), false);
  assert.equal(api.applyPrefix("Build auth flow", "complex"), "Build auth flow");

  box.checked = true;
  listeners.change();
  assert.equal(store.get(api.STORAGE_KEY), "1");
  assert.equal(api.getPreference(), true);
  assert.equal(classes.has("is-on"), true);

  // Non-complex modes never get the prefix even when preference is saved on
  for (const m of ["default", "vibe", "engineer"]) {
    mode = m;
    assert.equal(api.isEnabled(), false);
    assert.equal(api.applyPrefix("Build auth flow", m), "Build auth flow");
  }

  // Complex mode gets the prefix cleanly and idempotently
  mode = "complex";
  assert.equal(api.isEnabled(), true);
  const prefixed = api.applyPrefix("Build auth flow", "complex");
  assert.ok(prefixed.startsWith(api.PREFIX));
  assert.ok(prefixed.endsWith("Build auth flow"));
  assert.equal(api.applyPrefix(prefixed, "complex"), prefixed, "prefix must not double-apply");
});
