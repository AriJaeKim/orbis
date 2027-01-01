const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync, readdirSync } = require("node:fs");
const { join } = require("node:path");

const web = join(__dirname, "..", "web");
const read = file => readFileSync(join(web, file), "utf8");
const html = require("./support/web_page.cjs").dashboardPage();
const css = readdirSync(join(web, "assets", "styles")).map(file => read(join("assets", "styles", file))).join("\n")
  + (html.match(/<style\b[\s\S]*?<\/style>/g) || []).join("\n");

test("stylesheets use state classes that state_classes.js maintains, never :has()", () => {
  assert.doesNotMatch(css, /:has\(/);
  const script = read("assets/state_classes.js");
  const managed = [...script.matchAll(/set\(\w+, "(fw-[a-z-]+)"/g)].map(match => match[1]);
  assert.ok(managed.length > 15);
  assert.deepEqual(managed.filter(name => !new RegExp("\\." + name + "(?![a-z-])").test(css)), []);
});

test("the map mode buttons stay as a fallback only until the mode dropdown mounts", async t => {
  const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
  const { window } = new JSDOM('<div id="orbStageShell"><div id="orb-title-bar"></div></div>', { runScripts: "outside-only", pretendToBeVisual: true });
  t.after(() => window.close());
  window.eval(read("assets/state_classes.js"));
  await new Promise(resolve => setTimeout(resolve));
  const stage = window.document.getElementById("orbStageShell");
  assert.equal(stage.classList.contains("fw-has-viz-select"), false);
  const select = window.document.createElement("select");
  select.id = "fw5VizModeSelect";
  window.document.getElementById("orb-title-bar").append(select);
  await new Promise(resolve => setTimeout(resolve));
  assert.equal(stage.classList.contains("fw-has-viz-select"), true);
  assert.match(read("assets/styles/settings-overhaul.css"), /#orbStageShell:not\(\.fw-has-viz-select\) #fwxVizModes \{ display: flex !important; \}/);
});

test("paced intervals slow down when idle and recover on interaction", t => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: 1_000_000 });
  const source = html.match(/<script id="fwVisibleTimers">([\s\S]*?)<\/script>/)[1];
  const document = Object.assign(new EventTarget(), { hidden: false });
  const context = { document, setInterval, clearInterval, setTimeout, clearTimeout, Date, Event };
  const api = vm.runInNewContext(source + "\n({fwVisibleInterval, fwBusy})", context);
  let calls = 0;
  api.fwVisibleInterval(() => calls++, 1000, 10000);
  const run = seconds => { for (let i = 0; i < seconds; i++) t.mock.timers.tick(1000); };
  run(30);
  assert.equal(calls, 3);
  document.dispatchEvent(new Event("keydown"));
  run(5);
  assert.equal(calls, 8);
  run(20);
  calls = 0;
  context.__fwOrchIsRunning = () => true;
  run(5);
  assert.equal(calls, 5, "running work keeps the active cadence");
  context.__fwOrchIsRunning = () => false;
  assert.equal(api.fwBusy(), false);
  context.__fwAllDelegates = [{ state: "working" }];
  assert.equal(api.fwBusy(), true, "a working delegate counts as busy");
});

test("the one-second header tick does not request status", () => {
  const tick = html.slice(html.indexOf("function updateLiveHeaderStatus()"), html.indexOf("function hydrateFromLive("));
  assert.ok(tick.length > 0);
  assert.doesNotMatch(tick, /refreshOrchLiveStatus/);
});
