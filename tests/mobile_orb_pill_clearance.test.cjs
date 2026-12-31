const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const ROOT = join(__dirname, "..");
const css = readFileSync(join(ROOT, "web", "assets", "styles", "header-gestures-polish.css"), "utf8");
const orbBubbleCss = readFileSync(join(ROOT, "web", "assets", "styles", "gemini-design-system-b.css"), "utf8");

function mobileBlockContaining(selector) {
  const at = css.indexOf(`${selector} {`);
  assert.notEqual(at, -1, `missing rule for ${selector}`);
  const media = css.lastIndexOf("@media (max-width: 1023px)", at);
  assert.notEqual(media, -1, `${selector} must sit inside the mobile media query`);
  const end = css.indexOf("}", at);
  return css.slice(at, end);
}

test("mobile floating pill row reserves the Orbit bubble's footprint", () => {
  const rule = mobileBlockContaining("html body #orchPage .orch-compose .orch-floating-bar");
  assert.match(rule, /padding-inline-end:\s*var\(--fw-nav-orb-clearance\)\s*!important/);
  assert.match(rule, /overflow-x:\s*auto\s*!important/);
  assert.match(rule, /touch-action:\s*pan-x\s*!important/);
  assert.match(rule, /justify-content:\s*safe center\s*!important/);
});

test("mobile pills keep their size so the row scrolls instead of squeezing them", () => {
  const rule = mobileBlockContaining("html body #orchPage .orch-compose .orch-floating-bar > *");
  assert.match(rule, /flex-shrink:\s*0\s*!important/);
});

test("clearance is derived from the bubble's size, edge inset and gap, scaled with the menu", () => {
  assert.match(css, /--fw-nav-orb-clearance:\s*calc\(\s*\(var\(--fw-nav-orb-size\) \+ var\(--fw-nav-orb-inset\) \+ var\(--fw-nav-orb-gap\)\) \* var\(--fw-menu-scale, 1\)\s*\)/);
});

test("the Orbit bubble is sized and placed from the same tokens", () => {
  const start = orbBubbleCss.indexOf("/* Draggable floating Orbit bubble");
  assert.notEqual(start, -1);
  const block = orbBubbleCss.slice(start, orbBubbleCss.indexOf("z-index: 48", start));
  assert.match(block, /right:\s*var\(--fw-nav-orb-inset, 14px\)\s*!important/);
  assert.match(block, /width:\s*var\(--fw-nav-orb-size, 50px\)\s*!important/);
  assert.match(block, /height:\s*var\(--fw-nav-orb-size, 50px\)\s*!important/);
});

test("clearance rule outranks the docked-chat floating bar rule", () => {
  // `#orchPage.is-docked-main .orch-floating-bar` is (1,2,0); ours must be higher.
  const ours = "html body #orchPage .orch-compose .orch-floating-bar";
  const ids = (ours.match(/#/g) || []).length;
  const classes = (ours.match(/\./g) || []).length;
  const types = ours.split(/\s+/).filter((part) => /^[a-z]/.test(part)).length;
  assert.ok(ids === 1 && (classes > 2 || (classes === 2 && types > 0)), `${ours} specificity too low`);
});
