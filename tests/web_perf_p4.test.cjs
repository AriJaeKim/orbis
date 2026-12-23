const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const web = path.join(__dirname, "..", "web");
const html = fs.readFileSync(path.join(web, "index.html"), "utf8").replace(/\r\n/g, "\n");
const styles = path.join(web, "assets", "styles");
const sources = [["index.html", html], ...fs.readdirSync(styles).filter(n => n.endsWith(".css"))
  .map(n => [n, fs.readFileSync(path.join(styles, n), "utf8")])]
  .map(([name, text]) => [name, text.replace(/\/\*[\s\S]*?\*\//g, "")]);
const costly = /(^|,)\s*(width|height|min-width|min-height|max-width|max-height|margin[\w-]*|padding[\w-]*|top|left|right|bottom|box-shadow|all)\b/;
const section = (start, end) => {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
};

test("no transition or keyframe animates layout properties or box-shadow", () => {
  const offenders = [];
  for (const [name, text] of sources) {
    for (const m of text.matchAll(/(?<![-\w])transition(?:-property)?\s*:\s*([^;{}"'`<>]+)/g)) {
      if (costly.test(m[1].replace(/\([^)]*\)/g, ""))) offenders.push(name + ": " + m[1].trim());
    }
    for (const m of text.matchAll(/@keyframes\s+([\w-]+)\s*\{((?:[^{}]*\{[^{}]*\})*)\s*\}/g)) {
      if (/(?<![-\w])(box-shadow|width|height|margin|padding|top|left)\s*:/.test(m[2])) offenders.push(name + ": @keyframes " + m[1]);
    }
  }
  assert.deepEqual(offenders, []);
});

test("list cards and phones carry no backdrop blur and reduced motion is honoured", () => {
  const perf = section('<style id="fwPerfP4Css">', "</style>");
  assert.match(perf, /\.card, \.panel[^{]*\{[^}]*backdrop-filter: none !important/);
  assert.match(perf, /pointer: coarse\), \(max-width: 768px\)[\s\S]*backdrop-filter: none !important/);
  assert.match(perf, /prefers-reduced-motion: reduce/);
  assert.match(perf, /content-visibility: auto; contain: layout style;/);
});

test("a tab swap keeps cached cards and renders only after the swapped panel paints", () => {
  const calls = [], painted = [];
  const classes = { toggle() {} };
  const context = {
    state: {}, liveData: {}, orbitEngine: null, $: () => null,
    document: { querySelectorAll: () => [{ id: "tab-quotas", classList: classes, getAttribute: () => "project" }] },
    window: { dispatchEvent() {}, requestAnimationFrame() {} },
    CustomEvent: class {}, fwAfterPaint: work => painted.push(work), saveLivePrefs() {},
    invalidateLiveRenderFingerprints: () => calls.push("invalidate"),
    renderQuotas: force => calls.push("quotas:" + force),
    renderFleet: force => calls.push("fleet:" + force),
    renderOverviewStatus: force => calls.push("overview:" + force)
  };
  context.window.window = context.window;
  vm.createContext(context);
  vm.runInContext(section("  function switchTab(tabName) {", "  function updateOrbitLauncherSummary"), context);
  context.switchTab("quotas");
  assert.deepEqual(calls, []);
  painted.splice(0).forEach(work => work());
  assert.deepEqual(calls, ["quotas:false"]);
  context.switchTab("fleet");
  context.switchTab("overview");
  calls.length = 0;
  painted.splice(0).forEach(work => work());
  assert.deepEqual(calls, ["overview:false"], "a tab left before painting is not rendered");
});

test("typing in the open Settings sheet holds background hydration", () => {
  const focused = inSheet => ({ tagName: "INPUT", closest: () => inSheet ? {} : null });
  const context = { document: { querySelector: s => s === "dialog[open]" ? null : { contains: () => false }, activeElement: focused(true) } };
  vm.createContext(context);
  vm.runInContext(section("  function shouldSkipBackgroundHydrate() {", "  function capturePollUiState"), context);
  assert.equal(context.shouldSkipBackgroundHydrate(), true);
  context.document.activeElement = focused(false);
  assert.equal(context.shouldSkipBackgroundHydrate(), false);
});

const desktopCss = () => {
  const root = require("node:path").join(__dirname, "..", "desktop", "src");
  const fs = require("node:fs");
  return fs.readdirSync(root, { recursive: true, encoding: "utf8" })
    .filter((name) => name.endsWith(".css"))
    .map((name) => [name, fs.readFileSync(require("node:path").join(root, name), "utf8").replace(/\/\*[\s\S]*?\*\//g, "")]);
};

test("desktop CSS never transitions layout properties or box-shadow", () => {
  const layout = /(^|,)\s*(width|height|min-width|min-height|max-width|max-height|margin[\w-]*|padding[\w-]*|top|left|right|bottom|box-shadow|all)\b/;
  const offenders = desktopCss().flatMap(([name, css]) => [...css.matchAll(/(?<![-\w])transition(?:-property)?\s*:\s*([^;}]+)/g)]
    .filter((match) => layout.test(match[1].replace(/\([^)]*\)/g, ""))).map((match) => `${name}: ${match[1]}`));
  require("node:assert/strict").deepEqual(offenders, []);
});

test("desktop CSS drops blur from repeated cards and on phones, and honours reduced motion", () => {
  const assert = require("node:assert/strict");
  const perf = desktopCss().find(([name]) => name.endsWith("perf.css"))?.[1] ?? "";
  assert.match(perf, /\.ts-card\s*\{[^}]*backdrop-filter:\s*none !important/);
  assert.match(perf, /pointer: coarse\), \(max-width: 768px\)[\s\S]*backdrop-filter:\s*none !important/);
  assert.match(perf, /prefers-reduced-motion: reduce/);
});
