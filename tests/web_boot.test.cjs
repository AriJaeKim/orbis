"use strict";
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const test = require("node:test");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const { rawPage, bundle } = require("./support/web_page.cjs");

function open(t, prefs, setup) {
  const dom = new JSDOM(rawPage(), { runScripts: "outside-only", url: "https://orbis.test/" });
  t.after(() => dom.window.close());
  const win = dom.window;
  win.localStorage.setItem("fw_live_prefs", JSON.stringify(prefs));
  const doc = win.document;
  assert.deepEqual([...doc.scripts].filter(s => s.src).map(s => [s.src, s.defer]), [
    ["https://orbis.test/assets/bundles/boot-appearance.js", true],
  ]);
  setup?.(win);
  win.eval(bundle("boot-appearance.js").replace('import("/assets/generated/v1-routes.js")', "window.routes"));
  return win;
}

// The page, its stylesheet, its script and the generated route table are the only cold static files.
const MAX_COLD_BOOT_BYTES = 395_000;
const MAX_PAGE_BYTES = 350_000;

test("the cold page and its boot files stay inside the boot budget", () => {
  const page = rawPage();
  const bytes = Buffer.byteLength(page);
  assert.ok(bytes <= MAX_PAGE_BYTES, `web/index.html: ${bytes} bytes`);
  const script = bundle("boot-appearance.js");
  const imports = [...script.matchAll(/\bimport\s*\(\s*"([^"]+)"\s*\)/g)].map(match => match[1]);
  assert.deepEqual(imports, ["/assets/generated/v1-routes.js"]);
  const routes = readFileSync(join(__dirname, "../web", imports[0]), "utf8");
  assert.doesNotMatch(routes, /^\s*import\b|\bfrom\s*["']/m);
  const total = bytes + [bundle("boot.css"), script, routes].reduce((sum, text) => sum + Buffer.byteLength(text), 0);
  assert.ok(total <= MAX_COLD_BOOT_BYTES, `cold boot: ${total} bytes`);
  assert.doesNotMatch(bundle("boot.css"), /@import|url\(/);
  const images = page.match(/data:image\/[^"]+/g);
  assert.equal(new Set(images).size, images.length, "an inline image is repeated");
  const { document } = new JSDOM(page).window;
  for (const image of document.images) assert.match(image.getAttribute("src") ?? "data:", /^data:/);
});

test("the sidebar reuses the header logo before the dashboard activates", t => {
  const doc = open(t, {}).document;
  const header = doc.getElementById("fwHeaderBrandLogo").src;
  assert.match(header, /^data:image\/png;base64,/);
  assert.equal(doc.getElementById("fwSidebarBrandLogo").src, header);
});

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

test("Now hydrates native meters before idle activation, even with provider config", async t => {
  const requests = [], timers = [];
  const win = open(t, {}, w => {
    Object.defineProperty(w.document, "hidden", { value: false });
    w.routes = { V1_ROUTES: { getLive: "/v1/live", getStatus: "/v1/status" } };
    w.setTimeout = (callback, ms) => timers.push({ callback, ms });
    const epoch = Math.floor(w.Date.now() / 1000);
    w.Date.now = () => epoch * 1000;
    w.fetch = async path => {
      requests.push(path);
      return { ok: true, json: async () => path === "/v1/status" ? { estop: { active: false } } : {
        providers: { claude: { name: "Claude" } },
        status: { meters: {
          claude: { ok: true, five_hour: { pct: 42, resets_at_epoch: epoch + 7200 } },
          codex: { ok: true, primary: { pct: 61, window_min: 10080, resets_at_epoch: epoch + 90000 } },
          gemini: { ok: true, primary: { pct: 0 } },
        } },
      } };
    };
  });
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(requests, ["/v1/live", "/v1/status"]);
  const text = win.document.getElementById("homeCockpit").textContent;
  for (const value of ["5h 42%", "7d 61%", "5h 0%", "2h 0m", "1d 1h"]) assert.ok(text.includes(value), value);
  assert.equal(win.document.querySelectorAll("script[src]").length, 1);
  const loaded = [];
  win.HTMLTemplateElement.prototype.before = tag => { loaded.push(tag.src); tag.onload(); };
  timers.find(timer => timer.ms === 1500).callback();
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(loaded.some(src => src?.endsWith("/assets/bundles/dashboard.js")));
  assert.equal(win.document.documentElement.hasAttribute("data-fw-boot"), false);
});

test("optional asset failure still restores the dashboard and replays navigation", async t => {
  const win = open(t, {});
  const warnings = [], actions = [];
  win.console.warn = error => warnings.push(error.message);
  win.fwHomeCockpit = { navigate: id => actions.push(id) };
  win.document.getElementById("fwBootStyle").remove();
  let failed = false, moduleLoaded = false;
  win.HTMLTemplateElement.prototype.before = tag => {
    if (!failed && tag.src?.endsWith("/assets/connect_guide.js")) {
      failed = true;
      tag.onerror();
    } else {
      if (tag.type === "module") moduleLoaded = true;
      tag.onload();
    }
  };
  win.document.querySelector('[data-home-nav="settings"]').click();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(warnings.length, 1);
  assert.equal(moduleLoaded, true);
  assert.deepEqual(actions, ["settings"]);
  assert.equal(win.document.documentElement.hasAttribute("aria-busy"), false);
});

test("Now preserves quick-access button DOM and focus across empty -> live hydration", async t => {
  const timers = [];
  const win = open(t, {}, w => {
    Object.defineProperty(w.document, "hidden", { value: false });
    w.routes = { V1_ROUTES: { getLive: "/v1/live", getStatus: "/v1/status" } };
    w.setTimeout = (callback, ms) => timers.push({ callback, ms });
    const epoch = Math.floor(w.Date.now() / 1000);
    w.Date.now = () => epoch * 1000;
    w.fetch = async path => ({
      ok: true,
      json: async () => path === "/v1/status" ? { estop: { active: false } } : {
        status: { meters: { claude: { ok: true, five_hour: { pct: 55, resets_at_epoch: epoch + 3600 } } } },
      },
    });
  });
  const doc = win.document;
  const beforeBtns = [...doc.querySelectorAll("button[data-home-nav]")];
  assert.equal(beforeBtns.length, 9);
  beforeBtns[0].focus();
  assert.equal(doc.activeElement, beforeBtns[0]);
  await new Promise(resolve => setImmediate(resolve));
  const afterBtns = [...doc.querySelectorAll("button[data-home-nav]")];
  assert.equal(afterBtns.length, 9);
  beforeBtns.forEach((btn, idx) => assert.equal(afterBtns[idx], btn));
  assert.equal(doc.activeElement, beforeBtns[0]);
  assert.ok(doc.getElementById("homeCockpit").textContent.includes("5h 55%"));
});
