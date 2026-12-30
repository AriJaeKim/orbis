"use strict";

const { describe, it } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");
const read = (rel) => fs.readFileSync(path.join(ROOT, rel), "utf8");
const readLf = (rel) => read(rel).replace(/\r\n/g, "\n");

function walkCss(dir) {
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...walkCss(full));
    else if (entry.name.endsWith(".css")) out.push(full);
  }
  return out.sort();
}

function luminance(hex) {
  const clean = hex.replace(/^#/, "");
  const [r, g, b] = [0, 2, 4].map((i) => {
    const c = parseInt(clean.slice(i, i + 2), 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

function loadThemeRuntime() {
  const props = new Map();
  const attrs = new Map();
  const rootEl = {
    style: { setProperty: (k, v) => props.set(k, v) },
    getAttribute: (k) => attrs.get(k) ?? null,
    setAttribute: (k, v) => attrs.set(k, v),
  };
  const noop = () => {};
  const ctx = vm.createContext({
    document: {
      documentElement: rootEl,
      querySelectorAll: () => [],
    },
    window: {
      localStorage: { getItem: () => null, setItem: noop },
      requestAnimationFrame: noop,
    },
    state: { themeId: "obsidian", theme: "dark", mode: "default", backgroundStyle: "solid" },
    prefsHydrating: true,
    orbitEngine: null,
    $: () => null,
    normalizePrefThemeId: (id) => String(id || "").trim().toLowerCase(),
    normalizePrefMode: (m) => m || "default",
    normalizeBgStyle: (s) => s || "solid",
    saveLivePrefs: noop,
    showToast: noop,
    escapeHtml: (s) => String(s),
    MODE_LABELS: { default: "Default" },
    MODE_DESCRIPTIONS: { default: "" },
    WALLPAPER_MAX_BYTES: 2 * 1024 * 1024,
    WALLPAPER_STORAGE_KEY: "fw.wp",
  });
  for (const rel of [
    "web/assets/bundles/dashboard/13-apply-mode.js",
    "web/assets/bundles/dashboard/14-apply-theme-palette-vars.js",
    "web/assets/bundles/dashboard/15-synthesize-vibe-theme.js",
  ]) {
    vm.runInContext(readLf(rel), ctx, { filename: rel });
  }
  return { ctx, props, attrs };
}

describe("Web psychagogic themes across all 4 UI styles", () => {
  const materialCss = readLf("web/assets/styles/material3-expressive.css");
  const w5Css = readLf("web/assets/bundles/w5/01.css");
  const w5PresetsCss = readLf("web/assets/bundles/w5/02.css");
  const projectsCss = readLf("web/assets/styles/projects-overhaul.css");
  const uxPolishCss = readLf("web/assets/styles/ux-polish-wave.css");
  const parityBCss = readLf("web/assets/styles/theme-surface-parity-20261211-b.css");

  it("removes all !important overrides on CSS custom properties across web stylesheets", () => {
    for (const file of walkCss(path.join(ROOT, "web", "assets"))) {
      const text = fs.readFileSync(file, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
      const rel = path.relative(ROOT, file).replace(/\\/g, "/");
      const bad = [...text.matchAll(/^\s*(--[a-zA-Z0-9_-]+)\s*:[^;{}]*!important/gm)].map((m) => m[1]);
      assert.deepEqual(bad, [], `${rel} must not use !important on custom properties`);
    }
  });

  it("derives Material 3 surfaces and components from active theme variables without hardcoded purple washout", () => {
    assert.match(materialCss, /--fw-surface-shell:\s*color-mix\(in srgb,\s*var\(--bg-shell,/);
    assert.match(materialCss, /--fw-surface-card:\s*color-mix\(in srgb,\s*var\(--bg-card,/);
    assert.match(materialCss, /--fw-surface-raised:\s*color-mix\(in srgb,\s*var\(--bg-raised,/);
    assert.match(materialCss, /:root\[data-design-theme="material"\]:is\(\[data-fw-surface="transparent"\], \[data-fw-surface="ultra_clear"\]\)/);
    assert.match(materialCss, /html:root\[data-design-theme="material"\] body :is\(\.panel,[\s\S]*?background:\s*var\(--fw-surface-card\)/);
    assert.match(materialCss, /html:root\[data-design-theme="material"\] body :is\(\.topbar,[\s\S]*?background:\s*var\(--fw-surface-shell\)/);
    assert.match(materialCss, /html:root\[data-design-theme="material"\] body :is\(\.modal,[\s\S]*?background:\s*var\(--fw-surface-raised\)/);
    assert.match(materialCss, /theme-card\.is-active[\s\S]*?color-mix\(in srgb,\s*var\(--accent,/);
    assert.doesNotMatch(materialCss, /background:\s*var\(--md-sys-color-surface-container(?:-[a-z]+)?\)/);
    assert.doesNotMatch(materialCss, /background:\s*var\(--md-sys-color-secondary-container\)/);
  });

  it("preserves active theme palettes in glass, gallery, and instrument styles (dark and light)", () => {
    const glassLight = w5Css.match(/:root\[data-design-theme="glass"\]\[data-theme="light"\],\s*:root\[data-design-theme="glass"\]\[data-theme-id="alabaster"\]\s*\{([^}]*)\}/);
    assert.ok(glassLight, "glass light block missing");
    assert.match(glassLight[1], /--fw-surface-card:\s*color-mix\(in srgb,\s*var\(--bg-card\)/);
    assert.match(glassLight[1], /--fw-surface-shell:\s*color-mix\(in srgb,\s*var\(--bg-shell\)/);
    assert.match(glassLight[1], /--fw-surface-raised:\s*color-mix\(in srgb,\s*var\(--bg-raised\)/);
    assert.doesNotMatch(glassLight[1], /rgba\(255,\s*255,\s*255,\s*0\.72\)/);

    assert.match(w5Css, /\.design-theme-btn\[aria-pressed="true"\]\s*\{[^}]*color-mix\(in srgb,\s*var\(--ink\)/);
    assert.match(w5Css, /:root\[data-design-theme="glass"\] #promptComposer \.send-btn\s*\{[^}]*color:\s*var\(--accent-ink,/);
    assert.match(w5Css, /:root\[data-design-theme="instrument"\] #promptComposer \.send-btn\s*\{[^}]*color:\s*var\(--accent-ink,/);
    assert.match(w5Css, /:root\[data-design-theme="gallery"\] #promptComposer \.send-btn,[\s\S]*?background:\s*var\(--ink\);[\s\S]*?color:\s*var\(--bg\);/);

    assert.match(w5PresetsCss, /:root\[data-theme-id="forest-calm"\]:not\(\s*\[data-design-theme="instrument"\],\s*\[data-design-theme="material"\]\s*\)/);
    assert.match(w5PresetsCss, /:root\[data-theme-id="midnight-neon"\][\s\S]*?color-mix\(in srgb,\s*var\(--accent\)/);
    assert.match(w5PresetsCss, /:root\[data-theme-id="sakura-anime"\][\s\S]*?color-mix\(in srgb,\s*var\(--accent\)/);
    assert.match(w5PresetsCss, /:root\[data-theme-id="amber-terminal"\][\s\S]*?color-mix\(in srgb,\s*var\(--accent\)/);

    assert.match(projectsCss, /:root\[data-design-theme="glass"\] \.fw-proj-card,[\s\S]*?color-mix\(in srgb,\s*var\(--bg-card\)/);
    assert.doesNotMatch(projectsCss, /:root\[data-design-theme="glass"\] \.fw-proj-card,[\s\S]*?rgba\(255,255,255,0\.085\)/);

    assert.match(uxPolishCss, /:root\[data-design-theme="glass"\] \.fw-auto-tip\s*\{[^}]*color-mix\(in srgb,\s*var\(--bg-card\)/);
    assert.doesNotMatch(uxPolishCss, /rgba\(15,\s*20,\s*34,\s*0\.92\)/);
  });

  it("derives menu surfaces from active theme variables in dark and light modes", () => {
    const menuLayer = parityBCss.split("@layer menu-surfaces {")[1];
    assert.ok(menuLayer, "missing @layer menu-surfaces");
    assert.match(menuLayer, /--menu-paper:\s*var\(--bg-raised,/);
    assert.match(menuLayer, /--menu-text:\s*var\(--ink,/);
    assert.match(menuLayer, /--menu-ring:\s*var\(--accent,/);
    assert.match(menuLayer, /--menu-selected:\s*color-mix\(in srgb,\s*var\(--accent,/);
    assert.match(menuLayer, /:root\[data-theme="light"\]\s*\{[^}]*--menu-paper:\s*var\(--bg-card,/);
  });

  it("has zero direct or transitive CSS custom-property reference cycles across web/assets/**/*.css", () => {
    const defs = new Map();
    for (const file of walkCss(path.join(ROOT, "web", "assets"))) {
      const text = fs.readFileSync(file, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
      const rel = path.relative(ROOT, file).replace(/\\/g, "/");
      for (const match of text.matchAll(/(--[a-zA-Z0-9_-]+)\s*:\s*([^;{}]+)/g)) {
        const name = match[1];
        const refs = [...match[2].matchAll(/var\(\s*(--[a-zA-Z0-9_-]+)/g)].map((m) => m[1]);
        if (!refs.length) continue;
        if (!defs.has(name)) defs.set(name, []);
        defs.get(name).push({ rel, refs });
      }
    }
    const cycles = [];
    for (const [start] of defs) {
      const stack = [start];
      const visited = new Set([start]);
      const dfs = (node) => {
        for (const item of defs.get(node) || []) {
          for (const next of item.refs) {
            if (next === start) {
              cycles.push(`${[...stack, next].join(" -> ")} (${item.rel})`);
            } else if (!visited.has(next) && stack.length < 6) {
              visited.add(next);
              stack.push(next);
              dfs(next);
              stack.pop();
              visited.delete(next);
            }
          }
        }
      };
      dfs(start);
    }
    assert.deepEqual(cycles, [], `CSS custom-property cycles detected:\n${cycles.join("\n")}`);
  });

  it("applyThemePaletteVars propagates all curated, vibe, and custom themes into --accent-ink, --u-overlay, and --md-sys-color-* with accessible contrast", () => {
    const { ctx, props } = loadThemeRuntime();
    const themeIds = vm.runInContext("Object.keys(CURATED_THEMES)", ctx);
    assert.ok(themeIds.length >= 8, `expected >= 8 curated themes, got ${themeIds.length}`);

    const primaries = new Set();
    const surfaces = new Set();
    const cases = [
      ...themeIds.map((id) => ({ label: id, fn: () => vm.runInContext(`applyTheme(${JSON.stringify(id)}, { skipSave: true, skipUndo: true })`, ctx) })),
      {
        label: "vibe:cozy-autumn",
        fn: () => {
          const vibe = vm.runInContext('synthesizeVibeTheme("cozy autumn library").theme', ctx);
          return ctx.applyTheme("custom", { customTheme: vibe, skipSave: true, skipUndo: true });
        },
      },
      {
        label: "vibe:dieter-rams",
        fn: () => {
          const vibe = vm.runInContext('synthesizeVibeTheme("dieter rams studio").theme', ctx);
          return ctx.applyTheme("custom", { customTheme: vibe, skipSave: true, skipUndo: true });
        },
      },
    ];

    for (const c of cases) {
      props.clear();
      const resolved = c.fn();
      const minRatio = resolved.baseMode === "high-contrast" ? 7.0 : 4.5;
      assert.equal(props.get("--bg"), resolved.bg, c.label);
      assert.equal(props.get("--accent"), resolved.accent, c.label);
      assert.equal(props.get("--md-sys-color-primary"), resolved.accent, c.label);
      assert.equal(props.get("--accent-ink"), props.get("--u-accent-ink"), c.label);
      assert.equal(props.get("--md-sys-color-on-primary"), props.get("--accent-ink"), c.label);
      assert.match(props.get("--u-overlay"), /^rgba\(\d+, \d+, \d+, 0\.92?\)$/, c.label);

      for (const [fgKey, bgKey] of [
        ["--md-sys-color-on-primary", "--md-sys-color-primary"],
        ["--md-sys-color-on-primary-container", "--md-sys-color-primary-container"],
        ["--md-sys-color-on-secondary", "--md-sys-color-secondary"],
        ["--md-sys-color-on-secondary-container", "--md-sys-color-secondary-container"],
        ["--md-sys-color-on-tertiary", "--md-sys-color-tertiary"],
        ["--md-sys-color-on-surface", "--md-sys-color-surface-container"],
      ]) {
        const fg = props.get(fgKey);
        const bg = props.get(bgKey);
        assert.match(fg, /^#[0-9a-f]{6}$/i, `${c.label} ${fgKey}=${fg}`);
        assert.match(bg, /^#[0-9a-f]{6}$/i, `${c.label} ${bgKey}=${bg}`);
        const ratio = contrast(fg, bg);
        assert.ok(ratio >= minRatio, `${c.label}: ${fgKey} (${fg}) on ${bgKey} (${bg}) is ${ratio.toFixed(2)} < ${minRatio}`);
      }
      primaries.add(props.get("--md-sys-color-primary"));
      surfaces.add(props.get("--md-sys-color-surface-container"));
    }
    assert.ok(primaries.size >= 8, "curated/vibe themes must yield distinct Material primaries");
    assert.ok(surfaces.size >= 8, "curated/vibe themes must yield distinct Material tonal containers");
  });
});
