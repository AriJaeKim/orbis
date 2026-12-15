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

it.each(["dark", "light"])("keeps %s native choices opaque and readable on every surface", theme => {
  const palette = menus.split(theme === "dark" ? ":root {" : ':root[data-theme="light"] {')[1].split("}")[0];
  const value = (name: string) => luminance(palette.match(new RegExp(`--menu-${name}: #([a-f0-9]{6});`, "i"))![1]);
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
