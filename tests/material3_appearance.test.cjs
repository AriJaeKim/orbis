"use strict";

const { describe, it } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const syncMod = require("../web/assets/ui_theme_sync.js");

const read = (path) => readFileSync(join(__dirname, "..", path), "utf8").replace(/\r\n/g, "\n");
const webCss = read("web/assets/styles/material3-expressive.css");
const desktopCss = read("desktop/src/components/glass-theme/materialTokens.css");
const { bundle, dashboardPage } = require("./support/web_page.cjs");
const html = dashboardPage();
const picker = read("web/assets/bundles/dashboard/46-target-btn.js");

const ROOT = ':root[data-design-theme="material"]';

/** Color roles declared by the block whose first selector is `selector`. */
function roles(css, selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const block = css.match(new RegExp(`\\n${escaped}(?:,\\n[^{]*)? \\{\\n  color-scheme: (?:dark|light);\\n([^}]*)\\}`));
  assert.ok(block, `missing color block for ${selector}`);
  return Object.fromEntries(
    [...block[1].matchAll(/--md-sys-color-([a-z-]+): (#[0-9a-f]{6});/g)].map((m) => [m[1], m[2]]),
  );
}

/** All --md-sys-color-* role declarations (hex or theme-derived) for `selector`. */
function roleDecls(css, selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const block = css.match(new RegExp(`\\n${escaped}(?:,\\n[^{]*)? \\{\\n  color-scheme: (?:dark|light);\\n([^}]*)\\}`));
  assert.ok(block, `missing color block for ${selector}`);
  return Object.fromEntries(
    [...block[1].matchAll(/--md-sys-color-([a-z-]+): ([^;]+);/g)].map((m) => [m[1], m[2].trim()]),
  );
}

function luminance(hex) {
  const [r, g, b] = [1, 3, 5].map((i) => {
    const c = parseInt(hex.slice(i, i + 2), 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

const SURFACES = [
  "surface", "surface-container-lowest", "surface-container-low",
  "surface-container", "surface-container-high", "surface-container-highest",
];
const ON_PAIRS = [
  ["on-primary", "primary"], ["on-primary-container", "primary-container"],
  ["on-secondary", "secondary"], ["on-secondary-container", "secondary-container"],
  ["on-tertiary", "tertiary"],
];
const ON_SURFACE = ["on-surface", "on-surface-variant", "primary", "error", "success", "warning"];

const MODES = [
  { name: "dark", web: ROOT, desktop: ROOT, min: 4.5 },
  { name: "light", web: `${ROOT}[data-theme="light"]`, desktop: `${ROOT}[data-theme-mode="light"]`, min: 4.5 },
  { name: "high-contrast", web: `${ROOT}[data-theme="high-contrast"]`, desktop: `${ROOT}[data-theme-mode="high-contrast"]`, min: 7 },
];

describe("Material 3 color roles", () => {
  const desktopBase = roleDecls(desktopCss, ROOT);
  for (const mode of MODES) {
    it(`${mode.name}: web fallbacks reach ${mode.min}:1 and desktop derives roles from theme vars`, () => {
      const c = roles(webCss, mode.web);
      const desktopMode = roleDecls(desktopCss, mode.desktop);
      const effectiveDesktop = { ...desktopBase, ...desktopMode };
      for (const role of Object.keys(c)) {
        const value = effectiveDesktop[role];
        assert.ok(value, `desktop missing --md-sys-color-${role} in ${mode.name}`);
        assert.match(value, /(?:var\(|color-mix\()/, `desktop --md-sys-color-${role} must be theme-derived`);
        assert.doesNotMatch(value, /#[0-9a-f]{3,8}\b/i, `desktop --md-sys-color-${role} must not hardcode hex`);
        assert.doesNotMatch(value, /!important/i, `desktop --md-sys-color-${role} must not use !important`);
      }
      const pairs = [...ON_PAIRS, ...SURFACES.flatMap((s) => ON_SURFACE.map((f) => [f, s]))];
      for (const [fg, bg] of pairs) {
        const ratio = contrast(c[fg], c[bg]);
        assert.ok(ratio >= mode.min, `${fg} on ${bg} is ${ratio.toFixed(2)}`);
      }
      assert.equal(new Set(SURFACES.map((s) => c[s])).size >= 5, true, "tonal layers must differ");
    });
  }
});

describe("Material 3 shape, type, motion and blur", () => {
  for (const [name, css] of [["web", webCss], ["desktop", desktopCss]]) {
    it(`${name}: declares the expressive scales and removes blur`, () => {
      assert.match(css, /--md-sys-shape-corner-full: 9999px;/);
      assert.match(css, /--md-sys-shape-corner-extra-large: 28px;/);
      assert.match(css, /--md-sys-shape-corner-medium: 16px;/);
      for (const role of ["display", "headline", "title", "body", "label"]) {
        assert.ok(css.includes(`font: var(--md-sys-typescale-${role})`), `${role} has a type rule`);
      }
      assert.match(css, /--md-sys-motion-easing-emphasized: cubic-bezier\(0\.2, 0, 0, 1\);/);
      assert.match(css, /@media \(prefers-reduced-motion: reduce\) \{[\s\S]*transition: none !important;/);
      assert.match(css, /backdrop-filter: none !important;/);
      assert.doesNotMatch(css, /backdrop-filter:\s*blur/);
      assert.equal(css.split("{").length, css.split("}").length, "balanced braces");
    });
  }
});

it("keeps neutral Map controls and pending states legible in light and dark themes", () => {
  const css = read("web/assets/styles/settings-overhaul.css");
  const pairs = [...css.matchAll(/--fw-neutral-bg: (#[a-f0-9]+);\s*--fw-neutral-text: (#[a-f0-9]+);\s*--fw-neutral-edge: (#[a-f0-9]+);/g)];
  assert.equal(pairs.length, 2);
  for (const [, surface, text, edge] of pairs) {
    assert.ok(contrast(surface, text) >= 4.5);
    assert.ok(contrast(surface, edge) >= 3);
  }
});

describe("Material 3 Web selection", () => {
  it("offers the option, loads the stylesheet and restores it before first paint", () => {
    assert.match(html, /data-design-theme-pick="material"/);
    assert.match(html, /href="assets\/styles\/material3-expressive\.css"/);
    assert.match(bundle("boot-appearance.js"), /dt === "glass" \|\| dt === "material"/);
    assert.match(picker, /DESIGN_THEMES = \["gallery", "instrument", "glass", "material"\]/);
    assert.match(picker, /setAttribute\("data-interface-style", th\)/);
  });

  it("serves the stylesheet from the daemon's embedded assets", () => {
    const embedded = read("rust/crates/fw-daemon/src/web_host_routes/web_ui/embedded_assets.rs");
    assert.match(embedded, /"styles\/material3-expressive\.css"/);
  });

  it("applies a daemon-saved material style and mirrors it to the root attribute", () => {
    const attrs = {};
    const document = {
      documentElement: {
        setAttribute: (k, v) => { attrs[k] = v; },
        getAttribute: (k) => attrs[k] ?? null,
      },
      head: { appendChild() {} },
      getElementById: () => null,
      createElement: () => ({}),
    };
    const state = syncMod.normalizeThemeState({ revision: 1, interface_style: "material" });
    assert.equal(state.interface_style, "material");
    syncMod.applyThemeState(state, { window: {}, document, storage: { setItem() {} } });
    assert.equal(attrs["data-design-theme"], "material");
    assert.equal(attrs["data-interface-style"], "material");
  });

  const fakeDocument = (listeners = []) => ({
    documentElement: { setAttribute() {}, getAttribute: () => null },
    head: { appendChild() {} },
    getElementById: () => null,
    createElement: () => ({}),
    addEventListener: (type, fn, capture) => {
      if (type === "click") listeners.push({ fn, capture: capture === true });
    },
  });
  const reply = (revision, interface_style) => ({
    ok: true,
    json: async () => ({ revision, interface_style }),
  });
  const settled = () => new Promise((resolve) => setImmediate(resolve));

  it("PATCHes the daemon even though the card's own handler stops propagation", async () => {
    const listeners = [];
    const patches = [];
    const bridge = syncMod.createUiThemeController({
      document: fakeDocument(listeners),
      window: {},
      endpoint: "/v1/ui/theme",
      fetch: async (url, init) => {
        if (init.method === "PATCH") patches.push(JSON.parse(init.body));
        return reply(2, "material");
      },
    });
    bridge.start();
    let stopped = false;
    const event = {
      stopPropagation: () => { stopped = true; },
      target: {
        closest: (sel) => sel === "[data-design-theme-pick]"
          ? { getAttribute: () => "material" }
          : null,
      },
    };
    // DOM order: document capture, then the button, then document bubble.
    for (const listener of listeners.filter((l) => l.capture)) listener.fn(event);
    event.stopPropagation();
    if (!stopped) for (const listener of listeners.filter((l) => !l.capture)) listener.fn(event);
    await settled();
    bridge.stop();
    assert.deepEqual(patches, [{ interface_style: "material" }]);
  });

  it("ignores a delayed GET that is older than an applied PATCH", async () => {
    let finishGet;
    const applied = [];
    const bridge = syncMod.createUiThemeController({
      document: {
        ...fakeDocument(),
        documentElement: {
          setAttribute: (k, v) => { if (k === "data-interface-style") applied.push(v); },
          getAttribute: () => null,
        },
      },
      window: {},
      storage: null,
      endpoint: "/v1/ui/theme",
      fetch: (url, init) => init.method === "GET"
        ? new Promise((resolve) => { finishGet = resolve; })
        : Promise.resolve(reply(3, "material")),
    });
    const loading = bridge.syncFromDaemon();
    await bridge.patchDaemon({ interface_style: "material" });
    finishGet(reply(2, "glass"));
    const result = await loading;
    assert.equal(result.applied, false);
    assert.equal(bridge.getLastRevision(), 3);
    assert.deepEqual(applied, ["material"]);
  });

  it("sends rapid Material then Glass PATCHes one at a time, even after a failure", async () => {
    for (const firstFails of [false, true]) {
      const listeners = [];
      const sent = [];
      const finish = [];
      const applied = [];
      const document = fakeDocument(listeners);
      document.documentElement.setAttribute = (k, v) => {
        if (k === "data-interface-style") applied.push(v);
      };
      const bridge = syncMod.createUiThemeController({
        document,
        window: {},
        storage: null,
        endpoint: "/v1/ui/theme",
        fetch: (url, init) => {
          if (init.method !== "PATCH") return Promise.resolve(reply(0, "gallery"));
          sent.push(JSON.parse(init.body).interface_style);
          assert.ok(init.signal instanceof AbortSignal);
          return new Promise((resolve, reject) => { finish.push({ resolve, reject }); });
        },
      });
      bridge.start();
      try {
        for (const style of ["material", "glass"]) {
          listeners[0].fn({
            target: {
              closest: (sel) => sel === "[data-design-theme-pick]"
                ? { getAttribute: () => style }
                : null,
            },
          });
        }
        await settled();
        assert.deepEqual(sent, ["material"], "the second PATCH waits for the first");

        if (firstFails) finish[0].reject(new Error("offline"));
        else finish[0].resolve(reply(1, "material"));
        await settled();
        assert.deepEqual(sent, ["material", "glass"]);

        finish[1].resolve(reply(2, "glass"));
        await settled();
        assert.equal(applied.at(-1), "glass");
        assert.equal(bridge.getLastRevision(), 2);
      } finally {
        bridge.stop(); // a live poll timer would keep a failed run from exiting
      }
    }
  });
});
