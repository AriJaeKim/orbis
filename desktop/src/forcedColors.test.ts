// Deterministic CSS accessibility checks for Windows forced-colors contrast themes:
// selected nav tabs and provider pacing controls stay visibly bordered without layout shift,
// while :focus-visible keeps a distinct system keyboard focus outline.
import { beforeAll, describe, expect, it } from "vitest";

interface FsReadSync {
  readFileSync: (path: URL, encoding: "utf8") => string;
}

async function readStylesCss(): Promise<string> {
  const mod = "node:fs";
  const fs = (await import(/* @vite-ignore */ mod)) as FsReadSync;
  return fs.readFileSync(new URL("./styles.css", import.meta.url), "utf8");
}

interface CssRule {
  selectors: string[];
  declarations: Map<string, string>;
}

const SYSTEM_SELECTION_COLORS = new Set(["highlight", "selecteditem"]);
const SYSTEM_OUTLINE_COLORS = new Set(["canvastext", "highlight", "selecteditem", "buttontext", "linktext"]);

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

function parseRules(block: string): CssRule[] {
  const rules: CssRule[] = [];
  let i = 0;
  while (i < block.length) {
    const open = block.indexOf("{", i);
    if (open === -1) break;
    const header = block.slice(i, open).trim();
    let depth = 1;
    let j = open + 1;
    while (j < block.length && depth > 0) {
      if (block[j] === "{") depth++;
      else if (block[j] === "}") depth--;
      j++;
    }
    const body = block.slice(open + 1, j - 1);
    if (!header.startsWith("@")) {
      const selectors = header.split(",").map((s) => s.trim().replace(/\s+/g, " ")).filter(Boolean);
      rules.push({ selectors, declarations: parseDeclarations(body) });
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

function borderWidthPx(decls: Map<string, string>): number | null {
  const explicit = decls.get("border-width");
  if (explicit) {
    const m = explicit.match(/^(\d+(?:\.\d+)?)px$/);
    if (m) return Number(m[1]);
    if (explicit === "0") return 0;
  }
  const shorthand = decls.get("border");
  if (!shorthand) return null;
  if (shorthand === "0" || shorthand === "none") return 0;
  const m = shorthand.match(/\b(\d+(?:\.\d+)?)px\b/);
  return m ? Number(m[1]) : null;
}

function borderColor(decls: Map<string, string>): string | null {
  const explicit = decls.get("border-color");
  if (explicit) return explicit.toLowerCase();
  const shorthand = decls.get("border");
  if (!shorthand) return null;
  const tokens = shorthand.trim().split(/\s+/);
  return tokens[tokens.length - 1]?.toLowerCase() ?? null;
}

describe("forced-colors selection and focus styles", () => {
  let baseRules: CssRule[] = [];
  let forcedBlocks: string[] = [];
  let forcedRules: CssRule[] = [];

  beforeAll(async () => {
    const stylesCss = await readStylesCss();
    baseRules = parseRules(stripComments(stylesCss));
    forcedBlocks = extractMediaBlocks(stylesCss, "(forced-colors: active)");
    forcedRules = forcedBlocks.flatMap(parseRules);
  });

  it("defines a @media (forced-colors: active) block", () => {
    expect(forcedBlocks.length).toBeGreaterThan(0);
    expect(forcedRules.length).toBeGreaterThan(0);
  });

  it("gives selected nav tabs a system-color border in forced-colors mode independent of focus", () => {
    for (const sel of [".nav-item.active", '.nav-item[aria-selected="true"]']) {
      const decls = declarationsFor(forcedRules, sel);
      expect(borderWidthPx(decls)).toBeGreaterThan(0);
      expect(SYSTEM_SELECTION_COLORS.has(borderColor(decls) ?? "")).toBe(true);
      expect(decls.get("forced-color-adjust")?.toLowerCase()).not.toBe("none");
    }
  });

  it("gives selected provider pacing controls a system-color border in forced-colors mode independent of focus", () => {
    for (const sel of [".seg-btn.active", '.seg-btn[aria-checked="true"]']) {
      const decls = declarationsFor(forcedRules, sel);
      expect(borderWidthPx(decls)).toBeGreaterThan(0);
      expect(SYSTEM_SELECTION_COLORS.has(borderColor(decls) ?? "")).toBe(true);
      expect(decls.get("forced-color-adjust")?.toLowerCase()).not.toBe("none");
    }
  });

  it("preserves a distinct :focus-visible system outline in forced-colors mode", () => {
    const baseFocus = declarationsFor(baseRules, ":focus-visible");
    expect(baseFocus.get("outline")).toMatch(/\b\d+px\s+solid\b/);
    expect(baseFocus.get("outline-offset")).toBe("2px");

    const forcedFocus = declarationsFor(forcedRules, ":focus-visible");
    expect(forcedFocus.get("forced-color-adjust")?.toLowerCase()).toBe("auto");
    const outline = forcedFocus.get("outline") ?? "";
    expect(outline).toMatch(/\b\d+px\s+solid\b/);
    const outlineColor = outline.trim().split(/\s+/).pop()?.toLowerCase() ?? "";
    expect(SYSTEM_OUTLINE_COLORS.has(outlineColor)).toBe(true);
    expect(forcedFocus.get("outline-offset")).toBe("2px");
  });

  it("reserves border width on unselected controls so selection causes zero border-width delta", () => {
    // Base mode: transparent border reserved on unselected controls, unchanged on selected controls.
    const baseNavWidth = borderWidthPx(declarationsFor(baseRules, ".nav-item"));
    expect(baseNavWidth).toBeGreaterThan(0);
    expect(borderColor(declarationsFor(baseRules, ".nav-item"))).toBe("transparent");
    for (const sel of [".nav-item.active", '.nav-item[aria-selected="true"]']) {
      const selectedWidth = borderWidthPx(declarationsFor(baseRules, sel)) ?? baseNavWidth;
      expect(selectedWidth! - baseNavWidth!).toBe(0);
    }

    const baseSegWidth = borderWidthPx(declarationsFor(baseRules, ".seg-btn"));
    expect(baseSegWidth).toBeGreaterThan(0);
    expect(borderColor(declarationsFor(baseRules, ".seg-btn"))).toBe("transparent");
    for (const sel of [".seg-btn.active", '.seg-btn[aria-checked="true"]']) {
      const selectedWidth = borderWidthPx(declarationsFor(baseRules, sel)) ?? baseSegWidth;
      expect(selectedWidth! - baseSegWidth!).toBe(0);
    }

    // Forced-colors mode: unselected transparent border width matches selected Highlight border width exactly.
    const forcedNavWidth = borderWidthPx(declarationsFor(forcedRules, ".nav-item"));
    expect(forcedNavWidth).toBeGreaterThan(0);
    expect(borderColor(declarationsFor(forcedRules, ".nav-item"))).toBe("transparent");
    for (const sel of [".nav-item.active", '.nav-item[aria-selected="true"]']) {
      const selectedWidth = borderWidthPx(declarationsFor(forcedRules, sel)) ?? forcedNavWidth;
      expect(selectedWidth! - forcedNavWidth!).toBe(0);
    }

    const forcedSegWidth = borderWidthPx(declarationsFor(forcedRules, ".seg-btn"));
    expect(forcedSegWidth).toBeGreaterThan(0);
    expect(borderColor(declarationsFor(forcedRules, ".seg-btn"))).toBe("transparent");
    for (const sel of [".seg-btn.active", '.seg-btn[aria-checked="true"]']) {
      const selectedWidth = borderWidthPx(declarationsFor(forcedRules, sel)) ?? forcedSegWidth;
      expect(selectedWidth! - forcedSegWidth!).toBe(0);
    }
  });

  it("gives switches, onboarding mode cards, presets, mode menu items, and bottom tabs explicit forced-colors rules", () => {
    const switchBase = declarationsFor(forcedRules, ".fw-switch");
    expect(borderWidthPx(switchBase)).toBeGreaterThan(0);
    expect(borderColor(switchBase)).toBe("canvastext");
    const switchKnob = declarationsFor(forcedRules, ".fw-switch::after");
    expect(switchKnob.get("background")?.toLowerCase()).toBe("canvastext");

    for (const sel of [".fw-switch.is-on", '.fw-switch[aria-checked="true"]']) {
      const decls = declarationsFor(forcedRules, sel);
      expect(borderWidthPx(decls)).toBeGreaterThan(0);
      expect(SYSTEM_SELECTION_COLORS.has(borderColor(decls) ?? "")).toBe(true);
      expect(decls.get("forced-color-adjust")?.toLowerCase()).not.toBe("none");
    }
    for (const sel of [".fw-switch.is-on::after", '.fw-switch[aria-checked="true"]::after']) {
      const decls = declarationsFor(forcedRules, sel);
      expect(decls.get("background")?.toLowerCase()).toBe("highlighttext");
    }

    for (const sel of [
      ".ob-mode-card.is-selected",
      '.ob-mode-card[aria-checked="true"]',
      ".ob-preset-btn.is-active",
      ".mode-menu-item.is-active",
      '.mode-menu-item[aria-checked="true"]',
      ".bottom-tab.active",
      '.bottom-tab[aria-current="page"]',
    ]) {
      const decls = declarationsFor(forcedRules, sel);
      expect(borderWidthPx(decls)).toBeGreaterThan(0);
      expect(SYSTEM_SELECTION_COLORS.has(borderColor(decls) ?? "")).toBe(true);
      expect(decls.get("forced-color-adjust")?.toLowerCase()).not.toBe("none");
    }

    const radioDotSelected = declarationsFor(forcedRules, ".ob-mode-card.is-selected .ob-mode-radio");
    expect(SYSTEM_SELECTION_COLORS.has(borderColor(radioDotSelected) ?? "")).toBe(true);
    expect(SYSTEM_SELECTION_COLORS.has(radioDotSelected.get("background")?.toLowerCase() ?? "")).toBe(true);
  });
});
