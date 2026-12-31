"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();
const onboarding = require("../web/assets/oss_onboarding.js");

function makeNode(tag) {
  const node = {
    tagName: tag.toUpperCase(),
    id: "",
    textContent: "",
    className: "",
    hidden: false,
    type: "",
    title: "",
    style: { cssText: "", display: "" },
    dataset: {},
    attrs: {},
    children: [],
    classList: {
      removed: [],
      remove(name) { this.removed.push(name); },
    },
    setAttribute(k, v) { this.attrs[k] = String(v); },
    removeAttribute(k) { delete this.attrs[k]; },
    replaceChildren(...children) { this.children = children; },
    getAttribute(k) { return this.attrs[k] ?? null; },
    append(...items) { this.children.push(...items); },
    appendChild(child) { this.children.push(child); return child; },
    insertBefore(child) { this.children.unshift(child); return child; },
    get firstChild() { return this.children[0] || null; },
  };
  return node;
}

function makeFakeEnv(search = "") {
  const byId = new Map();
  const body = makeNode("body");
  const obBody = makeNode("div");
  const obFoot = makeNode("div");
  const badge = makeNode("span");
  badge.id = "demoBrandBadge";
  badge.textContent = "LIVE";
  badge.setAttribute("aria-label", "Personal Live Telemetry");
  byId.set("demoBrandBadge", badge);

  const modeMenu = makeNode("div");
  modeMenu.id = "headerModeMenu";
  byId.set("headerModeMenu", modeMenu);

  const registerTree = (node) => {
    if (node.id) byId.set(node.id, node);
    for (const c of node.children) registerTree(c);
  };

  const localStorageWrites = [];
  const document = {
    documentElement: { dataset: {} },
    body,
    createElement: makeNode,
    getElementById(id) {
      registerTree(body);
      registerTree(obBody);
      registerTree(obFoot);
      registerTree(modeMenu);
      return byId.get(id) || null;
    },
    querySelector(sel) {
      if (sel === ".onboarding-body") return obBody;
      if (sel === ".onboarding-foot") return obFoot;
      return null;
    },
  };
  const window = {
    fwLivePath: "/v1/live",
    location: { search, href: "http://localhost/" + search + "#home", origin: "http://localhost" },
    history: { state: { keep: true }, replaceState(state, title, url) {
      assert.deepEqual(state, this.state);
      window.location.href = url;
      window.location.search = new URL(url).search;
    } },
    localStorage: {
      setItem(k, v) { localStorageWrites.push([k, v]); },
    },
  };
  return { document, window, badge, obBody, obFoot, modeMenu, localStorageWrites };
}

test("web/index.html loads oss_onboarding.js", () => {
  assert.match(html, /<script src="\/assets\/oss_onboarding\.js" defer><\/script>/);
});

test("demo mode is opt-in only, unmistakably badged, and never writes localStorage", async () => {
  const env = makeFakeEnv("");
  const fetches = [];
  const ctrl = onboarding.createController({
    document: env.document,
    window: env.window,
    fetch: async (url) => {
      fetches.push(url);
      return {
        ok: true,
        json: async () => ({
          demo_mode: true,
          synthetic: true,
          demo_banner: onboarding.DEMO_BANNER_TEXT,
          status: { demo_mode: true, level: "OK" },
        }),
      };
    },
  });

  ctrl.mountIntoDom();
  assert.equal(ctrl.isActive(), false);
  assert.equal(env.badge.textContent, "LIVE");
  assert.equal(env.document.getElementById("ossDemoBanner").hidden, true);
  assert.equal(fetches.length, 0);

  const entered = await ctrl.enterDemoMode();
  assert.equal(entered.active, true);
  assert.equal(ctrl.isActive(), true);
  assert.deepEqual(fetches, ["/v1/live?demo=1"]);
  assert.equal(env.document.documentElement.dataset.fwDemoMode, "true");
  assert.equal(env.document.getElementById("ossDemoBanner").hidden, false);
  assert.equal(env.badge.textContent, onboarding.DEMO_BADGE_TEXT);
  assert.equal(env.badge.getAttribute("aria-label"), onboarding.DEMO_BANNER_TEXT);
  assert.equal(env.localStorageWrites.length, 0);

  ctrl.exitDemoMode();
  assert.equal(ctrl.isActive(), false);
  assert.equal(env.document.documentElement.dataset.fwDemoMode, undefined);
  assert.equal(env.document.getElementById("ossDemoBanner").hidden, true);
  assert.equal(env.badge.textContent, "LIVE");
  assert.equal(env.localStorageWrites.length, 0);
});

test("onboarding mounts privacy disclosure and dry-run preview cards", () => {
  const env = makeFakeEnv("");
  const ctrl = onboarding.createController({
    document: env.document,
    window: env.window,
    fetch: async () => ({ ok: false }),
  });
  ctrl.mountIntoDom();

  const privacy = env.document.getElementById("ossPrivacyDisclosure");
  const dryRun = env.document.getElementById("ossDryRunPreview");
  const tryBtn = env.document.getElementById("ossTryDemoBtn");

  assert.ok(privacy, "privacy disclosure card must be mounted");
  assert.ok(dryRun, "dry-run preview card must be mounted");
  assert.ok(tryBtn, "Try Demo Mode button must be mounted");

  const collectText = (n) => [n.textContent, ...n.children.map(collectText)].join(" ");
  const privacyText = collectText(privacy);
  assert.match(privacyText, /What leaves your computer/);
  assert.match(privacyText, /127\.0\.0\.1/);
  assert.match(privacyText, /Tailscale/);
  assert.match(privacyText, /Zero hidden telemetry/);

  const dryRunText = collectText(dryRun);
  assert.match(dryRunText, /0 files created, 0 files modified, 0 hooks installed/);
  assert.match(dryRunText, /fleet-watch doctor --dry-run/);
});

test("isDemoUrlParam requires explicit demo=1 or demo=true", () => {
  assert.equal(onboarding.isDemoUrlParam("?demo=1"), true);
  assert.equal(onboarding.isDemoUrlParam("?demo=true"), true);
  assert.equal(onboarding.isDemoUrlParam("?demo=0"), false);
  assert.equal(onboarding.isDemoUrlParam(""), false);
});

function inlineFunction(name) {
  const match = html.match(new RegExp("  (?:async )?function " + name + "\\([^]*?\\n  \\}"));
  assert.ok(match, name);
  return match[0];
}

function dashboard(env, fetch) {
  const ctx = vm.createContext(Object.assign(env.window, {
    window: env.window, document: env.document, fetch, URL, URLSearchParams, Response,
    AbortController, setTimeout, clearTimeout,
    $: id => env.document.getElementById(id),
    LIVE_SNAPSHOT_CACHE_KEY: "fw_live_snapshot_cache_v1",
    liveInFlight: false,
  }));
  const network = html.split('<script id="fwNetwork">')[1].split("</script>")[0];
  vm.runInContext(network, ctx);
  for (const name of ["saveLiveSnapshotCache", "loadLiveSnapshotCache", "updateLiveHeaderStatus", "fetchLive"]) {
    vm.runInContext(inlineFunction(name), ctx);
  }
  ctx.fwOssOnboarding = onboarding.createController(env);
  return ctx;
}

test("demo cache reads and writes are isolated, including nested and stale snapshots", () => {
  const env = makeFakeEnv();
  const ctx = dashboard(env, async () => { throw new Error("unexpected fetch"); });
  const cached = data => JSON.stringify({ saved_at_ms: 10, data });
  ctx.localStorage.getItem = () => cached({ demo_mode: true });
  assert.equal(ctx.loadLiveSnapshotCache(), null);
  for (const sample of [{ demo_mode: true }, { status: { demo_mode: true } }, { synthetic: true }]) {
    ctx.saveLiveSnapshotCache(sample);
  }
  ctx.localStorage.getItem = () => cached({ private: "real" });
  env.document.documentElement.dataset.fwDemoMode = "true";
  ctx.saveLiveSnapshotCache({ private: "late live response" });
  assert.equal(ctx.loadLiveSnapshotCache(), null);
  assert.deepEqual(env.localStorageWrites, []);
  delete env.document.documentElement.dataset.fwDemoMode;
  assert.equal(ctx.loadLiveSnapshotCache().data.private, "real");
  ctx.saveLiveSnapshotCache({ private: "new" });
  assert.equal(env.localStorageWrites.length, 1);
  assert.equal(env.localStorageWrites[0][0], "fw_live_snapshot_cache_v1");
});

test("?demo=1 isolates reads before boot, blocks settings, and keeps DEMO MODE on header refresh", async () => {
  const env = makeFakeEnv("?demo=1&view=compact");
  const calls = [];
  const ctx = dashboard(env, async url => {
    calls.push(url);
    return Response.json({ demo_mode: true, synthetic: true, status: {
      weekly_pct: 38, session_pct: 24, meters: { claude: { primary: { pct: 38 } } },
    } });
  });
  assert.equal((await ctx.fetch("/v1/toggles", { method: "POST" })).status, 403);
  assert.equal((await ctx.fetch("/v1/threads")).status, 403);
  await ctx.fetch("/v1/live?refresh=1");
  ctx.fwOssOnboarding.mountIntoDom();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(calls, ["/v1/live?demo=1", "/v1/live?demo=1"]);
  assert.equal(ctx.fwOssOnboarding.isActive(), true);
  env.badge.textContent = "STALE";
  ctx.updateLiveHeaderStatus();
  assert.equal(env.badge.textContent, "DEMO MODE");
  const preview = env.document.getElementById("ossDemoPreview");
  assert.match(preview.children[1].textContent, /38%.*24%/);
  assert.equal(preview.children[2].firstChild.value, 38);
  ctx.fwOssOnboarding.exitDemoMode();
  assert.equal(ctx.location.href, "http://localhost/?view=compact#home");
  await ctx.fetch("/v1/live");
  assert.equal(calls.at(-1), "/v1/live");
});

test("menu closes and late fetch cannot restore a demo after exit or leave an aria label", async () => {
  const env = makeFakeEnv();
  env.badge.removeAttribute("aria-label");
  let resolve;
  const ctrl = onboarding.createController({ ...env, fetch: () => new Promise(done => { resolve = done; }) });
  ctrl.mountIntoDom();
  const pending = env.document.getElementById("ossMenuDemoBtn").onclick();
  assert.deepEqual(env.modeMenu.classList.removed, ["is-open"]);
  ctrl.exitDemoMode();
  resolve(Response.json({ demo_mode: true, synthetic: true }));
  assert.equal((await pending).active, false);
  assert.equal(ctrl.getLastDemoPayload(), null);
  assert.equal(env.badge.getAttribute("aria-label"), null);
  assert.equal(env.document.getElementById("ossDemoBanner").hidden, true);
});

test("daemon demo response switches to read-only preview before live hydration", async () => {
  const env = makeFakeEnv();
  const sample = { demo_mode: true, synthetic: true, status: { weekly_pct: 32, session_pct: 10 } };
  const ctx = dashboard(env, async () => Response.json(sample));
  ctx.fwOssOnboarding.mountIntoDom();
  await ctx.fetchLive(true);
  assert.equal(ctx.fwOssOnboarding.isActive(), true);
  assert.equal(ctx.fwOssOnboarding.getLastDemoPayload().status.weekly_pct, 32);
  assert.equal(env.document.getElementById("ossExitDemoBtn").hidden, true);
  assert.deepEqual(env.localStorageWrites, []);
});

test("daemon marker protects a reused origin before mounting even without a query", async () => {
  const env = makeFakeEnv();
  Object.assign(env.document.documentElement.dataset, { fwDemoMode: "true", fwDemoDaemon: "true" });
  const ctx = dashboard(env, async () => Response.json({ demo_mode: true, synthetic: true }));
  let reads = 0;
  ctx.localStorage.getItem = () => { reads++; return JSON.stringify({ data: { private: true } }); };
  assert.equal(ctx.loadLiveSnapshotCache(), null);
  assert.equal(reads, 0);
  ctx.fwOssOnboarding.mountIntoDom();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(ctx.fwOssOnboarding.isActive(), true);
  assert.equal(env.document.getElementById("ossExitDemoBtn").hidden, true);
});

test("exiting demo detaches pending Coach and live reads before the next poll", async () => {
  const env = makeFakeEnv();
  const requests = [];
  const ctx = dashboard(env, url => new Promise(resolve => requests.push({ url, resolve })));
  ctx.isPollResponseStale = () => true;
  ctx.updateLiveHeaderStatus = () => {};
  const ctrl = ctx.fwOssOnboarding;
  const oldPoll = ctx.fetchLive(false);
  const sample = { demo_mode: true, synthetic: true };
  const preview = ctrl.enterDemoMode();
  requests[1].resolve(Response.json(sample));
  await preview;
  const coach = ctx.fwPanelRead("/v1/live");
  ctrl.exitDemoMode();
  const live = ctx.fetchLive(false);
  assert.deepEqual(requests.map(r => r.url), ["/v1/live", "/v1/live?demo=1", "/v1/live?demo=1", "/v1/live"]);
  requests[2].resolve(Response.json(sample));
  await assert.rejects(coach, /Demo mode changed/);
  requests[0].resolve(Response.json(sample));
  await oldPoll;
  requests[3].resolve(Response.json({ real: true }));
  await live;
  assert.equal(ctrl.isActive(), false);
  assert.equal(JSON.parse(env.localStorageWrites[0][1]).data.real, true);
});

test("privacy and dry-run disclosures describe provider context, polling and update behavior", () => {
  const readme = fs.readFileSync("README.md", "utf8");
  const disclosure = onboarding.PRIVACY_DISCLOSURE.optInExternal.join(" ");
  assert.ok(readme.includes("POST /v1/updater/check"));
  assert.ok(disclosure.includes("manually check for updates"));
  for (const text of [readme, disclosure]) {
    for (const phrase of ["prompts", "conversation history", "workspace context", "retrieved RAG excerpts",
      "OpenRouter", "Groq", "DeepSeek", "Vertex", "OpenAI-compatible", "Colab", "polling interval",
      "Slack", "Discord", "Tailscale", "dispatch tasks to peers", "GitHub Releases", "repo_updater"]) {
      assert.ok(text.includes(phrase), phrase);
    }
    assert.match(text, /fleet-watch update.*manifest and signature offline/);
  }
  assert.match(onboarding.DRY_RUN_PREVIEW.port, /disabled by default.*127\.0\.0\.1:0.*ephemeral.*local-api\.json.*daemon_http\.port/);
});
