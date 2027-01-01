"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const path = require("node:path");
const { bundle, rawPage, scriptBlocks } = require("./support/web_page.cjs");

function withoutComments(html) {
  const parts = [];
  let cursor = 0;
  for (let start; (start = html.indexOf("<!--", cursor)) !== -1;) {
    const end = html.indexOf("-->", start + 4);
    assert.notEqual(end, -1, "unterminated HTML comment");
    parts.push(html.slice(cursor, start));
    cursor = end + 3;
  }
  parts.push(html.slice(cursor));
  return parts.join(" "); // Keep markup fragments on opposite sides separate.
}

function loadScripts(html, read = name => fs.readFileSync(path.join(__dirname, "../web", name), "utf8")) {
  const sync = [], deferred = [], modules = [], seen = new Set();
  const checkedRead = name => {
    const code = read(name);
    assert.ok(code.trim(), "empty script or bundle part: " + name);
    return code;
  };
  for (const [attrs, inline] of scriptBlocks(withoutComments(html))) {
    const attributes = new Map();
    for (const [, key, double, single, bare] of attrs.matchAll(/([^\s=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s]+)))?/g)) {
      attributes.set(key.toLowerCase(), double ?? single ?? bare ?? "");
    }
    const type = attributes.get("type")?.trim().toLowerCase() || "";
    if (["importmap", "application/json", "application/ld+json"].includes(type)) continue;
    assert.ok(["", "module", "text/javascript", "application/javascript"].includes(type), "unsupported script type: " + type);
    const src = attributes.get("src");
    let name = "inline-" + sync.length, code = inline;
    if (src !== undefined) {
      assert.match(src, /^(?!\/\/)\/?[^:?#]+(?:[?#].*)?$/, "expected a local script: " + src);
      name = new URL(src, "https://example.invalid/").pathname.slice(1);
      assert.ok(!seen.has(name), "duplicate script: " + name);
      seen.add(name);
      code = name.startsWith("assets/bundles/") ? bundle(name.slice("assets/bundles/".length), checkedRead) : checkedRead(name);
    }
    assert.ok(code.trim(), "empty script: " + name);
    if (src || type === "module") assert.ok(!attributes.has("async"), "unordered async script: " + name);
    if (type === "module") modules.push({ name, code });
    else if (src && attributes.has("defer")) deferred.push({ name, code });
    else sync.push({ name, code });
  }
  return { classic: [...sync, ...deferred], modules };
}

// Pin both the load edges and the callable API, including lexical-only timer bindings.
const contracts = [
  ["bundles/network.js", ["fwPanelRead", "fwOnReconnect", "fwAfterPaint"], ["bundles/dashboard.js", "delegate_events.js"]],
  ["bundles/visible-timers.js", ["fwVisibleInterval", "fwStopInterval", "fwOnResume"],
    ["bundles/dashboard.js", "peer_nodes.js", "ui_theme_sync.js"]],
  ["event_stream_cursor.js", ["fwEventCursor.create"], ["delegate_events.js"]],
  ["multitab_sse_mux.js", ["FW_MULTITAB_SSE_MUX.connect"], ["delegate_events.js"]],
  ["delegate_events.js", ["fwDelegateEvents.connect", "fwDelegateEvents.beginListRead"],
    ["bundles/thread-inspector.js", "bundles/console-polish.js"]],
  ["operator_panel.js", ["FWOperatorPanel.mount", "FWOperatorPanel.request", "FWOperatorPanel.prWatchBody",
    "FWOperatorPanel.el", "FWOperatorPanel.button"],
    ["pr_watch_panel.js", "x_watch_panel.js", "restart_panel.js"]],
  ["slash_score.js", ["fwSlashScore.rankSlash", "fwSlashScore.slashTier"], ["command_palette.js"]],
];

function verifyClassic(scripts, edges) {
  const names = scripts.map(script => script.name);
  const producers = new Map();
  for (const [producer, hooks, consumers] of edges) {
    const index = names.indexOf("assets/" + producer);
    assert.notEqual(index, -1, "missing classic producer: " + producer);
    for (const consumer of consumers) {
      assert.ok(index < names.indexOf("assets/" + consumer), producer + " must load before " + consumer);
    }
    producers.set(index, hooks);
  }

  const context = vm.createContext();
  vm.runInContext("globalThis.window = globalThis; globalThis.document = { addEventListener() {} };", context);
  for (const [index, { name, code }] of scripts.entries()) {
    const hooks = producers.get(index);
    // V8 instantiates all global declarations before the first statement. For scripts
    // that need the full DOM, stop there without wrapping them in a new scope.
    if (!hooks) {
      try {
        vm.runInContext("throw null;\n" + code, context, { filename: name, lineOffset: -1 });
      } catch (error) {
        if (error !== null) throw error;
      }
      continue;
    }
    vm.runInContext(code, context, { filename: name, timeout: 1000 });
    for (const hook of hooks) {
      assert.equal(vm.runInContext("typeof " + hook, context, { filename: name }), "function", name + " must provide " + hook);
    }
  }
}

test("dashboard scripts resolve once and classic globals are available in browser order", t => {
  const page = rawPage();
  // The parser runs the entry before the dashboard can activate its templates.
  const shells = /<template data-fw-runtime>([\s\S]*?)<\/template>/g;
  const boot = loadScripts(page.replace(shells, ""));
  const runtime = loadScripts([...page.matchAll(shells)].map(m => m[1]).join("\n"));
  const classic = [...boot.classic, ...runtime.classic];
  const modules = [...boot.modules, ...runtime.modules];
  const names = [...classic, ...modules].map(s => s.name);
  assert.equal(new Set(names).size, names.length, "duplicate across boot and runtime");
  assert.deepEqual(boot.classic.map(s => s.name), ["assets/bundles/boot-appearance.js"]);
  t.diagnostic("Classic scripts: " + classic.length + ", modules: " + modules.length);
  verifyClassic(classic, contracts);
});

test("defer applies to external classics only, and modules have separate scope", () => {
  const html = '<script defer src="/a.js"></script><script type="module" src="m.js"></script>' +
    '<script defer>const local = 1;</script><script src="b.js"></script><script defer src="c.js"></script>';
  assert.equal(loadScripts("<scr<!-- gap -->ipt>x</script><!-- <script>y</script> -->").classic.length, 0);
  assert.throws(() => loadScripts("<!--"), /unterminated HTML comment/);
  const { classic, modules } = loadScripts(html, () => "void 0");
  assert.deepEqual(classic.map(s => s.name), ["inline-0", "b.js", "a.js", "c.js"]);
  assert.deepEqual(modules.map(s => s.name), ["m.js"]);
  assert.throws(() => loadScripts(html + '<script src="./a.js?v=2"></script>', () => "void 0"), /duplicate script/);
  assert.throws(() => loadScripts(html, () => " "), /empty script/);
});

test("the shared realm rejects global redeclarations but allows nested names", () => {
  const first = { name: "first.js", code: "const { shared } = {};" };
  verifyClassic([first, { name: "local.js", code: "{ let shared; }" }], []);
  for (const code of ["const shared = 1;", "let shared;", "class shared {}"]) {
    assert.throws(() => verifyClassic([first, { name: "second.js", code }], []), /already been declared/);
  }
});

test("a deferred producer or renamed hook fails the contract", () => {
  const edge = [["a.js", ["start"], ["b.js"]]];
  const html = '<script defer src="assets/a.js"></script><script src="assets/b.js"></script>';
  const { classic } = loadScripts(html, () => "function renamed() {}");
  assert.throws(() => verifyClassic(classic, edge), /must load before/);
  assert.throws(() => verifyClassic(classic.reverse(), edge), /must provide start/);
});
