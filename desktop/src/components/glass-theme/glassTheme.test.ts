import { beforeAll, describe, expect, it } from "vitest";
import {
  DEFAULT_GLASS_THEME_MODE,
  DEFAULT_INTERFACE_STYLE,
  GLASS_COLOR_TOKEN_KEYS,
  GLASS_FOREGROUND_TOKEN_KEYS,
  GLASS_SURFACE_TOKEN_KEYS,
  GLASS_THEME_MODES,
  GLASS_THEME_PALETTES,
  WCAG_AA_MIN_CONTRAST,
  WCAG_AAA_MIN_CONTRAST,
  compositeOver,
  contrastRatio,
  createGlassThemeAttributes,
  formatHexColor,
  getGlassThemePalette,
  guardGlassThemePalette,
  isGlassThemeMode,
  minContrastForMode,
  parseCssColor,
  relativeLuminance,
  resolveGlassCssVariables,
  resolveGlassThemeMode,
  validateGlassThemeContrast,
  type GlassThemeMode,
  type GlassThemePalette,
} from "./glassThemeModel";

interface FsReadSync {
  readFileSync: (path: URL, encoding: "utf8") => string;
}

interface CssRule {
  selectors: string[];
  declarations: Map<string, string>;
}

async function readLocalCss(relPath: string): Promise<string> {
  const mod = "node:fs";
  const fs = (await import(/* @vite-ignore */ mod)) as FsReadSync;
  return fs.readFileSync(new URL(relPath, import.meta.url), "utf8");
}

async function readGlassTokensCss(): Promise<string> {
  return readLocalCss("./glassTokens.css");
}

function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

function parseDeclarations(body: string): Map<string, string> {
  const decls = new Map<string, string>();
  for (const raw of body.split(";")) {
    const colon = raw.indexOf(":");
    if (colon === -1) continue;
    const prop = raw.slice(0, colon).trim().toLowerCase();
    const val = raw.slice(colon + 1).trim();
    if (prop && val) decls.set(prop, val);
  }
  return decls;
}

function splitTopLevelSelectors(header: string): string[] {
  const selectors: string[] = [];
  let parenDepth = 0;
  let start = 0;
  for (let i = 0; i < header.length; i++) {
    const ch = header[i];
    if (ch === "(") parenDepth++;
    else if (ch === ")" && parenDepth > 0) parenDepth--;
    else if (ch === "," && parenDepth === 0) {
      const sel = header.slice(start, i).trim().replace(/\s+/g, " ");
      if (sel) selectors.push(sel);
      start = i + 1;
    }
  }
  const tail = header.slice(start).trim().replace(/\s+/g, " ");
  if (tail) selectors.push(tail);
  return selectors;
}

function parseTopLevelRules(css: string): CssRule[] {
  const clean = stripComments(css);
  const rules: CssRule[] = [];
  let i = 0;
  while (i < clean.length) {
    const open = clean.indexOf("{", i);
    if (open === -1) break;
    const header = clean.slice(i, open).trim();
    let depth = 1;
    let j = open + 1;
    while (j < clean.length && depth > 0) {
      if (clean[j] === "{") depth++;
      else if (clean[j] === "}") depth--;
      j++;
    }
    const body = clean.slice(open + 1, j - 1);
    if (!header.startsWith("@")) {
      rules.push({ selectors: splitTopLevelSelectors(header), declarations: parseDeclarations(body) });
    }
    i = j;
  }
  return rules;
}

function extractMediaBlocks(css: string, query: string): string[] {
  const clean = stripComments(css);
  const blocks: string[] = [];
  const normalizedTarget = query.replace(/\s+/g, " ").trim().toLowerCase();
  let i = 0;
  while (i < clean.length) {
    const at = clean.indexOf("@media", i);
    if (at === -1) break;
    const open = clean.indexOf("{", at);
    if (open === -1) break;
    const header = clean.slice(at, open).replace(/\s+/g, " ").trim().toLowerCase();
    let depth = 1;
    let j = open + 1;
    while (j < clean.length && depth > 0) {
      if (clean[j] === "{") depth++;
      else if (clean[j] === "}") depth--;
      j++;
    }
    if (header === `@media ${normalizedTarget}`) {
      blocks.push(clean.slice(open + 1, j - 1));
    }
    i = j;
  }
  return blocks;
}

function declarationsFor(rules: CssRule[], selector: string): Map<string, string> {
  const merged = new Map<string, string>();
  for (const rule of rules) {
    if (rule.selectors.includes(selector)) {
      for (const [k, v] of rule.declarations) merged.set(k, v);
    }
  }
  return merged;
}

describe("Glass default interface style tokens", () => {
  it("uses glass as the default interface style and dark as the default mode", () => {
    expect(DEFAULT_INTERFACE_STYLE).toBe("glass");
    expect(DEFAULT_GLASS_THEME_MODE).toBe("dark");
    expect(GLASS_THEME_MODES).toEqual(["dark", "light", "high-contrast"]);
    expect(createGlassThemeAttributes()).toEqual({
      "data-design-theme": "glass",
      "data-interface-style": "glass",
      "data-theme-mode": "dark",
    });
    expect(createGlassThemeAttributes("light")).toEqual({
      "data-design-theme": "glass",
      "data-interface-style": "glass",
      "data-theme-mode": "light",
    });
  });

  it("validates and resolves theme modes safely", () => {
    expect(isGlassThemeMode("dark")).toBe(true);
    expect(isGlassThemeMode("light")).toBe(true);
    expect(isGlassThemeMode("high-contrast")).toBe(true);
    expect(isGlassThemeMode("neon")).toBe(false);
    expect(isGlassThemeMode(null)).toBe(false);

    expect(resolveGlassThemeMode("light")).toBe("light");
    expect(resolveGlassThemeMode("unknown")).toBe("dark");
    expect(resolveGlassThemeMode("unknown", "high-contrast")).toBe("high-contrast");
    expect(minContrastForMode("dark")).toBe(WCAG_AA_MIN_CONTRAST);
    expect(minContrastForMode("light")).toBe(WCAG_AA_MIN_CONTRAST);
    expect(minContrastForMode("high-contrast")).toBe(WCAG_AAA_MIN_CONTRAST);
  });

  it("returns defensive copies from getGlassThemePalette", () => {
    const copy = getGlassThemePalette("dark");
    copy.tokens.text = "#000000";
    expect(GLASS_THEME_PALETTES.dark.tokens.text).not.toBe("#000000");
  });

  it("resolves CSS custom properties for reduced transparency and reduced motion", () => {
    const standard = resolveGlassCssVariables("dark");
    expect(standard["--glass-bg"]).toBe(GLASS_THEME_PALETTES.dark.tokens["glass-bg"]);
    expect(standard["--glass-blur"]).toBe("16px");
    expect(standard["--glass-saturate"]).toBe("140%");
    expect(standard["--glass-transition-fast"]).toBe("120ms");
    expect(standard["--glass-transition-base"]).toBe("200ms");

    const opaque = resolveGlassCssVariables("dark", { reducedTransparency: true });
    expect(opaque["--glass-bg"]).toBe(GLASS_THEME_PALETTES.dark.reducedTransparency["glass-bg-opaque"]);
    expect(opaque["--glass-border"]).toBe(
      GLASS_THEME_PALETTES.dark.reducedTransparency["glass-border-opaque"],
    );
    expect(opaque["--glass-blur"]).toBe("0px");
    expect(opaque["--glass-saturate"]).toBe("100%");

    const still = resolveGlassCssVariables("light", { reducedMotion: true });
    expect(still["--glass-transition-fast"]).toBe("0ms");
    expect(still["--glass-transition-base"]).toBe("0ms");
  });
});

describe("WCAG 2.1 color parser and contrast primitives", () => {
  it("parses hex, rgb, and rgba formats and rejects malformed or unsafe CSS strings", () => {
    expect(parseCssColor("#fff")).toEqual({ r: 255, g: 255, b: 255, a: 1 });
    expect(parseCssColor("#00ff88")).toEqual({ r: 0, g: 255, b: 136, a: 1 });
    expect(parseCssColor("#0f88")).toEqual({ r: 0, g: 255, b: 136, a: 0x88 / 255 });
    expect(parseCssColor("#121929cc")).toEqual({ r: 18, g: 25, b: 41, a: 0xcc / 255 });
    expect(parseCssColor("rgba(18, 25, 41, 0.76)")).toEqual({ r: 18, g: 25, b: 41, a: 0.76 });
    expect(parseCssColor("rgb(15 23 42 / 50%)")).toEqual({ r: 15, g: 23, b: 42, a: 0.5 });

    expect(parseCssColor("rgb(300, 0, 0)")).toBeNull();
    expect(parseCssColor("rgba(0, 0, 0, 1.5)")).toBeNull();
    expect(parseCssColor("#12345")).toBeNull();
    expect(parseCssColor("#fff; background: url(evil)")).toBeNull();
    expect(parseCssColor("javascript:alert(1)")).toBeNull();
    expect(parseCssColor(42)).toBeNull();
  });

  it("computes WCAG 2.1 relative luminance and contrast ratios accurately", () => {
    expect(relativeLuminance({ r: 0, g: 0, b: 0 })).toBe(0);
    expect(relativeLuminance({ r: 255, g: 255, b: 255 })).toBeCloseTo(1, 6);

    expect(contrastRatio("#ffffff", "#000000")).toBeCloseTo(21, 5);
    expect(contrastRatio("#000000", "#000000")).toBeCloseTo(1, 5);
    // Classic WCAG 2.1 AA boundary check: #767676 on #ffffff is ~4.54:1 (>= 4.5), #777777 is ~4.48:1 (< 4.5).
    expect(contrastRatio("#767676", "#ffffff")!).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
    expect(contrastRatio("#777777", "#ffffff")!).toBeLessThan(WCAG_AA_MIN_CONTRAST);
  });

  it("alpha-composites translucent glass backgrounds over an opaque backdrop", () => {
    const composited = compositeOver({ r: 255, g: 255, b: 255, a: 0.5 }, { r: 0, g: 0, b: 0 });
    expect(formatHexColor(composited)).toBe("#808080");

    // Translucent background without backdrop must fail closed (null).
    expect(contrastRatio("#ffffff", "rgba(18, 25, 41, 0.76)")).toBeNull();
    // With an opaque backdrop, contrast is computed on the composited surface.
    const ratio = contrastRatio("#eef2fa", "rgba(18, 25, 41, 0.76)", "#0b0f17");
    expect(ratio).not.toBeNull();
    expect(ratio!).toBeGreaterThan(15);
  });
});

describe("WCAG 2.1 contrast validator and contrast guard", () => {
  it.each<GlassThemeMode>(["dark", "light"])(
    "passes >= 4.5:1 for every text/surface pair in built-in %s Glass mode",
    (mode) => {
      const report = validateGlassThemeContrast(GLASS_THEME_PALETTES[mode]);
      expect(report.minRatio).toBe(WCAG_AA_MIN_CONTRAST);
      expect(report.checks).toHaveLength(
        GLASS_FOREGROUND_TOKEN_KEYS.length * GLASS_SURFACE_TOKEN_KEYS.length,
      );
      expect(report.failures).toEqual([]);
      expect(report.ok).toBe(true);
      expect(report.minObservedRatio).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
    },
  );

  it("passes >= 7:1 for every text/surface pair in built-in high-contrast Glass mode", () => {
    const report = validateGlassThemeContrast(GLASS_THEME_PALETTES["high-contrast"]);
    expect(report.minRatio).toBe(WCAG_AAA_MIN_CONTRAST);
    expect(report.checks).toHaveLength(
      GLASS_FOREGROUND_TOKEN_KEYS.length * GLASS_SURFACE_TOKEN_KEYS.length,
    );
    expect(report.failures).toEqual([]);
    expect(report.ok).toBe(true);
    expect(report.minObservedRatio).toBeGreaterThanOrEqual(WCAG_AAA_MIN_CONTRAST);
  });

  it("flags low-contrast tokens below 4.5:1 in dark/light and below 7:1 in high-contrast", () => {
    const badDark = getGlassThemePalette("dark");
    badDark.tokens.subtle = "#3b475e";
    const darkReport = validateGlassThemeContrast(badDark);
    expect(darkReport.ok).toBe(false);
    expect(darkReport.failures.length).toBe(3);
    expect(darkReport.failures.every((f) => f.foregroundToken === "subtle")).toBe(true);

    // A color with ~5.3:1 on #000000 passes AA (4.5) but must fail high-contrast AAA (7.0).
    const weakHc = getGlassThemePalette("high-contrast");
    weakHc.tokens.subtle = "#7f8c9f";
    const hcReport = validateGlassThemeContrast(weakHc);
    expect(hcReport.minRatio).toBe(WCAG_AAA_MIN_CONTRAST);
    expect(hcReport.ok).toBe(false);
    expect(hcReport.failures.some((f) => f.foregroundToken === "subtle")).toBe(true);
  });

  it("fails closed when a palette contains an invalid color value", () => {
    const corrupted = getGlassThemePalette("dark");
    corrupted.tokens.warn = "not-a-color; background: url(x)";
    const report = validateGlassThemeContrast(corrupted);
    expect(report.ok).toBe(false);
    expect(report.failures.filter((f) => f.foregroundToken === "warn")).toHaveLength(3);
    expect(report.failures[0].ratio).toBeNull();
  });

  it("leaves already-compliant palettes untouched in guardGlassThemePalette", () => {
    for (const mode of GLASS_THEME_MODES) {
      const result = guardGlassThemePalette(GLASS_THEME_PALETTES[mode]);
      expect(result.adjusted).toBe(false);
      expect(result.adjustments).toEqual([]);
      expect(result.reportAfter.ok).toBe(true);
    }
  });

  it("auto-repairs failing dark, light, and high-contrast tokens to meet WCAG targets", () => {
    const failingDark = getGlassThemePalette("dark");
    failingDark.tokens.subtle = "#2e394f";
    failingDark.tokens.bad = "#7c1d21";
    const darkGuarded = guardGlassThemePalette(failingDark);
    expect(darkGuarded.adjusted).toBe(true);
    expect(darkGuarded.adjustments.map((a) => a.token)).toEqual(["subtle", "bad"]);
    expect(darkGuarded.palette.tokens.text).toBe(failingDark.tokens.text);
    expect(darkGuarded.reportAfter.ok).toBe(true);
    expect(darkGuarded.reportAfter.minObservedRatio).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    const failingLight = getGlassThemePalette("light");
    failingLight.tokens.accent = "#7ee8d2";
    const lightGuarded = guardGlassThemePalette(failingLight);
    expect(lightGuarded.adjusted).toBe(true);
    expect(lightGuarded.adjustments.map((a) => a.token)).toEqual(["accent"]);
    expect(lightGuarded.reportAfter.ok).toBe(true);
    expect(lightGuarded.reportAfter.minObservedRatio).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    const failingHc = getGlassThemePalette("high-contrast");
    failingHc.tokens.warn = "#9a7410";
    failingHc.tokens.bad = "invalid-color";
    const hcGuarded = guardGlassThemePalette(failingHc);
    expect(hcGuarded.adjusted).toBe(true);
    expect(hcGuarded.adjustments.map((a) => a.token)).toEqual(["warn", "bad"]);
    expect(hcGuarded.reportAfter.ok).toBe(true);
    expect(hcGuarded.reportAfter.minObservedRatio).toBeGreaterThanOrEqual(WCAG_AAA_MIN_CONTRAST);
  });
});

describe("glassTokens.css contract and accessibility fallbacks", () => {
  let cssText = "";
  let baseRules: CssRule[] = [];
  let reducedTransparencyBlocks: string[] = [];
  let reducedMotionBlocks: string[] = [];
  let moreContrastBlocks: string[] = [];
  let forcedColorsBlocks: string[] = [];

  beforeAll(async () => {
    cssText = await readGlassTokensCss();
    baseRules = parseTopLevelRules(cssText);
    reducedTransparencyBlocks = extractMediaBlocks(cssText, "(prefers-reduced-transparency: reduce)");
    reducedMotionBlocks = extractMediaBlocks(cssText, "(prefers-reduced-motion: reduce)");
    moreContrastBlocks = extractMediaBlocks(cssText, "(prefers-contrast: more)");
    forcedColorsBlocks = extractMediaBlocks(cssText, "(forced-colors: active)");
  });

  function paletteFromCss(mode: GlassThemeMode, selector: string): GlassThemePalette {
    const decls = declarationsFor(baseRules, selector);
    const ref = GLASS_THEME_PALETTES[mode];
    return {
      ...ref,
      tokens: {
        surface: decls.get("--surface") ?? "",
        "glass-bg": decls.get("--glass-bg") ?? "",
        "glass-border": decls.get("--glass-border") ?? "",
        text: decls.get("--text") ?? "",
        subtle: decls.get("--subtle") ?? "",
        accent: decls.get("--accent") ?? "",
        ok: decls.get("--ok") ?? "",
        warn: decls.get("--warn") ?? "",
        bad: decls.get("--bad") ?? "",
      },
      reducedTransparency: {
        "glass-bg-opaque": decls.get("--glass-bg-opaque") ?? "",
        "glass-border-opaque": decls.get("--glass-border-opaque") ?? "",
      },
    };
  }

  it("matches every Glass color token in glassTokens.css to glassThemeModel.ts and passes WCAG checks", () => {
    const modeSelectors: readonly [GlassThemeMode, string][] = [
      ["dark", ":root"],
      ["dark", '[data-design-theme="glass"]'],
      ["light", '[data-theme-mode="light"]'],
      ["high-contrast", '[data-theme-mode="high-contrast"]'],
    ];

    for (const [mode, selector] of modeSelectors) {
      const decls = declarationsFor(baseRules, selector);
      const expected = GLASS_THEME_PALETTES[mode];
      for (const key of GLASS_COLOR_TOKEN_KEYS) {
        expect(decls.get(`--${key}`)).toBe(expected.tokens[key]);
      }
      expect(decls.get("--glass-bg-opaque")).toBe(expected.reducedTransparency["glass-bg-opaque"]);
      expect(decls.get("--glass-border-opaque")).toBe(
        expected.reducedTransparency["glass-border-opaque"],
      );

      const cssPalette = paletteFromCss(mode, selector);
      const report = validateGlassThemeContrast(cssPalette);
      expect(report.failures).toEqual([]);
      expect(report.ok).toBe(true);
    }
  });

  it("defines prefers-reduced-transparency fallbacks with opaque surfaces and zero blur", () => {
    expect(reducedTransparencyBlocks.length).toBeGreaterThan(0);
    const rtRules = reducedTransparencyBlocks.flatMap(parseTopLevelRules);
    for (const sel of [
      ":root",
      '[data-design-theme="glass"][data-theme-mode="dark"]',
      '[data-design-theme="glass"][data-theme-mode="light"]',
      '[data-design-theme="glass"][data-theme-mode="high-contrast"]',
    ]) {
      const decls = declarationsFor(rtRules, sel);
      expect(decls.get("--glass-bg")).toBe("var(--glass-bg-opaque)");
      expect(decls.get("--glass-border")).toBe("var(--glass-border-opaque)");
      expect(decls.get("--glass-blur")).toBe("0px");
      expect(decls.get("--glass-saturate")).toBe("100%");
    }

    const surfaceDecls = declarationsFor(rtRules, ".fw-glass-surface");
    expect(surfaceDecls.get("backdrop-filter")).toBe("none");
    expect(surfaceDecls.get("background")).toBe("var(--glass-bg-opaque)");
  });

  it("defines prefers-reduced-motion fallbacks with zero transition durations", () => {
    expect(reducedMotionBlocks.length).toBeGreaterThan(0);
    const rmRules = reducedMotionBlocks.flatMap(parseTopLevelRules);
    for (const sel of [
      ":root",
      '[data-design-theme="glass"][data-theme-mode="dark"]',
      '[data-design-theme="glass"][data-theme-mode="light"]',
      '[data-design-theme="glass"][data-theme-mode="high-contrast"]',
    ]) {
      const decls = declarationsFor(rmRules, sel);
      expect(decls.get("--glass-transition-fast")).toBe("0ms");
      expect(decls.get("--glass-transition-base")).toBe("0ms");
    }

    const surfaceDecls = declarationsFor(rmRules, ".fw-glass-surface");
    expect(surfaceDecls.get("transition")).toBe("none !important");
    expect(surfaceDecls.get("animation")).toBe("none !important");
  });

  it("defines prefers-contrast: more and forced-colors: active media fallbacks", () => {
    expect(moreContrastBlocks.length).toBeGreaterThan(0);
    const mcRules = moreContrastBlocks.flatMap(parseTopLevelRules);
    const mcRoot = declarationsFor(
      mcRules,
      ':root:where(:not([data-theme-mode="dark"]):not([data-theme-mode="light"]))',
    );
    expect(mcRoot.get("--surface")).toBe(GLASS_THEME_PALETTES["high-contrast"].tokens.surface);
    expect(mcRoot.get("--text")).toBe(GLASS_THEME_PALETTES["high-contrast"].tokens.text);

    expect(forcedColorsBlocks.length).toBeGreaterThan(0);
    const fcRules = forcedColorsBlocks.flatMap(parseTopLevelRules);
    const fcSurface = declarationsFor(fcRules, ".fw-glass-surface");
    expect(fcSurface.get("forced-color-adjust")).toBe("auto");
    expect(fcSurface.get("background")?.toLowerCase()).toBe("canvas");
    expect(fcSurface.get("color")?.toLowerCase()).toBe("canvastext");
    expect(fcSurface.get("backdrop-filter")).toBe("none");
  });

  it("derives active Glass component surfaces, scrims, and atmosphere from theme variables", () => {
    const clean = stripComments(cssText);
    const componentSelectors = [
      ':root[data-design-theme="glass"]',
      ':root[data-design-theme="glass"] body',
      ':root[data-design-theme="glass"] .nav',
      ':root[data-design-theme="glass"] :is(.card, .stat, .table, .fw-settings-group)',
      ':root[data-design-theme="glass"] .btn[aria-pressed="true"]',
    ];
    for (const selector of componentSelectors) {
      const decls = declarationsFor(baseRules, selector);
      expect(decls.size, `Missing rule for ${selector}`).toBeGreaterThan(0);
      for (const [prop, val] of decls) {
        expect(val, `${selector} ${prop} must not hardcode hex`).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
        expect(val, `${selector} ${prop} must not use !important`).not.toMatch(/!important/i);
      }
    }

    expect(declarationsFor(baseRules, ':root[data-design-theme="glass"] body').get("background-image")).toContain(
      "var(--accent)",
    );
    expect(declarationsFor(baseRules, ':root[data-design-theme="glass"] .nav').get("background")).toContain(
      "var(--panel",
    );
    expect(declarationsFor(baseRules, ':root[data-design-theme="glass"]').get("--popover-scrim-bg")).toContain(
      "var(--panel-2",
    );
    expect(clean).toMatch(/:root\[data-design-theme="glass"\]\[data-theme-mode="high-contrast"\] body\s*\{[^}]*background-image:\s*none/s);
  });
});

describe("materialTokens.css theme parity across Material 3, Instrument, and Gallery", () => {
  let cssText = "";
  let cleanCss = "";
  let baseRules: CssRule[] = [];

  beforeAll(async () => {
    cssText = await readLocalCss("./materialTokens.css");
    cleanCss = stripComments(cssText);
    baseRules = parseTopLevelRules(cssText);
  });

  it("contains zero hardcoded hex colors and never overrides Theme Studio palette tokens with !important", () => {
    expect(cleanCss).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);

    const protectedColorPrefixes = [
      "--bg",
      "--panel",
      "--ink",
      "--text",
      "--muted",
      "--line",
      "--accent",
      "--ok",
      "--warn",
      "--bad",
      "--info",
      "--surface",
      "--subtle",
      "--gem-",
      "--ts-",
      "--fw-canvas",
      "--fw-surface",
      "--fw-border",
      "--fw-text",
      "--fw-focus-ring",
      "--fw-bg",
      "--fw-ink",
      "--fw-accent",
    ];
    for (const rule of baseRules) {
      for (const [prop, val] of rule.declarations) {
        if (protectedColorPrefixes.some((p) => prop === p || prop.startsWith(p))) {
          expect(val, `${rule.selectors.join(", ")} sets ${prop} with !important`).not.toMatch(/!important/i);
        }
      }
    }
  });

  it("derives Material 3 tonal roles from active theme variables without circular references", () => {
    const m3 = declarationsFor(baseRules, ':root[data-design-theme="material"]');
    expect(m3.get("--md-sys-color-primary")).toBe("var(--accent)");
    expect(m3.get("--md-sys-color-on-primary")).toBe("var(--accent-ink)");
    expect(m3.get("--md-sys-color-surface")).toBe("var(--bg)");
    expect(m3.get("--md-sys-color-surface-container")).toContain("color-mix(in srgb,");
    expect(m3.get("--md-sys-color-surface-container")).toContain("var(--panel)");
    expect(m3.get("--md-sys-color-surface-container-high")).toContain("var(--panel-2)");
    expect(m3.get("--md-sys-color-on-surface")).toBe("var(--text)");
    expect(m3.get("--md-sys-color-on-surface-variant")).toBe("var(--muted)");
    expect(m3.get("--md-sys-color-outline-variant")).toBe("var(--line)");
    expect(m3.get("--md-sys-color-error")).toBe("var(--bad)");
    expect(m3.get("--md-sys-color-success")).toBe("var(--ok)");
    expect(m3.get("--md-sys-color-warning")).toBe("var(--warn)");

    // Ensure no theme palette token points back at --md-sys-color-* (would create a CSS cycle).
    for (const token of ["--bg", "--panel", "--panel-2", "--accent", "--text", "--muted", "--line"]) {
      expect(m3.has(token), `Unexpected override of ${token} in Material rule`).toBe(false);
    }

    const m3Light = declarationsFor(baseRules, ':root[data-design-theme="material"][data-theme-mode="light"]');
    expect(m3Light.get("--md-sys-color-surface-container")).toContain("color-mix(in srgb,");
    expect(m3Light.get("--md-sys-color-surface-container")).toContain("var(--bg)");

    const m3Hc = declarationsFor(baseRules, ':root[data-design-theme="material"][data-theme-mode="high-contrast"]');
    expect(m3Hc.get("--md-sys-color-surface-container")).toBe("var(--panel)");
  });

  it("defines theme-derived surfaces, borders, and ambient atmosphere for instrument and gallery styles", () => {
    const inst = declarationsFor(baseRules, ':root[data-design-theme="instrument"]');
    expect(inst.get("--popover-scrim-bg")).toBe("var(--panel-2)");
    expect(inst.get("--popover-scrim-border")).toContain("var(--line");
    expect(declarationsFor(baseRules, ':root[data-design-theme="instrument"] .nav').get("background")).toBe("var(--panel)");
    expect(
      declarationsFor(baseRules, ':root[data-design-theme="instrument"] :is(.card, .stat, .table, .fw-settings-group)').get(
        "border-radius",
      ),
    ).toBe("6px");

    const gallery = declarationsFor(baseRules, ':root[data-design-theme="gallery"]');
    expect(gallery.get("--popover-scrim-bg")).toContain("color-mix(in srgb,");
    expect(declarationsFor(baseRules, ':root[data-design-theme="gallery"] body').get("background-image")).toContain(
      "var(--accent)",
    );
    expect(
      declarationsFor(baseRules, ':root[data-design-theme="gallery"] :is(.card, .stat, .table, .fw-settings-group)').get(
        "background",
      ),
    ).toContain("var(--panel)");
    expect(
      declarationsFor(baseRules, ':root[data-design-theme="gallery"] .btn[aria-pressed="true"]').get("border-color"),
    ).toContain("var(--accent)");
  });
});
