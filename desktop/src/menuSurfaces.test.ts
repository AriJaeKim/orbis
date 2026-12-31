import { expect, it } from "vitest";

const fsMod = "node:fs";
const fs = await import(/* @vite-ignore */ fsMod);
const themeParityCss = fs.readFileSync("../web/assets/styles/theme-surface-parity-20261211-a.css", "utf8")
  + "\n" + fs.readFileSync("../web/assets/styles/theme-surface-parity-20261211-b.css", "utf8");
const [beforeGlass] = themeParityCss.split("@layer ultra-clear {");
const menus = beforeGlass.split("@layer menu-surfaces {")[1];

function luminance(hex: string) {
  const [r, g, b] = hex.match(/../g)!.map(pair => {
    const channel = parseInt(pair, 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function parseHex(expr: string): string {
  const trimmed = expr.trim();
  const mixMatch = trimmed.match(/^color-mix\(in srgb,\s*(.+?)\s+(\d+(?:\.\d+)?)%,\s*(.+)\)$/i);
  if (mixMatch) {
    const [, firstExpr, pctText, secondExpr] = mixMatch;
    const w = parseFloat(pctText) / 100;
    const rgb = (hex: string) => hex.match(/../g)!.map(pair => parseInt(pair, 16));
    const a = rgb(parseHex(firstExpr));
    const b = rgb(parseHex(secondExpr));
    return a.map((v, i) => Math.round(v * w + b[i] * (1 - w)).toString(16).padStart(2, "0")).join("");
  }
  const varMatch = trimmed.match(/^var\(--[a-z0-9-]+,\s*#([a-f0-9]{6})\)$/i);
  if (varMatch) return varMatch[1];
  const hexMatch = trimmed.match(/^#([a-f0-9]{6})$/i);
  if (hexMatch) return hexMatch[1];
  throw new Error(`Unsupported color expression: ${expr}`);
}

it.each(["dark", "light"])("keeps %s native choices opaque and readable on every surface", theme => {
  const palette = menus.split(theme === "dark" ? ":root {" : ':root[data-theme="light"] {')[1].split("}")[0];
  const raw = (name: string) => palette.match(new RegExp(`--menu-${name}:\\s*([^;]+);`, "i"))![1].trim();
  expect(raw("paper")).toMatch(/^var\(--bg-(raised|card),\s*#[a-f0-9]{6}\)$/i);
  expect(raw("text")).toMatch(/^var\(--ink,\s*#[a-f0-9]{6}\)$/i);
  expect(raw("selected")).toMatch(/^color-mix\(in srgb,\s*var\(--accent,\s*#[a-f0-9]{6}\)\s+\d+(?:\.\d+)?%,\s*var\(--bg-(raised|card),\s*#[a-f0-9]{6}\)\)$/i);
  const value = (name: string) => luminance(parseHex(raw(name)));
  for (const fill of ["paper", "selected"]) {
    const [low, high] = [value("text"), value(fill)].sort((a, b) => a - b);
    expect((high + 0.05) / (low + 0.05)).toBeGreaterThanOrEqual(4.5);
  }
  expect(menus).toContain(`color-scheme: ${theme} !important`);
  expect(menus.match(/select :is\(option, optgroup\)\s*{([^}]+)/)![1]).toContain("background: var(--menu-paper) !important");
});

it("protects floating menus before the important Ultra Clear card layer", () => {
  const rule = menus.split("background: var(--menu-fill) !important")[0].split("}").pop()!;
  for (const selector of ["#composerToolsMenu", "#orchToolsMenu", ".fw-menu", ".fw4-dd-panel",
    ".mode-switcher-menu", ".composer-target-menu", ".fw-ms-panel", ".fw-mode-picker-sheet"]) {
    expect(rule).toContain(selector);
  }
  expect(menus).toMatch(/backdrop-filter: (var\(--menu-blur\) !important);\s*-webkit-backdrop-filter: \1;/);
});
