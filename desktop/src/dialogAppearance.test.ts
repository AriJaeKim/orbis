import { expect, it } from "vitest";

const fsMod = "node:fs";
const fs = await import(/* @vite-ignore */ fsMod);
const themeParityCss = fs.readFileSync("../web/assets/styles/theme-surface-parity-20261211-a.css", "utf8")
  + "\n" + fs.readFileSync("../web/assets/styles/theme-surface-parity-20261211-b.css", "utf8");
const [dialogs, menus] = themeParityCss.replaceAll("\r\n", "\n").split("@layer appearance-dialogs {")[1].split("@layer menu-surfaces {");

it.each(["ultra_clear", "transparent"])("applies %s glass to both dialogs without repainting native choices", mode => {
  const surface = `[data-fw-surface="${mode}"]`;
  const cards = dialogs.slice(dialogs.indexOf(":is(.fw-mode-picker-opt,"), dialogs.indexOf("  }\n  :root:is("));
  const sheets = dialogs.slice(dialogs.lastIndexOf(":root:is("));
  for (const rule of [cards, sheets]) {
    expect(rule).toContain(surface);
    expect(rule).toContain("border-color: var(--u-line)");
    expect(rule).toMatch(/backdrop-filter: (var\(--u-surface-blur\) !important);\s*-webkit-backdrop-filter: \1;/);
  }
  for (const selector of [".fw-mode-picker-opt", ".settings-page-tabs", ".settings-page-tab,", ".setting-group", "textarea", "input:is("]) {
    expect(cards.split("{")[0]).toContain(selector);
  }
  expect(cards).toContain("background: var(--u-card)");
  expect(cards).toContain("color: var(--ink)");
  expect(cards).not.toContain("select");
  expect(sheets).toMatch(/:is\(\.fw-mode-picker-sheet, #settingsSheet\)\s*\{\s*background: var\(--u-surface\)/);
  expect(sheets).toContain("border-color: var(--accent)");
  const blur = sheets.split("{")[1];
  for (const selector of [".fw-mode-picker-backdrop", "#settingsBackdrop", ".fw-mode-picker-sheet", "#settingsSheet select"]) {
    expect(blur).toContain(selector);
  }
  expect(sheets.split("{")[2]).not.toMatch(/background|color:/);
  expect(menus).toMatch(/select\s*\{[^}]*background-color: var\(--menu-field\) !important/);
  expect(menus).toMatch(/select :is\(option, optgroup\)\s*\{[^}]*background: var\(--menu-paper\) !important/);
});
