import assert from "node:assert/strict";
import fs from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";
import vm from "node:vm";
import { dashboardPage, scriptBlocks } from "./support/web_page.cjs";

const require = createRequire(import.meta.url);
const { createCoalescer, install, shareRoutes, SHARED_PATHS, REPLAY_MS } = require("../web/assets/boot_requests.js");
const routesModule = await import("../web/assets/generated/v1-routes.js");
shareRoutes(routesModule.V1_ROUTES);
const read = path => fs.readFileSync(new URL("../web/" + path, import.meta.url), "utf8");
const source = read("assets/boot_requests.js");
const html = dashboardPage().replaceAll("\r\n", "\n");
const between = (start, end) => {
  const from = html.indexOf(start), to = html.indexOf(end, from);
  assert.ok(from >= 0 && to > from, start);
  return html.slice(from, to);
};
const tick = () => new Promise(resolve => setImmediate(resolve));
const BASE = "https://example.test/";

function setup() {
  const sent = [];
  const clock = { at: 1000 };
  const shared = createCoalescer({
    base: BASE,
    now: () => clock.at,
    fetch: (input, init) => new Promise((resolve, reject) => {
      init?.signal?.addEventListener("abort", () => reject(init.signal.reason));
      const url = String(input?.url ?? input);
      sent.push({ url, init, reject, reply: (body = "{}", status = 200) => resolve(new Response(body, { status })) });
    }),
  });
  return { sent, clock, shared };
}
async function readNow(kit, url, body) {
  const before = kit.sent.length;
  const pending = kit.shared.fetch(url);
  await tick();
  const isNew = kit.sent.length > before;
  if (isNew) kit.sent.at(-1).reply(body);
  return { isNew, text: await (await pending).text() };
}

test("ten concurrent boot reads send one request and each caller can read the body", async () => {
  const { sent, shared } = setup();
  const reads = Array.from({ length: 10 }, (_, i) =>
    shared.fetch("/v1/toggles", { credentials: "same-origin", cache: i % 2 ? "no-store" : undefined }));
  assert.equal(sent.length, 1);
  sent[0].reply('{"a":1}');
  for (const res of await Promise.all(reads)) assert.deepEqual(await res.json(), { a: 1 });
});

test("a finished read is replayed only briefly and only inside a burst", async () => {
  const kit = setup();
  assert.equal((await readNow(kit, "/v1/live", "one")).isNew, true);
  kit.clock.at += REPLAY_MS - 1;
  assert.deepEqual(await readNow(kit, "/v1/live"), { isNew: false, text: "one" });
  kit.clock.at += 1;
  assert.deepEqual(await readNow(kit, "/v1/live", "two"), { isNew: true, text: "two" });
  kit.shared.settleBoot();
  kit.clock.at += 3000;
  assert.equal((await readNow(kit, "/v1/live")).isNew, true);
  assert.equal((await readNow(kit, "/v1/live")).isNew, true, "steady polling is never replayed");
});

test("different queries, private headers, explicit reloads and unknown URLs are not shared", async () => {
  const { sent, shared } = setup();
  const variants = [
    ["/v1/threads?limit=20"], ["/v1/threads?limit=60"],
    ["/v1/health"], ["/v1/health", { credentials: "omit" }], ["/v1/health", { cache: "reload" }],
    ["/v1/health", { headers: { Authorization: "Bearer x" } }], ["/v1/health", { headers: { Accept: "text/plain" } }],
    ["/v1/health", { redirect: "manual" }], ["https://other.test/v1/health"],
    ["/v1/adhoc"], ["/v1/adhoc"], [new Request(BASE + "v1/health")],
  ];
  for (const args of variants) shared.fetch(...args).catch(() => {});
  assert.equal(sent.length, variants.length);
});

for (const method of ["POST", "PATCH", "PUT", "DELETE"]) {
  test(method + " makes later reads fresh, both while it runs and after it settles", async () => {
    const kit = setup();
    const { sent, shared } = kit;
    await readNow(kit, "/v1/toggles", "old");
    const slow = shared.fetch("/v1/live");
    const change = shared.fetch("/v1/toggles", { method });
    const mutation = sent.at(-1);
    const during = shared.fetch("/v1/toggles");
    assert.equal(sent.length, 4, "the old answer is not replayed");
    mutation.reply();
    await change;
    const after = shared.fetch("/v1/toggles");
    assert.equal(sent.length, 5, "a read that began before the change settled is not joined");
    sent[3].reply("during");
    sent[4].reply("new");
    sent[1].reply("slow");
    assert.equal(await (await during).text(), "during");
    assert.equal(await (await after).text(), "new");
    assert.equal(await (await slow).text(), "slow", "waiting callers still get their answer");
    assert.equal((await readNow(kit, "/v1/live")).isNew, true, "a dropped read never becomes a replay");
  });
}

test("a failed change also invalidates, and another origin's change does not", async () => {
  const kit = setup();
  await readNow(kit, "/v1/toggles");
  kit.shared.fetch("https://other.test/x", { method: "POST" });
  assert.equal((await readNow(kit, "/v1/toggles")).isNew, false);
  const change = kit.shared.fetch(new Request(BASE + "v1/toggles", { method: "POST" }));
  kit.sent.at(-1).reject(new TypeError("offline"));
  await assert.rejects(change, /offline/);
  assert.equal((await readNow(kit, "/v1/toggles")).isNew, true);
});

test("invalidate(prefix) drops only matching reads", async () => {
  const kit = setup();
  await readNow(kit, "/v1/threads?limit=20");
  await readNow(kit, "/v1/live");
  kit.shared.invalidate("/v1/threads");
  assert.equal((await readNow(kit, "/v1/live")).isNew, false);
  assert.equal((await readNow(kit, "/v1/threads?limit=20")).isNew, true);
});

test("errors reach every caller but are never replayed", async () => {
  const { sent, shared } = setup();
  const [a, b] = [shared.fetch("/v1/status"), shared.fetch("/v1/status")];
  sent[0].reply("down", 503);
  assert.deepEqual([(await a).status, (await b).status], [503, 503]);
  const [c, d] = [shared.fetch("/v1/status"), shared.fetch("/v1/status")];
  assert.equal(sent.length, 2);
  sent[1].reject(new TypeError("offline"));
  await assert.rejects(c, /offline/);
  await assert.rejects(d, /offline/);
  shared.fetch("/v1/status");
  assert.equal(sent.length, 3);
});

test("one caller's abort does not cancel the others, and the last abort cancels the request", async () => {
  const { sent, shared } = setup();
  const [one, two] = [new AbortController(), new AbortController()];
  const a = shared.fetch("/v1/doctor", { signal: one.signal });
  const b = shared.fetch("/v1/doctor", { signal: two.signal });
  one.abort();
  await assert.rejects(a, { name: "AbortError" });
  assert.equal(sent[0].init.signal.aborted, false);
  two.abort();
  await assert.rejects(b, { name: "AbortError" });
  assert.equal(sent[0].init.signal.aborted, true);
  await assert.rejects(shared.fetch("/v1/doctor", { signal: one.signal }), { name: "AbortError" });
  shared.fetch("/v1/doctor");
  assert.equal(sent.length, 2, "a cancelled request is not joined");
});

async function browser(loadRoutes = async () => routesModule) {
  const sent = [];
  const window = new EventTarget();
  const document = Object.assign(new EventTarget(), { baseURI: BASE, hidden: false, getElementById: () => null });
  Object.assign(window, { window, document, URL, Headers, Response, AbortController, DOMException,
    fetch: async url => { sent.push(url); return new Response("{}"); } });
  const ctx = vm.createContext(window);
  // A vm context has no module loader, so the test supplies the import.
  const load = 'import("./generated/v1-routes.js")';
  assert.ok(source.includes(load));
  ctx.loadRoutes = loadRoutes;
  vm.runInContext(source.replace(load, "loadRoutes()"), ctx);
  await tick();
  return { ctx, sent, document };
}

test("the signals of one resume share one fresh read; hiding ends reuse", async () => {
  const { ctx, sent, document } = await browser();
  await ctx.fetch("/v1/delegates");
  const signals = [[document, "visibilitychange"], [ctx, "pageshow"], [document, "resume"], [ctx, "online"]];
  const resume = async () => {
    for (const [target, type] of signals) {
      target.dispatchEvent(Object.assign(new Event(type), { persisted: true }));
      await ctx.fetch("/v1/delegates");
    }
  };
  await resume();
  assert.equal(sent.length, 2, "data from before the resume is not reused");
  document.hidden = true;
  document.dispatchEvent(new Event("visibilitychange"));
  document.hidden = false;
  await resume();
  assert.equal(sent.length, 3);
});

test("fwOnReconnect runs every recovery once per resume, and only when visible", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const window = new EventTarget(), document = new EventTarget();
  const runs = [];
  const ctx = vm.createContext({ window, document, setTimeout, clearTimeout, runs });
  vm.runInContext(between("const FW_RECONNECT_DEBOUNCE_MS", "// Install before startup polls."), ctx);
  vm.runInContext('fwOnReconnect(() => runs.push("a")); fwOnReconnect(() => runs.push("b"))', ctx);
  const fire = (target, type, persisted) => target.dispatchEvent(Object.assign(new Event(type), { persisted }));
  fire(window, "pageshow", false);
  t.mock.timers.tick(1000);
  assert.deepEqual(runs, [], "the first page load is not a resume");
  fire(document, "visibilitychange");
  fire(window, "pageshow", true);
  fire(document, "resume");
  t.mock.timers.tick(50);
  fire(window, "online");
  t.mock.timers.tick(99);
  assert.deepEqual(runs, []);
  t.mock.timers.tick(1);
  assert.deepEqual(runs, ["a", "b"]);
  fire(window, "online");
  document.hidden = true;
  t.mock.timers.tick(1000);
  assert.deepEqual(runs, ["a", "b"]);
});

test("every shared path comes from a generated route", () => {
  assert.equal(SHARED_PATHS.size, 15);
  for (const path of SHARED_PATHS) assert.match(path, /^\/v1\/[a-z0-9/]+$/);
  assert.doesNotMatch([...SHARED_PATHS].join(), /undefined/);
});

test("reads still work, unshared, while the generated routes are loading or missing", async () => {
  let arrive;
  const slow = await browser(() => new Promise(resolve => { arrive = resolve; }));
  await Promise.all([slow.ctx.fetch("/v1/live"), slow.ctx.fetch("/v1/live")]);
  assert.equal(slow.sent.length, 2);
  arrive(routesModule);
  await tick();
  await Promise.all([slow.ctx.fetch("/v1/live"), slow.ctx.fetch("/v1/live")]);
  assert.equal(slow.sent.length, 3);
  const missing = await browser(async () => { throw new TypeError("404"); });
  const reads = await Promise.all([missing.ctx.fetch("/v1/live"), missing.ctx.fetch("/v1/live")]);
  assert.deepEqual([reads[0].status, reads[1].status, missing.sent.length], [200, 200, 2]);
});

test("a hidden panel loads once, when it is first shown", async () => {
  const { ctx } = await browser();
  const observers = [];
  ctx.IntersectionObserver = class {
    constructor(callback) { this.callback = callback; this.targets = []; observers.push(this); }
    observe(target) { this.targets.push(target); }
    disconnect() { this.done = true; }
  };
  const panel = {};
  let loads = 0;
  ctx.fwWhenShown([panel, "missing"], () => loads++);
  assert.deepEqual([...observers[0].targets], [panel]);
  observers[0].callback([{ isIntersecting: false }]);
  assert.equal(loads, 0);
  observers[0].callback([{ isIntersecting: true }]);
  assert.deepEqual([loads, observers[0].done], [1, true]);
  // Loading early is better than never loading.
  ctx.fwWhenShown("missing", () => loads++);
  delete ctx.IntersectionObserver;
  ctx.fwWhenShown(panel, () => loads++);
  assert.equal(loads, 3);
});

test("startup hands hidden panels to fwWhenShown and loads the script before any reader", () => {
  assert.ok(html.indexOf('src="/assets/boot_requests.js"') < html.indexOf('<script id="fwNetwork">'));
  for (const call of ['fwWhenShown("settingsLicenseTag", refreshLicenseTag)',
    'fwWhenShown(["tab-fleet", "fwEngineRagEngineGroup"]', '"coreBundledStatus"], refreshUpdaterStatus)']) {
    assert.ok(html.includes(call), call);
  }
  assert.doesNotMatch(html, /^(?: {4}refreshLicenseTag| {2}loadRagEngine| {2}refreshUpdaterStatus)\(\);$/m);
  for (const [file, loader] of [["safety_hooks_panel", "panel, refreshAll"], ["pairing_approval", "card, refreshCard"],
    ["onboarding_cards", "card, checkComputer"], ["onboarding_cards", "card, loadFolders"]]) {
    assert.ok(read(`assets/${file}.js`).includes(`(${loader})`), file + " " + loader);
  }
});

test("hidden panels load at startup when the daemon does not serve boot_requests.js", () => {
  const fallback = between("window.fwWhenShown ||=", "\n");
  assert.ok(html.indexOf(fallback) < html.indexOf('fwWhenShown("settingsLicenseTag"'));
  const window = {};
  vm.runInNewContext(fallback, { window });
  let loads = 0;
  window.fwWhenShown("settingsLicenseTag", () => loads++);
  assert.equal(loads, 1);
  const real = () => {};
  const loaded = { fwWhenShown: real };
  vm.runInNewContext(fallback, { window: loaded });
  assert.equal(loaded.fwWhenShown, real);
});

test("Cores load at startup for the composer; the editor template waits until it is opened", async () => {
  const { JSDOM } = createRequire(new URL("../desktop/package.json", import.meta.url))("jsdom");
  const [, script] = scriptBlocks(html).find(([, body]) =>
    body.includes('const selectors = () => [...document.querySelectorAll("[data-user-core]")]'));
  const markup = between('<details class="core-connect-card" id="userCores">', "<!-- Safety & Hooks (Under the Hood) -->");
  const dom = new JSDOM(markup + '<select data-user-core="chat"></select>', { url: BASE, runScripts: "outside-only" });
  const { window } = dom;
  const calls = [];
  const row = { id: "mine", name: "Mine", enabled: true };
  const properties = { id: { description: "" }, name: { description: "" }, enabled: { type: "boolean", description: "" } };
  window.fetch = async url => {
    calls.push(url);
    return { ok: true, json: async () => url.endsWith("/template") ? { schema: { properties } } : { presets: [], items: [row] } };
  };
  window.eval(script);
  await tick();
  assert.deepEqual(calls, ["/v1/cores"]);
  assert.equal(window.document.querySelector("[data-user-core]").options.length, 2);
  const editor = window.document.getElementById("userCores");
  const toggle = open => {
    editor.open = open;
    editor.dispatchEvent(new window.Event("toggle"));
  };
  // Reopening while the first read is still in flight must not send another.
  for (const open of [true, false, true]) toggle(open);
  await tick();
  for (const open of [false, true]) toggle(open);
  await tick();
  assert.deepEqual(calls, ["/v1/cores", "/v1/cores/template"]);
  assert.equal(window.document.getElementById("coreFields").children.length, 3);
  window.close();
});

test("a lazy script runs once, and a failed load can be tried again", async () => {
  const { JSDOM } = createRequire(new URL("../desktop/package.json", import.meta.url))("jsdom");
  const dom = new JSDOM('<head><link id="tour" rel="lazy-script" href="/assets/bundles/tour.js?v=1"></head>',
    { url: BASE, runScripts: "outside-only" });
  const { window } = dom;
  window.fetch = async () => new Response("{}");
  window.eval(source.replace(/import\([^)]*\)/, "new Promise(() => {})"));
  const scripts = () => [...window.document.querySelectorAll("script")];
  assert.equal(scripts().length, 0, "nothing loads before it is asked for");

  const failed = window.fwLoadScript("tour");
  assert.equal(window.fwLoadScript("tour"), failed);
  assert.deepEqual(scripts().map(script => script.src), [BASE + "assets/bundles/tour.js?v=1"]);
  scripts()[0].onerror();
  await assert.rejects(failed, /Could not load tour/);
  assert.equal(scripts().length, 0);

  const loaded = window.fwLoadScript("tour");
  assert.notEqual(loaded, failed);
  scripts()[0].onload();
  await loaded;
  assert.equal(window.fwLoadScript("tour"), loaded);
  assert.equal(scripts().length, 1);
  await assert.rejects(window.fwLoadScript("missing"), /No lazy script missing/);
  window.close();
});

test("a lazy stylesheet loads once, and a failed load can be tried again", async () => {
  const { JSDOM } = createRequire(new URL("../desktop/package.json", import.meta.url))("jsdom");
  const dom = new JSDOM('<head><link id="tourCss" rel="lazy-style" href="/assets/bundles/tour.css?v=1"></head>',
    { url: BASE, runScripts: "outside-only" });
  const { window } = dom;
  window.fetch = async () => new Response("{}");
  window.eval(source.replace(/import\([^)]*\)/, "new Promise(() => {})"));
  const styles = () => [...window.document.querySelectorAll('link[rel="stylesheet"]')];
  assert.equal(styles().length, 0, "nothing loads before it is asked for");

  const failed = window.fwLoadStyle("tourCss");
  assert.equal(window.fwLoadStyle("tourCss"), failed);
  assert.deepEqual(styles().map(link => link.href), [BASE + "assets/bundles/tour.css?v=1"]);
  styles()[0].onerror();
  await assert.rejects(failed, /Could not load tourCss/);
  assert.equal(styles().length, 0);

  const loaded = window.fwLoadStyle("tourCss");
  assert.notEqual(loaded, failed);
  styles()[0].onload();
  await loaded;
  assert.equal(window.fwLoadStyle("tourCss"), loaded);
  assert.equal(styles().length, 1);
  await assert.rejects(window.fwLoadStyle("missing"), /No lazy stylesheet missing/);
  window.close();
});

test("install after window load ends boot replay after the settle interval", async t => {
  t.mock.timers.enable({ apis: ["Date"], now: 1000 });
  const win = new EventTarget();
  win.document = Object.assign(new EventTarget(), { readyState: "complete", baseURI: BASE });
  let calls = 0;
  win.fetch = async () => new Response(String(++calls));
  install(win);
  t.mock.timers.tick(3001);
  assert.equal(await (await win.fetch("/v1/live")).text(), "1");
  assert.equal(await (await win.fetch("/v1/live")).text(), "2");
});
