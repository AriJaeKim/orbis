const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const html = ["a", "b"]
  .map(s => readFileSync(join(__dirname, `../web/assets/styles/theme-surface-parity-20261211-${s}.css`), "utf8"))
  .join("");
test("only wide, fine-pointer glass dialogs get paired backdrop blur", () => {
  const perf = readFileSync(join(__dirname, "../web/assets/bundles/perf-p4.css"), "utf8");
  const media = perf.split("@media (min-width: 769px) and (pointer: fine) {")[1].split("}")[0];
  assert.match(media, /^\s*:root\[data-design-theme="glass"\] body > dialog:modal:not\(#orchPageOverlay\)\s*\{\s*-webkit-backdrop-filter: blur\(8px\);\s*backdrop-filter: blur\(8px\);\s*$/);
  assert.doesNotMatch(perf.replace(media, ""), /backdrop-filter:\s*blur\(/);
});

const ultra = ':root[data-fw-surface="ultra_clear"]';
const layer = html.split("@layer ultra-overlays {")[1]?.split("@layer appearance-dialogs {")[0];

test("Ultra Clear overlay fills stay legible without blur in dark and light", () => {
  for (const [theme, rgb, floor] of [["", "15, 20, 32", 0.88], ['[data-theme="light"]', "255, 255, 255", 0.86]]) {
    const tokens = html.split(ultra + theme + " {").map(s => s.split("}")[0])
      .find(s => s.includes("--u-overlay:"));
    const [, color, alpha] = tokens.match(/--u-overlay: rgba\(([\d, ]+), ([\d.]+)\);\r\n/);
    assert.equal(color, rgb);
    assert.ok(Number(alpha) >= floor && Number(alpha) < 1);
  }
});

test("Ultra Clear prioritizes drawers and Side Chat without covering the main chat", () => {
  assert.ok(layer && !/(?<!\r)\n/.test(layer), "keep the overlay CSS in CRLF");
  const [selectors, declarations] = layer.split(ultra + " body :is(")[1].split(") {");
  const targets = selectors.trim().split(/,\s*/);
  for (const target of [
    "#sideToggle", "#sideChat", "#sidebar", "#fwChatsSidebar", "#fwRightDrawer",
    ".orch-t3-drawer", ".orbis-flow__drawer", "#settingsSheet", ".fws-dialog", "dialog[open]:not(#orchPageOverlay)",
    ".fw-mode-picker-sheet", ".fw-thread-actions-sheet", ".orch-delegate-sheet",
  ]) assert.ok(targets.includes(target), target);
  for (const canvas of ["dialog[open]", "#orchPageOverlay", "#orchStream", ".fw-chats-main", ".card"]) {
    assert.ok(!targets.includes(canvas), canvas);
  }
  assert.match(declarations, /background: var\(--u-overlay\) !important/);
  assert.doesNotMatch(layer, /backdrop-filter/);
  assert.match(layer.split(ultra + " body #sideToggle {")[1], /border: 1px solid color-mix\(in srgb, var\(--ink\) 40%, transparent\) !important/);
});
