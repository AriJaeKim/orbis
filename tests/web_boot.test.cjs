"use strict";
const assert = require("node:assert/strict");
const test = require("node:test");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const { rawPage, bundle } = require("./support/web_page.cjs");

function open(t, prefs) {
  const dom = new JSDOM(rawPage(), { runScripts: "outside-only", url: "https://orbis.test/" });
  t.after(() => dom.window.close());
  const win = dom.window;
  win.localStorage.setItem("fw_live_prefs", JSON.stringify(prefs));
  const doc = win.document;
  assert.deepEqual([...doc.scripts].filter(s => s.src).map(s => [s.src, s.defer]), [
    ["https://orbis.test/assets/bundles/boot-appearance.js", true],
  ]);
  // jsdom starts hidden. No timer, network access or automatic runtime load.
  win.eval(bundle("boot-appearance.js"));
  return win;
}

test("the same live Now controls boot in each theme without opening another surface", t => {
  for (const [theme, themeId] of [["dark", "obsidian"], ["light", "alabaster"],
    ["high-contrast", "high-contrast"], ["dark", "xreal-hud"]]) {
    const doc = open(t, { theme, themeId }).document;
    assert.equal(doc.documentElement.dataset.theme, theme);
    assert.equal(doc.documentElement.dataset.themeId, themeId);
    assert.equal(doc.querySelectorAll("button[data-home-nav]").length, 9);
    assert.ok(doc.getElementById("fwBootDetails"));
    assert.equal(doc.querySelectorAll("script[src]").length, 1);
    assert.match(doc.getElementById("homeCockpit").textContent, /Unknown/);
  }
});

test("first interaction activates every runtime dependency once and replays the destination", async t => {
  const win = open(t, { tab: "home" });
  const doc = win.document;
  const original = [...doc.querySelectorAll("template[data-fw-runtime]")]
    .flatMap(tag => [...tag.content.children]);
  const groups = [[], [], [], []];
  for (const tag of original) {
    assert.ok(["LINK", "SCRIPT"].includes(tag.tagName));
    const group = tag.href ? 0 : tag.type === "module" ? 3 : tag.defer ? 2 : 1;
    groups[group].push(tag);
  }
  const loaded = [], actions = [];
  win.fwHomeCockpit = { navigate: id => actions.push(id) };
  win.HTMLTemplateElement.prototype.before = function (tag) {
    if (tag.tagName === "SCRIPT") assert.equal(tag.async, false);
    loaded.push(tag);
    queueMicrotask(() => tag.onload());
  };
  const first = doc.querySelector('[data-home-nav="settings"]');
  first.click();
  first.click();
  await new Promise(resolve => setImmediate(resolve));
  const spec = tag => [tag.getAttribute("src") || tag.getAttribute("href"), tag.id, tag.type, {...tag.dataset}];
  assert.deepEqual(loaded.map(spec), groups.flat().map(spec));
  assert.deepEqual(actions, ["settings"]);
  assert.equal(doc.querySelectorAll("template[data-fw-runtime]").length, 0);
  assert.equal(doc.documentElement.hasAttribute("data-fw-boot"), false);
});
