"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { dashboardPage, rawPage, scriptBlocks } = require("./support/web_page.cjs");

const WEB_DIR = path.join(__dirname, "..", "web");
const NON_EXEC_TYPES = new Set(["importmap", "application/json", "application/ld+json"]);
const EXEC_TYPES = new Set(["", "module", "text/javascript", "application/javascript"]);

function stripHtmlComments(html) {
  return html.replace(/<!--[\s\S]*?-->/g, " ");
}

function parseAttrs(raw) {
  const attrs = new Map();
  const re = /([^\s=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s]+)))?/g;
  for (const [, key, dq, sq, bare] of raw.matchAll(re)) {
    attrs.set(key.toLowerCase(), dq ?? sq ?? bare ?? "");
  }
  return attrs;
}

function normalizeAssetPath(src) {
  return new URL(src, "https://orbis.invalid/").pathname.slice(1);
}

function collectCssFiles(dir, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) collectCssFiles(full, out);
    else if (entry.isFile() && entry.name.endsWith(".css")) out.push(full);
  }
  return out;
}

test("web/index.html has zero parser-blocking external <script src> tags", () => {
  const page = stripHtmlComments(rawPage());
  const blocking = [];
  const inlineExecutable = [];
  const asyncExternal = [];
  let deferredClassic = 0;
  let modules = 0;

  for (const [rawAttrs, body] of scriptBlocks(page)) {
    const attrs = parseAttrs(rawAttrs);
    const type = (attrs.get("type") || "").trim().toLowerCase();
    if (NON_EXEC_TYPES.has(type)) continue;
    assert.ok(EXEC_TYPES.has(type), "unexpected script type: " + type);
    const src = attrs.get("src");
    if (src === undefined) {
      if (body.trim()) inlineExecutable.push(rawAttrs.trim() || "<script>");
      continue;
    }
    if (attrs.has("async")) asyncExternal.push(src);
    if (type === "module") {
      modules += 1;
    } else if (attrs.has("defer")) {
      deferredClassic += 1;
    } else {
      blocking.push(src);
    }
  }

  assert.deepEqual(blocking, [], "found parser-blocking external <script src> tags");
  assert.deepEqual(asyncExternal, [], "external scripts must not use unordered async");
  assert.deepEqual(inlineExecutable, [], "inline executable scripts cannot race deferred globals");
  assert.ok(deferredClassic >= 152, "expected all classic external scripts to carry defer");
  assert.ok(modules >= 1, "expected deferred ES module script(s)");
});

test("deferred scripts execute in exact HTML-spec document order across dependencies", () => {
  const page = rawPage();
  const templates = /<template data-fw-runtime>([\s\S]*?)<\/template>/g;
  const coldHtml = stripHtmlComments(page.replace(templates, ""));
  const runtimeHtml = stripHtmlComments([...page.matchAll(templates)].map(m => m[1]).join("\n"));

  const extractClassicOrder = html => {
    const sync = [];
    const deferred = [];
    for (const [rawAttrs] of scriptBlocks(html)) {
      const attrs = parseAttrs(rawAttrs);
      const type = (attrs.get("type") || "").trim().toLowerCase();
      if (NON_EXEC_TYPES.has(type) || type === "module" || !attrs.has("src")) continue;
      const name = normalizeAssetPath(attrs.get("src"));
      if (attrs.has("defer")) deferred.push(name);
      else sync.push(name);
    }
    return { sync, deferred };
  };

  const cold = extractClassicOrder(coldHtml);
  const runtime = extractClassicOrder(runtimeHtml);
  assert.deepEqual(cold.sync, []);
  assert.deepEqual(cold.deferred, ["assets/bundles/boot-appearance.js"]);
  assert.deepEqual(runtime.sync, []);

  const order = [...cold.deferred, ...runtime.deferred];
  const indexOf = name => {
    const idx = order.indexOf(name);
    assert.notEqual(idx, -1, "missing expected deferred script: " + name);
    return idx;
  };
  const assertChain = (...chain) => {
    for (let i = 1; i < chain.length; i++) {
      assert.ok(indexOf(chain[i - 1]) < indexOf(chain[i]), `${chain[i - 1]} -> ${chain[i]}`);
    }
  };

  assertChain(
    "assets/bundles/boot-appearance.js",
    "assets/boot_requests.js",
    "assets/bundles/network.js",
    "assets/dom_helpers.js",
    "assets/connect_guide.js",
    "auth_gate.js",
    "assets/bundles/visible-timers.js",
    "assets/bundles/scale-boot.js",
    "assets/state_classes.js",
    "assets/bundles/dashboard.js",
    "assets/remote_access_status.js",
  );
  assertChain("assets/dom_helpers.js", "assets/ai_routing.js", "assets/operator_panel.js");
  assertChain("assets/bundles/visible-timers.js", "assets/peer_nodes.js", "assets/ui_theme_sync.js");
  assertChain(
    "assets/event_stream_cursor.js",
    "assets/multitab_sse_mux.js",
    "assets/delegate_events.js",
    "assets/bundles/thread-inspector.js",
  );
  assertChain("assets/operator_panel.js", "assets/pr_watch_panel.js", "assets/restart_panel.js");
  assertChain("assets/slash_score.js", "assets/command_palette.js");
  assertChain("assets/eight_item_polish.js", "assets/settings_sections.js");
});

test("dashboard stylesheets and assembled page CSS contain zero :has() rules", () => {
  const inlineStyles = (dashboardPage().match(/<style\b[^>]*>[\s\S]*?<\/style>/gi) || [])
    .map((block, idx) => [`index.html#style-${idx}`, block]);
  const cssFiles = [
    ...collectCssFiles(path.join(WEB_DIR, "assets", "styles")),
    ...collectCssFiles(path.join(WEB_DIR, "assets", "bundles")),
  ].map(file => [path.relative(WEB_DIR, file).replace(/\\/g, "/"), fs.readFileSync(file, "utf8")]);

  const offenders = [];
  for (const [name, source] of [...inlineStyles, ...cssFiles]) {
    const clean = source.replace(/\/\*[\s\S]*?\*\//g, "");
    if (/:has\(/.test(clean)) offenders.push(name);
  }
  assert.deepEqual(offenders, []);
});
