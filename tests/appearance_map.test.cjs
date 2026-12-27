"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");
const read = (file) => fs.readFileSync(path.join(__dirname, "../web/assets", file), "utf8");
const theme = require("../web/assets/ui_theme_sync.js");

test("all four themes set the canonical root and v0.8 mirror even with a legacy hook", () => {
  const css = read("styles/settings-overhaul.css");
  for (const style of ["glass", "gallery", "instrument", "material"]) {
    const attrs = {};
    const document = {
      documentElement: { setAttribute: (key, value) => { attrs[key] = value; } },
      head: { appendChild() {} }, createElement: () => ({}), getElementById: () => null,
    };
    const window = { __fwApplyDesignTheme(value) { attrs["data-interface-style"] = value; } };
    theme.applyThemeState({ interface_style: style }, { window, document, storage: null });
    assert.equal(attrs["data-design-theme"], style);
    assert.equal(attrs["data-interface-style"], style);
    assert.ok(css.includes('[data-design-theme="' + style + '"] { --fw-control-radius:'));
  }
  for (const size of [1, 2, 3, 4, 6]) assert.ok(css.includes("--fw-space-" + size + ": " + size * 4 + "px"));
  const surfaces = read("bundles/dashboard/25.css");
  assert.doesNotMatch(surfaces, /data-fw-style/);
  assert.doesNotMatch(surfaces, /data-fw-surface="(?:transparent|ultra_clear)"\]\s/);
  assert.match(surfaces, /\[data-fw-surface="transparent"\]\[data-design-theme="glass"\]/);
});

test("queue, quota and gate loading badges are neutral until a known reading", () => {
  const source = read("bundles/dashboard/46-target-btn.js");
  const snippet = source.slice(source.indexOf("// These legacy badges"), source.indexOf("// Switchable Design"));
  const nodes = new Map();
  const observers = [];
  const $ = (id) => {
    const tag = { textContent: "LOADING…", toggleAttribute(key, value) { this[key] = value; } };
    nodes.set(id, tag);
    return tag;
  };
  class MutationObserver {
    constructor(fn) { observers.push(fn); }
    observe() {}
  }
  vm.runInNewContext(snippet, { $, MutationObserver });
  assert.equal(nodes.size, 3);
  for (const [id, tag] of nodes) {
    assert.ok(read("styles/settings-overhaul.css").includes("#" + id));
    assert.equal(tag["data-fw-measured"], false);
    tag.textContent = "IDLE · 2 Q";
    observers.forEach((fn) => fn());
    assert.equal(tag["data-fw-measured"], true);
    tag.textContent = "Claude unknown";
    observers.forEach((fn) => fn());
    assert.equal(tag["data-fw-measured"], false);
  }
});

function visualizer() {
  const attrs = new Map();
  const events = {};
  const active = [];
  let mount;
  const modes = [];
  function element() {
    const classes = new Set();
    return {
      dataset: {}, offsetParent: null,
      classList: {
        toggle: (key, value) => value ? classes.add(key) : classes.delete(key),
        contains: (key) => classes.has(key),
      },
      addEventListener() {}, setAttribute() {}, insertBefore() {}, appendChild() {}, querySelectorAll: () => [],
    };
  }
  const panel = element();
  panel.classList.toggle("is-active", true);
  const nodes = {
    "orb-stage-wrap": { ...element(), appendChild(node) { mount = node; } },
    orbStageShell: element(), "tab-constellation": panel,
    "orb-svg-fallback-stage": element(), "orb-title-bar": element(),
    fw5VizModeSelect: { ...element(), options: ["2d", "3d", "flashy", "graph"].map(value => ({ value })) },
  };
  for (const mode of ["2d", "3d", "flashy"]) nodes["orb-mode-" + mode] = { click: () => modes.push(mode) };
  const media = { matches: false, addEventListener(_, fn) { events.motion = fn; } };
  const window = {
    __fwOrbit: { setActive: value => active.push(value), isFallbackVisible: () => events.fallback },
    addEventListener() {}, matchMedia: () => media,
  };
  const document = {
    readyState: "complete", addEventListener() {}, getElementById: id => nodes[id],
    createElement: element, querySelectorAll: () => [],
  };
  const localStorage = { getItem: key => attrs.get(key) ?? null, setItem: (key, val) => attrs.set(key, val) };
  class MutationObserver {
    constructor(fn) { events.webgl = fn; }
    observe() {}
  }
  const context = vm.createContext({ window, document, localStorage, MutationObserver,
    console: { warn: (_, err) => { throw err; } } });
  for (const file of ["fleet_graph.js", "fleet_visualizer.js"]) vm.runInContext(read(file), context);
  return { api: window.fwUxW3, attrs, media, events, active, modes, mount, options: nodes.fw5VizModeSelect.options };
}

test("Map follows reduced motion and WebGL fallback without replacing the requested Orbit", () => {
  const { api, attrs, media, events, active, modes, mount, options } = visualizer();
  assert.equal(mount.innerHTML, undefined);
  api.setViz("flashy", true);
  media.matches = true;
  events.motion();
  assert.equal(api.state().viz, "2d");
  assert.equal(modes.at(-1), "2d");
  assert.equal(options[1].disabled, true);
  assert.equal(attrs.get("fw_viz_mode_v1"), '"flashy"');
  media.matches = false;
  events.motion();
  assert.equal(api.state().viz, "flashy");
  events.fallback = true;
  events.webgl();
  assert.equal(api.state().viz, "2d");
  api.setViz("graph", true);
  assert.match(mount.innerHTML, /fwxGraphSvg/);
  assert.equal(options[3].textContent, "Topology");
  assert.equal(active.at(-1), false);
  assert.equal(api.state().viz, "graph");
  events.fallback = false;
  events.webgl();
  assert.equal(options[1].disabled, false);
  assert.equal(api.state().viz, "graph");
  api.setViz("2d", true);
  assert.equal(active.at(-1), true);
});

test("missing provider, service and RAG status stay unknown", () => {
  const { api } = visualizer();
  const { nodes } = api.buildGraphModel({
    providers: { claude: {}, codex: { ok: true }, gemini: { ok: false } },
    services: { ollama: {} }, rag_server: {},
  });
  const status = id => nodes.find(node => node.id === id).status;
  assert.equal(status("prov-claude"), "unknown");
  assert.equal(status("prov-ollama"), "unknown");
  assert.equal(status("rag"), "unknown");
  assert.equal(status("prov-codex"), "up");
  assert.equal(status("prov-gemini"), "down");
});
