import { beforeAll, describe, expect, it } from "vitest";

interface FsReadSync {
  readFileSync: (path: URL, encoding: "utf8") => string;
}

async function readLocalText(relPath: string): Promise<string> {
  const mod = "node:fs";
  const fs = (await import(/* @vite-ignore */ mod)) as FsReadSync;
  return fs.readFileSync(new URL(relPath, import.meta.url), "utf8");
}

function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

function extractRootBlock(css: string): string {
  const clean = stripComments(css);
  const match = /:root\s*\{([\s\S]*?)\}/.exec(clean);
  if (!match) throw new Error("Missing :root block in antiSlopTokens.css");
  return match[1];
}

function extractTokens(rootBody: string): Map<string, string> {
  const map = new Map<string, string>();
  for (const raw of rootBody.split(";")) {
    const idx = raw.indexOf(":");
    if (idx === -1) continue;
    const name = raw.slice(0, idx).trim();
    const value = raw.slice(idx + 1).trim();
    if (name.startsWith("--fw-") && value) {
      map.set(name, value);
    }
  }
  return map;
}

describe("antiSlopTokens.css", () => {
  let tokenCss = "";
  let mainTsx = "";
  let cleanCss = "";
  let rootBody = "";
  let tokens = new Map<string, string>();
  let nonRootCss = "";

  beforeAll(async () => {
    tokenCss = await readLocalText("./antiSlopTokens.css");
    mainTsx = await readLocalText("../main.tsx");
    cleanCss = stripComments(tokenCss);
    rootBody = extractRootBlock(tokenCss);
    tokens = extractTokens(rootBody);
    nonRootCss = cleanCss.replace(/:root\s*\{[\s\S]*?\}/, "");
  });

  it("is imported first in desktop/src/main.tsx before App and styles.css", () => {
    const tokenImportIdx = mainTsx.indexOf('import "./styles/antiSlopTokens.css"');
    const appImportIdx = mainTsx.indexOf('import { App } from "./App"');
    const stylesImportIdx = mainTsx.indexOf('import "./styles.css"');
    expect(tokenImportIdx).toBeGreaterThan(-1);
    expect(appImportIdx).toBeGreaterThan(tokenImportIdx);
    expect(stylesImportIdx).toBeGreaterThan(tokenImportIdx);
  });

  it("defines the monochrome surface ladder, hairline border, text hierarchy, and semantic signals", () => {
    const requiredTokens = [
      "--fw-canvas",
      "--fw-surface-1",
      "--fw-surface-2",
      "--fw-surface-hover",
      "--fw-border-hairline",
      "--fw-text-primary",
      "--fw-text-secondary",
      "--fw-text-muted",
      "--fw-ok",
      "--fw-warn",
      "--fw-bad",
      "--fw-accent",
      "--fw-focus-ring",
    ];
    for (const token of requiredTokens) {
      expect(tokens.has(token), `Expected token ${token} to be defined`).toBe(true);
    }
    expect(tokens.get("--fw-border-hairline")).toMatch(/^1px solid\b/);
  });

  it("defines a strict 4px/8px spacing scale with exact multiples of 4px", () => {
    const expectedSpacing: Record<string, number> = {
      "--fw-space-1": 4,
      "--fw-space-2": 8,
      "--fw-space-3": 12,
      "--fw-space-4": 16,
      "--fw-space-6": 24,
    };
    for (const [token, expectedPx] of Object.entries(expectedSpacing)) {
      const val = tokens.get(token);
      expect(val, `Missing spacing token ${token}`).toBe(`${expectedPx}px`);
      expect(expectedPx % 4).toBe(0);
    }
  });

  it("defines instrument-panel typography and 1px hairline row utilities", () => {
    expect(cleanCss).toMatch(/\.fw-tabular\s*\{[^}]*font-variant-numeric:\s*tabular-nums/s);
    expect(cleanCss).toMatch(/\.fw-mono-meta\s*\{[^}]*font-family:\s*var\(--fw-font-mono\)/s);
    const metaSize = tokens.get("--fw-font-size-meta");
    expect(metaSize).toMatch(/^(11|12)px$/);
    expect(cleanCss).toMatch(/\.fw-hairline-row\s*\{[^}]*border:\s*var\(--fw-border-hairline\)/s);
    expect(cleanCss).toMatch(/\.fw-hairline-row\s*\{[^}]*box-shadow:\s*none/s);
  });

  it("enforces WCAG 2.2 AA :focus-visible rings across interactive controls and respects prefers-reduced-motion", () => {
    const focusMatch = /([^{}]+:focus-visible[^{}]*)\{([^}]*)\}/s.exec(cleanCss);
    expect(focusMatch).not.toBeNull();
    const selectorList = focusMatch![1];
    const body = focusMatch![2];

    for (const ctrl of ["button:focus-visible", "a:focus-visible", "input:focus-visible", "select:focus-visible", "[tabindex]:focus-visible"]) {
      expect(selectorList).toContain(ctrl);
    }
    expect(body).toMatch(/outline:\s*2px solid var\(--fw-focus-ring\)/);
    expect(body).toMatch(/outline-offset:\s*2px/);
    expect(cleanCss).toMatch(/@media\s*\(\s*prefers-reduced-motion:\s*reduce\s*\)/);
  });

  it("contains zero decorative gradient washes and zero raw hex magic numbers outside :root", () => {
    expect(cleanCss).not.toMatch(/(?:linear|radial|conic)-gradient\s*\(/i);
    expect(nonRootCss).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
  });

  it("defines control radius geometry for all 4 UI styles without overriding theme colors", () => {
    for (const style of ["glass", "gallery", "instrument", "material"]) {
      const pattern = new RegExp(`:root\\[data-design-theme="${style}"\\]\\s*\\{([^}]*)\\}`);
      const match = pattern.exec(cleanCss);
      expect(match, `Missing data-design-theme="${style}" rule`).not.toBeNull();
      expect(match![1]).toContain("--fw-control-radius:");
      expect(match![1]).not.toMatch(/--(?:bg|panel|accent|text|ink|surface|line)\b/);
    }
  });
});
