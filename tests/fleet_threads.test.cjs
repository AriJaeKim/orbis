"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const { createRequire } = require("node:module");
const { JSDOM } = createRequire(require.resolve("../desktop/package.json"))("jsdom");
const asset = file => fs.readFileSync("web/assets/" + file, "utf8");

const flush = () => new Promise(resolve => setImmediate(resolve));
const reading = name => ({
  ok: true, json: async () => ({ hosts: [{ host_name: name, status: "online", threads: [] }] }),
});

async function setup(t, fetch) {
  const dom = new JSDOM('<section id="tab-fleet"><div id="fleetThreads"></div></section>',
    { runScripts: "outside-only", pretendToBeVisual: true });
  const win = dom.window;
  t.after(() => win.close());
  let tick;
  win.fwVisibleInterval = fn => { tick = fn; };
  win.fwPrivateFetch = fetch;
  win.routes = await import("data:text/javascript;base64," + Buffer.from(asset("generated/v1-routes.js")).toString("base64"));
  win.eval(asset("operator_panel.js"));
  win.eval(asset("bundles/fleet-threads.js").replace('import("/assets/generated/v1-routes.js")', "Promise.resolve(window.routes)"));
  const tab = win.document.getElementById("tab-fleet");
  const root = win.document.getElementById("fleetThreads");
  return { tick, root, tab, hide(hidden) {
    Object.defineProperty(win.document, "hidden", { configurable: true, value: hidden });
    win.document.dispatchEvent(new win.Event("visibilitychange"));
  } };
}

test("Fleet marks retained rows stale on tab and page resume and discards a late body", async t => {
  const old = Promise.withResolvers();
  const current = Promise.withResolvers();
  const signals = [];
  const { root, tab, hide, tick } = await setup(t, async (_, { signal }) => {
    signals.push(signal);
    if (signals.length === 1) return reading("Initial");
    if (signals.length === 2) return { ok: true, json: () => old.promise };
    return current.promise;
  });
  tab.classList.add("is-active");
  await flush();
  assert.match(root.textContent, /0 active/);
  tab.classList.remove("is-active");
  await flush();
  tab.classList.add("is-active");
  await flush();
  assert.match(root.querySelector('[role="status"]').textContent, /refreshing/i);
  assert.match(root.textContent, /Initial/);
  assert.doesNotMatch(root.textContent, /0 active/);
  assert.equal(root.querySelector(".tag.ok"), null);
  hide(true);
  assert.equal(signals[1].aborted, true);
  hide(false);
  const resumed = tick();
  await flush();
  assert.equal(signals.length, 3);
  assert.match(root.textContent, /refreshing/i);
  current.resolve(reading("Current"));
  await resumed;
  old.resolve(await reading("Old").json());
  await flush();
  assert.match(root.textContent, /Current/);
  assert.match(root.textContent, /0 active/);
  assert.doesNotMatch(root.textContent, /Old|refreshing/i);
});

test("a timed-out request releases the next Fleet poll even if fetch ignores abort", async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const stalled = Promise.withResolvers();
  const signals = [];
  const { root, tab, tick } = await setup(t, (_, { signal }) => {
    signals.push(signal);
    return signals.length === 1 ? stalled.promise : Promise.resolve(reading("Recovered"));
  });
  tab.classList.add("is-active");
  await flush();
  await tick();
  assert.equal(signals.length, 1);
  // Abort listeners run synchronously. A replacement poll must own its own slot immediately.
  let resumed;
  signals[0].addEventListener("abort", () => { resumed = tick(); });
  t.mock.timers.tick(10000);
  assert.equal(signals[0].aborted, true);
  assert.match(root.textContent, /unavailable/);
  await resumed;
  assert.equal(signals.length, 2);
  stalled.reject(new Error("late failure"));
  await flush();
  assert.match(root.textContent, /Recovered/);
});

test("Fleet renders host badges and live work, pauses hidden polls and never invents an offline count", async t => {
  const html = require("./support/web_page.cjs").rawPage();
  assert.ok(html.includes('src="/assets/bundles/fleet-threads.js"'));
  const dom = new JSDOM(html.slice(html.indexOf('<section class="tab-panel" id="tab-fleet"'),
    html.indexOf("<!-- SIMPLE FLEET")), { url: "https://localhost/", runScripts: "outside-only", pretendToBeVisual: true });
  const win = dom.window;
  t.after(() => win.close());
  let tick;
  const requests = [];
  win.fwVisibleInterval = fn => { tick = fn; };
  const dashboard = require("./support/web_page.cjs").bundle("dashboard.js");
  win.eval(dashboard.slice(dashboard.indexOf('let harnessBearer = "";'), dashboard.indexOf("window.sendProjectPrompt ="))
    + 'harnessBearer = "synthetic";');
  win.fetch = async (path, options) => {
    requests.push({ path, options });
    return { ok: true, json: async () => ({ hosts: [
      { host_name: "Local", status: "online", is_local: true, threads: [] },
      { host_name: "Desk", status: "online", threads: [
        { title: "<img>", model: "Model B", status: "running", current_activity: "Testing" },
      ] },
      { host_name: "Busy", status: "pending", threads: null },
      { host_name: "Away", status: "offline", threads: null },
    ] }) };
  };
  win.routes = await import("data:text/javascript;base64," + Buffer.from(asset("generated/v1-routes.js")).toString("base64"));
  win.eval(asset("operator_panel.js"));
  win.eval(asset("bundles/fleet-threads.js").replace('import("/assets/generated/v1-routes.js")', "Promise.resolve(window.routes)"));
  assert.throws(() => win.fwPrivateFetch("/v1/fleet/threads/extra"), /Unexpected private API route/);
  assert.throws(() => win.fwPrivateFetch("https://elsewhere.invalid/v1/fleet/threads"), /Unexpected private API route/);
  assert.equal(requests.length, 0);
  win.document.getElementById("tab-fleet").classList.add("is-active");
  await new Promise(resolve => win.setTimeout(resolve, 0));
  assert.deepEqual(requests.map(r => r.path), ["/v1/fleet/threads"]);
  assert.equal(requests[0].options.headers.get("Authorization"), "Bearer synthetic");
  assert.equal(requests[0].options.redirect, "error");
  const desk = win.document.querySelector('[data-host-name="Desk"]').closest("section");
  for (const text of ["1 active", "Model B", "Testing", "running", "<img>"]) assert.ok(desk.textContent.includes(text));
  assert.equal(desk.querySelector("img"), null);
  const busy = win.document.querySelector('[aria-label="Busy"]');
  assert.match(busy.textContent, /pending/);
  assert.doesNotMatch(busy.textContent, /0 active/);
  const away = win.document.querySelector('[aria-label="Away"]');
  assert.match(away.textContent, /offline/);
  assert.doesNotMatch(away.textContent, /0 active/);
  Object.defineProperty(win.document, "hidden", { value: true });
  await tick();
  assert.equal(requests.length, 1);
});

test("unchanged Fleet responses leave the DOM untouched through recovery", async t => {
  let name = "Desk";
  const { root, tab, tick } = await setup(t, async () => name ? reading(name) : { ok: false });
  tab.classList.add("is-active");
  await flush();
  const mutations = [];
  const observer = new root.ownerDocument.defaultView.MutationObserver(rows => mutations.push(...rows));
  observer.observe(root, { attributes: true, childList: true, characterData: true, subtree: true });
  await tick();
  await tick();
  assert.equal(mutations.length, 0);
  name = "Laptop";
  await tick();
  assert.match(root.textContent, /Laptop/);
  name = null;
  await tick();
  assert.match(root.textContent, /unavailable/);
  name = "Laptop";
  await tick();
  assert.match(root.textContent, /Laptop/);
  observer.disconnect();
});
