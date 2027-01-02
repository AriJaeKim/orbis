"use strict";
/* Settings overhaul: one collapse mechanism, no duplicate section titles, every Settings
   control wired to code, and the Login & Remote Access card + /v1/live 401 handling. */
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");

const ROOT = path.join(__dirname, "..");
const read = (rel) => fs.readFileSync(path.join(ROOT, rel), "utf8");
const html = require("./support/web_page.cjs").dashboardPage().replaceAll("\r\n", "\n");
const embeddedRs = read("rust/crates/fw-daemon/src/web_host_routes/web_ui/embedded_assets.rs");
const sections = require("../web/assets/settings_sections.js");
const remote = require("../web/assets/remote_access_status.js");

const SETTINGS_START = html.indexOf('id="settingsSheetBody"');
const SETTINGS_END = html.indexOf('id="onboardingBackdrop"', SETTINGS_START);
assert.ok(SETTINGS_END > SETTINGS_START);
const settingsMarkup = html.slice(SETTINGS_START, SETTINGS_END);
const settingsDoc = new JSDOM("<div " + settingsMarkup.slice(settingsMarkup.indexOf("id=")) + "</div>").window.document;

/* Attributes that a delegated handler reads instead of an element id. */
const HOOK_ATTRS = [
  "data-set-mode", "data-set-theme", "data-set-orbit-density", "data-ring-slot", "data-del-mode",
  "data-json-subsystem", "data-fw-scale-reset", "data-settings-page", "data-preset", "data-design-theme",
];
/* Ids built at runtime from a prefix + key (index.html studio palette, notify_bubble_prefs.js). */
const DYNAMIC_ID_PREFIXES = ["studio", "fwReply"];
const codeCorpus = html.replace(settingsMarkup, "") + "\n" + fs.readdirSync(path.join(ROOT, "web/assets"))
  .filter((f) => f.endsWith(".js"))
  .map((f) => read("web/assets/" + f))
  .join("\n") + "\n" + read("web/auth_gate.js");

test("every id'd Settings control is referenced by code or a delegated hook", () => {
  const controls = settingsDoc.querySelectorAll("input[id], select[id], textarea[id], button[id]");
  assert.ok(controls.length > 150, "expected the full Settings markup, got " + controls.length);
  const unwired = [];
  for (const el of controls) {
    const id = el.id;
    const referenced = codeCorpus.includes(id) || settingsMarkup.split(id).length > 2;
    const hooked = HOOK_ATTRS.some((a) => el.hasAttribute(a)) || [...el.attributes].some((a) => a.name.startsWith("data-") && codeCorpus.includes(a.name.slice(5)));
    const dynamic = DYNAMIC_ID_PREFIXES.some((p) => id.startsWith(p) && codeCorpus.includes('"' + p + '"'));
    if (!referenced && !hooked && !dynamic) unwired.push(id);
  }
  assert.deepEqual(unwired, []);
});

test("each Settings page opens with at least one section expanded; the rest start collapsed", () => {
  const pages = settingsDoc.querySelectorAll("[data-settings-page-panel]");
  assert.equal(pages.length, 6);
  for (const page of pages) {
    assert.ok(page.querySelector(".setting-group[data-settings-open]"), page.dataset.settingsPagePanel);
  }
  const open = settingsDoc.querySelectorAll(".setting-group[data-settings-open]").length;
  const all = settingsDoc.querySelectorAll(".setting-group").length;
  assert.ok(open < all / 2, `open ${open} of ${all}`);
});

test("fold cards name their section once (summary only) and carry a 1-line subtitle", () => {
  for (const group of settingsDoc.querySelectorAll(".setting-group")) {
    if (group.querySelector(":scope > details.settings-fold:first-child")) {
      assert.ok(group.classList.contains("is-fold-card"), `fold card missing is-fold-card: ${group.id}`);
    }
  }
  for (const fold of settingsDoc.querySelectorAll(".setting-group.is-fold-card > details.settings-fold")) {
    const summary = fold.querySelector(":scope > summary").textContent.trim().toLowerCase();
    const first = fold.querySelector(":scope > .settings-fold-body > :first-child");
    if (first && first.matches(".setting-group-label")) {
      const label = first.textContent.trim().toLowerCase();
      assert.ok(!summary.includes(label), `duplicate title "${label}" under "${summary}"`);
    }
    assert.ok(fold.parentElement.dataset.settingsSubtitle, fold.parentElement.id);
  }
  for (const gone of ["Overview Blocks", "Theme studio", "Orbis Ring Order", "Live Subsystem JSON Inspector"]) {
    assert.ok(!settingsMarkup.includes(`style="margin:0 0 4px;">${gone}</div>`), gone);
  }
  for (const sub of settingsDoc.querySelectorAll("[data-settings-subtitle]")) {
    assert.ok(sub.dataset.settingsSubtitle.length <= 60, sub.dataset.settingsSubtitle);
  }
});

test("View JSON has one canonical entry point (Engine > JSON Inspector)", () => {
  assert.ok(!html.includes('id="fwGeneralViewJsonBtn"'));
  assert.equal(html.split('id="engineViewJsonBtn"').length, 2);
  assert.ok(html.includes('id="fwEngineJsonGroup"'));
});

test("settings_sections pure helpers", () => {
  assert.equal(sections.slugifyTitle("Login & Remote Access"), "login-remote-access");
  assert.equal(sections.slugifyTitle(""), "section");
  assert.deepEqual(sections.parseState('{"a":"open","b":"closed","c":1}'), { a: "open", b: "closed" });
  assert.deepEqual(sections.parseState("[1]"), {});
  assert.deepEqual(sections.parseState("{bad"), {});
  assert.deepEqual(sections.migrateLegacy('["x","y"]'), { x: "closed", y: "closed" });
  assert.deepEqual(sections.migrateLegacy("nope"), {});
  assert.equal(sections.resolveCollapsed("a", true, {}), false);
  assert.equal(sections.resolveCollapsed("a", false, {}), true);
  assert.equal(sections.resolveCollapsed("a", false, { a: "open" }), false);
  assert.equal(sections.resolveCollapsed("a", true, { a: "closed" }), true);
});

function sectionsDom(stored) {
  const dom = new JSDOM(`<!doctype html><div id="settingsSheet"><div id="settingsSheetBody">
    <div class="setting-group" id="gOpen" data-settings-open data-settings-subtitle="Shown first.">
      <div class="setting-group-label">Presets</div><button id="presetBtn">Go</button></div>
    <div class="setting-group" id="gClosed"><div class="setting-row"><div class="setting-group-label">Usage</div><span class="tag">x</span></div><input id="capInput"></div>
    <div class="setting-group is-fold-card" id="gFold" data-settings-subtitle="Raw JSON.">
      <details class="settings-fold"><summary>JSON</summary><div class="settings-fold-body">
        <div class="setting-group" id="gNested"><div class="setting-group-label">Inner</div></div>
      </div></details></div>
    <div class="setting-group" id="modelCatalogPanel"></div>
  </div></div>`, { url: "http://settings.test/", pretendToBeVisual: true });
  if (stored) dom.window.localStorage.setItem(sections.STATE_KEY, JSON.stringify(stored));
  return dom;
}

test("settings_sections mounts headers, defaults, persistence, search and reveal", () => {
  const dom = sectionsDom();
  const doc = dom.window.document;
  const api = sections.mount(doc);
  const open = doc.getElementById("gOpen");
  const closed = doc.getElementById("gClosed");
  const openBtn = open.querySelector(".fw-sg-chevron-btn");
  const closedBtn = closed.querySelector(".fw-sg-chevron-btn");
  assert.equal(openBtn.getAttribute("aria-expanded"), "true");
  assert.equal(openBtn.getAttribute("aria-controls"), "gOpen-body");
  assert.equal(open.querySelector(".fw-sec-sub").textContent, "Shown first.");
  assert.equal(closedBtn.getAttribute("aria-expanded"), "false");
  assert.ok(closed.classList.contains("is-collapsed"));
  assert.equal(closed.querySelector(".fw-sg-body").inert, true);
  assert.ok(closed.querySelector(".fw-sg-head-right .tag"), "head-row extras move right");
  assert.ok(closed.querySelector("#capInput").closest(".fw-sg-body-inner"));
  // fold card: subtitle in summary, no second header; nested and renderer-owned cards untouched
  const fold = doc.getElementById("gFold");
  assert.equal(fold.querySelectorAll(".fw-sg-chevron-btn").length, 0);
  assert.equal(fold.querySelector("summary > .fw-sec-sub").textContent, "Raw JSON.");
  assert.equal(doc.getElementById("modelCatalogPanel").childElementCount, 0);
  // toggle persists per card
  closedBtn.click();
  assert.equal(closedBtn.getAttribute("aria-expanded"), "true");
  assert.deepEqual(JSON.parse(dom.window.localStorage.getItem(sections.STATE_KEY)), { gClosed: "open" });
  closedBtn.click();
  // search shows collapsed bodies interactively
  doc.getElementById("settingsSheet").classList.add("is-searching");
  return new Promise((resolve) => setTimeout(resolve, 0)).then(() => {
    assert.equal(closed.querySelector(".fw-sg-body").inert, false);
    doc.getElementById("settingsSheet").classList.remove("is-searching");
    return new Promise((resolve) => setTimeout(resolve, 0));
  }).then(() => {
    assert.equal(closed.querySelector(".fw-sg-body").inert, true);
    assert.equal(api.reveal("capInput"), true);
    assert.equal(closedBtn.getAttribute("aria-expanded"), "true");
    assert.equal(JSON.parse(dom.window.localStorage.getItem(sections.STATE_KEY)).gClosed, "closed", "reveal does not persist");
  });
});

test("settings_sections honours saved state and migrates the v1 collapsed list", () => {
  const saved = sectionsDom({ gOpen: "closed", gClosed: "open" });
  sections.mount(saved.window.document);
  assert.ok(saved.window.document.getElementById("gOpen").classList.contains("is-collapsed"));
  assert.ok(!saved.window.document.getElementById("gClosed").classList.contains("is-collapsed"));
  const legacy = sectionsDom();
  legacy.window.localStorage.setItem(sections.LEGACY_COLLAPSED_KEY, '["gOpen"]');
  sections.mount(legacy.window.document);
  assert.ok(legacy.window.document.getElementById("gOpen").classList.contains("is-collapsed"));
});

test("remote access helpers classify only remote 401s with Login off", () => {
  assert.equal(remote.LOGIN_REQUIRED_TEXT, "Enable Login on the host computer, then sign in here.");
  for (const h of ["localhost", "127.0.0.1", "[::1]"]) assert.equal(remote.isLoopbackHost(h), true, h);
  for (const h of ["", "remote-host.example", "10.0.0.5", "127.example", "app.localhost"]) {
    assert.equal(remote.isLoopbackHost(h), false, h);
  }
  assert.equal(remote.httpStatusFromError("HTTP 401"), 401);
  assert.equal(remote.httpStatusFromError(new Error("HTTP 503")), 503);
  assert.equal(remote.httpStatusFromError("Failed to fetch"), null);
  const c = remote.classifyLiveAuthFailure;
  assert.equal(c({ httpStatus: 401, authEnabled: false, hostname: "remote-host.example" }), "login-required");
  assert.equal(c({ httpStatus: 401, authEnabled: false, hostname: "localhost" }), null);
  assert.equal(c({ httpStatus: 401, authEnabled: true, hostname: "remote-host.example" }), null);
  assert.equal(c({ httpStatus: 401, authEnabled: undefined, hostname: "remote-host.example" }), null);
  assert.equal(c({ httpStatus: 500, authEnabled: false, hostname: "remote-host.example" }), null);
  assert.equal(remote.describeAuthStatus(null, "localhost").state, "unknown");
  assert.equal(remote.describeAuthStatus({ enabled: true, authenticated: true }, "x").tone, "ok");
  assert.equal(remote.describeAuthStatus({ enabled: false }, "remote-host.example").showHelp, true);
  assert.equal(remote.describeAuthStatus({ enabled: false }, "localhost").state, "disabled-local");
});

function remoteDom(origin, authStatus) {
  const card = settingsDoc.getElementById("settingsLoginAccessGroup").outerHTML;
  const pill = html.slice(html.indexOf('<button class="fw-reconnect-pill"'), html.indexOf("</button>", html.indexOf('id="fwTailscaleReconnectPill"')) + 9);
  const dom = new JSDOM(`<!doctype html><div id="settingsBackdrop">${card}</div>${pill}`, { url: origin });
  const calls = [];
  dom.window.fetch = async (url) => { calls.push(url); return { ok: true, json: async () => authStatus }; };
  dom.window.__fwCheckAuthGate = () => calls.push("gate");
  return { dom, calls, $: (id) => dom.window.document.getElementById(id) };
}

test("remote 401 with Login off shows the login banner, then clears on reconnect", async () => {
  const { dom, calls, $ } = remoteDom("http://remote-host.example:9000/", { enabled: false, authenticated: false });
  remote.mount(dom.window);
  assert.equal(await remote.checkLiveFailure("Failed to fetch"), null);
  assert.deepEqual(calls.filter((c) => c === "/v1/auth/status").length <= 1, true);
  assert.equal(await remote.checkLiveFailure("HTTP 401"), "login-required");
  assert.equal($("fwTailscaleReconnectText").textContent, remote.LOGIN_REQUIRED_TEXT);
  assert.equal($("fwTailscaleReconnectPill").dataset.fwState, "login-required");
  assert.equal(remote.pillText(), remote.LOGIN_REQUIRED_TEXT);
  assert.equal($("fwLoginAccessTag").textContent, "Login off");
  assert.ok($("fwLoginAccessTag").classList.contains("danger"));
  assert.equal($("fwLoginAccessHelp").hidden, false);
  assert.equal($("fwLoginAccessOrigin").textContent, "http://remote-host.example:9000");
  dom.window.dispatchEvent(new dom.window.Event("fw:live-connected"));
  assert.equal($("fwTailscaleReconnectText").textContent, "Reconnecting to Tailscale…");
  assert.equal($("fwTailscaleReconnectPill").dataset.fwState, undefined);
  assert.equal(remote.pillText(), "");
});

test("stale in-flight checkLiveFailure does not re-set login-required after fw:live-connected", async () => {
  const { dom, $ } = remoteDom("http://remote-host.example:9000/", { enabled: false, authenticated: false });
  let resolveFetch;
  let notifyFetch;
  const fetchStarted = new Promise((r) => { notifyFetch = r; });
  dom.window.fetch = () => {
    notifyFetch();
    return new Promise((r) => { resolveFetch = () => r({ ok: true, json: async () => ({ enabled: false }) }); });
  };
  remote.mount(dom.window);
  const pending = remote.checkLiveFailure("HTTP 401");
  await fetchStarted;
  dom.window.dispatchEvent(new dom.window.Event("fw:live-connected"));
  resolveFetch();
  assert.equal(await pending, null);
  assert.equal($("fwTailscaleReconnectPill").dataset.fwState, undefined);
  assert.equal(remote.pillText(), "");
});

test("401 with Login on hands off to the sign-in gate; loopback never shows the banner", async () => {
  const on = remoteDom("http://remote-host.example/", { enabled: true, authenticated: false });
  remote.mount(on.dom.window);
  assert.equal(await remote.checkLiveFailure("HTTP 401"), null);
  assert.ok(on.calls.includes("gate"));
  assert.equal(on.$("fwLoginAccessTag").textContent, "Login on · signed out");
  const local = remoteDom("http://localhost:9000/", { enabled: false });
  remote.mount(local.dom.window);
  assert.equal(await remote.checkLiveFailure("HTTP 401"), null);
  assert.equal(local.$("fwLoginAccessHelp").hidden, false, "local page still explains remote access");
  assert.notEqual(local.$("fwTailscaleReconnectPill").dataset.fwState, "login-required");
});

test("index.html wires the live poll, pill, card and assets", () => {
  const catchAt = html.indexOf("liveFetchErr = String(err && err.message ? err.message : err);");
  assert.ok(catchAt > 0);
  assert.ok(html.slice(catchAt, catchAt + 200).includes("window.fwRemoteAccess?.checkLiveFailure?.(liveFetchErr);"));
  assert.ok(html.includes('textEl.textContent = window.fwRemoteAccess?.pillText?.() || "Reconnecting to Tailscale…";'));
  for (const id of ["fwLoginAccessTag", "fwLoginAccessDetail", "fwLoginAccessHelp", "fwLoginAccessOrigin", "fwLoginAccessRefreshBtn"]) {
    assert.equal(html.split(`id="${id}"`).length, 2, id);
  }
  const polishAt = html.indexOf('<script id="fwEightItemPolish20261210Script" defer src="assets/eight_item_polish.js"></script>');
  const sectionsAt = html.indexOf('<script id="fwSettingsSectionsScript" defer src="assets/settings_sections.js"></script>');
  assert.ok(polishAt > 0 && sectionsAt > polishAt, "sections load synchronously after polish");
  assert.ok(html.includes('<link id="fwSettingsOverhaulCss" rel="stylesheet" href="assets/styles/settings-overhaul.css">'));
  assert.ok(html.includes('<script id="fwRemoteAccessStatusScript" defer src="assets/remote_access_status.js"></script>'));
  for (const f of ["settings_sections.js", "remote_access_status.js", "styles/settings-overhaul.css"]) {
    assert.ok(embeddedRs.includes(`"${f}"`) && embeddedRs.includes(`web/assets/${f}")`), f);
  }
  assert.ok(!read("web/assets/eight_item_polish.js").includes("fw.settingsCollapsed.v1"), "one collapse mechanism");
});

test("new Settings assets stay small, CRLF and free of hosts or personal paths", () => {
  const limits = { "web/assets/settings_sections.js": 500, "web/assets/remote_access_status.js": 500, "web/assets/styles/settings-overhaul.css": 600 };
  for (const [file, max] of Object.entries(limits)) {
    const body = read(file);
    assert.doesNotMatch(body, /(?<!\r)\n/, file);
    assert.ok(body.split("\r\n").length <= max, file);
    assert.doesNotMatch(body, /\b(?!127\.)\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\b|\.ts\.net|[A-Za-z]:[\\/]Users|\/home\/|:\d{4,5}\b/, file);
  }
});
