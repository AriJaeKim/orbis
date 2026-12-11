// Floating popovers and menus (Tools/delegate menu, live-chat presets, layout pickers) sit above
// the clear-glass canvas. They must use the named elevated dark glass scrim tokens: a near-opaque
// surface plus a strong backdrop blur, so content behind them never bleeds through. The canvas
// itself must stay untouched.
import { beforeAll, describe, expect, it } from "vitest";

interface FsReadSync {
  readFileSync: (path: URL, encoding: "utf8") => string;
}

async function readCss(relative: string): Promise<string> {
  const mod = "node:fs";
  const fs = (await import(/* @vite-ignore */ mod)) as FsReadSync;
  return fs.readFileSync(new URL(relative, import.meta.url), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
}

function ruleBody(css: string, selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = new RegExp(`(?:^|[}\\s])${escaped}\\s*\\{([^}]*)\\}`).exec(css);
  if (!match) throw new Error(`missing rule for ${selector}`);
  return match[1];
}

function declarations(body: string): Map<string, string> {
  const decls = new Map<string, string>();
  for (const raw of body.split(";")) {
    const colon = raw.indexOf(":");
    if (colon === -1) continue;
    decls.set(raw.slice(0, colon).trim().toLowerCase(), raw.slice(colon + 1).trim());
  }
  return decls;
}

const POPOVERS: Array<[file: string, selector: string]> = [
  ["./components/orchestrator-page/orchestratorPage.css", ".orch-menu"],
  ["./components/live-chat/live-chat.css", ".lc-popover"],
  ["./components/layout-canvas/layout-canvas.css", ".lc-picker-popover"],
];

describe("popover glass scrim", () => {
  let root: Map<string, string>;
  let styles: string;

  beforeAll(async () => {
    styles = await readCss("./styles.css");
    root = declarations(ruleBody(styles, ":root"));
  });

  it("defines named scrim tokens with a near-opaque surface and a strong blur", () => {
    const bg = root.get("--popover-scrim-bg") ?? "";
    const alpha = /rgba\(\s*\d+\s*,\s*\d+\s*,\s*\d+\s*,\s*([\d.]+)\s*\)/.exec(bg);
    expect(alpha, bg).not.toBeNull();
    expect(Number(alpha![1])).toBeGreaterThanOrEqual(0.9);

    const blur = /^(\d+)px$/.exec(root.get("--popover-scrim-blur") ?? "");
    expect(blur).not.toBeNull();
    expect(Number(blur![1])).toBeGreaterThanOrEqual(16);

    expect(root.get("--popover-scrim-filter")).toContain("blur(var(--popover-scrim-blur))");
    expect(root.has("--popover-scrim-border")).toBe(true);
    expect(root.has("--popover-scrim-shadow")).toBe(true);
  });

  it("falls back to an opaque surface when the user asks for reduced transparency", () => {
    expect(styles).toMatch(
      /@media\s*\(prefers-reduced-transparency:\s*reduce\)\s*\{\s*:root\s*\{[^}]*--popover-scrim-bg:\s*var\(--panel\)[^}]*--popover-scrim-filter:\s*none/,
    );
  });

  it.each(POPOVERS)("%s %s uses the scrim tokens", async (file, selector) => {
    const decls = declarations(ruleBody(await readCss(file), selector));
    expect(decls.get("background")).toMatch(/^var\(--popover-scrim-bg\b/);
    expect(decls.get("border")).toContain("var(--popover-scrim-border");
    expect(decls.get("backdrop-filter")).toMatch(/^var\(--popover-scrim-filter\b/);
    expect(decls.get("-webkit-backdrop-filter")).toMatch(/^var\(--popover-scrim-filter\b/);
  });

  it("leaves the main canvas surfaces without the scrim", () => {
    for (const selector of ["body", ".shell", ".content"]) {
      const body = ruleBody(styles, selector);
      expect(body, selector).not.toContain("popover-scrim");
      expect(body, selector).not.toContain("backdrop-filter");
    }
  });
});
