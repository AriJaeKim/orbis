"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const page = require("./support/web_page.cjs").dashboardPage().replaceAll("\r\n", "\n");
const HOST = "office.example.ts.net";
const REMOTE = "https://" + HOST + ":8444";
const LOCAL = "http://127.0.0.1:39180";
const LOGIN = LOCAL + "/#login";
const tick = () => new Promise(resolve => setImmediate(resolve));

// Exercise the actual scripts together with their generated routes. Only the
// HTTP transport, clipboard and the surrounding dashboard are test doubles.
async function open(t, address, { auth, health, onboarded, saved, os = "Windows", denyCopy } = {}) {
  const group = page.slice(page.indexOf('<div class="setting-group" id="settingsLoginAccessGroup"'),
    page.indexOf('id="fwLoginAccessRefreshBtn"')) + 'id="fwLoginAccessRefreshBtn"></button></div></div>';
  const dom = new JSDOM('<div id="settingsBackdrop">' + group + '</div>' +
    '<button id="fwTailscaleReconnectPill"><span id="fwTailscaleReconnectText"></span></button>',
    { url: address, runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const w = dom.window;
  const calls = [], copies = [], settings = [];
  const $ = selector => w.document.querySelector(selector);
  const status = { auth, health };
  const origin = w.location.origin;
  if (onboarded) w.localStorage.setItem("fw_live_onboarded_v13", "1");
  if (saved) w.localStorage.setItem("fw_server_url_override_v1", saved);
  Object.defineProperty(w.navigator, "platform", { value: os });
  w.navigator.clipboard = { writeText: async value => {
    if (denyCopy) throw Error("blocked");
    copies.push(value);
  } };
  w.fwOpenSettings = name => settings.push(name);
  w.fwSettingsSections = { reveal: el => settings.push(el.id) };
  w.fwStartFirstTour = () => settings.push("tour");
  w.fetch = async (input, init = {}) => {
    const url = new URL(input, origin);
    calls.push({ url, init });
    if (url.origin !== origin) throw new TypeError("Failed to fetch");
    const reply = (body, code = 200) => new Response(JSON.stringify(body), { status: code });
    if (url.pathname === "/v1/auth/init") {
      status.auth = { enabled: true, authenticated: true };
      return reply({ enabled: true, recovery_codes: ["example-code-1", "example-code-2"] });
    }
    const data = url.pathname === "/v1/auth/status" ? status.auth : status.health;
    if (data === "offline") throw new TypeError("Failed to fetch");
    if (data === "html") return new Response("<html>static</html>");
    if (typeof data === "number") return reply({}, data);
    return data ? reply(data) : reply({}, 404);
  };
  const scripts = ["assets/connect_guide.js", "auth_gate.js", "assets/connect_onboarding.js",
    "assets/auth_init_card.js", "assets/remote_access_status.js"];
  let previous = 0;
  for (const file of scripts) {
    const index = page.indexOf(file + '"');
    assert.ok(index > previous, file + " load order");
    previous = index;
    const filename = require.resolve("../web/" + file);
    vm.runInContext(fs.readFileSync(filename, "utf8"), dom.getInternalVMContext(), {
      filename, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
    });
  }
  const controller = await w.fwPairingReady;
  await w.fwRemoteAccess.refresh();
  await tick();
  return { w, $, status, calls, copies, settings, controller };
}

test("remote setup stays on the serving host across 401, retries and sign-in", async t => {
  const env = await open(t, REMOTE + "/?token=do-not-copy#private", { auth: { enabled: false }, saved: LOCAL });
  const { w, $, status, calls, copies, controller } = env;
  assert.equal(await w.fwRemoteAccess.checkLiveFailure("HTTP 401"), "login-required");
  const panel = $("#fwConnectPanel");
  assert.equal($("#fwAuthInitCard"), null);
  assert.equal($("#fwAuthLoginOverlay"), null);
  assert.equal($("#fwTailscaleReconnectPill").hidden, true);
  assert.equal(controller.needsLogin(), true);
  assert.equal($("#fwSetupInstructions a").href, LOGIN);
  assert.match(panel.textContent, /office\.example\.ts\.net itself/);
  assert.equal(panel.querySelectorAll("ol li").length, 3);
  assert.match(panel.querySelector("[aria-current]").textContent, /2\. Login enabled/);
  await $("#fwCopySetupLink").onclick();
  assert.equal(copies.pop(), LOGIN);
  await $("#fwCopySetupPrompt").onclick();
  const prompt = copies.pop();
  assert.ok(prompt.includes(REMOTE) && prompt.includes(LOGIN));
  assert.match(prompt, /browser reports windows/i);
  assert.match(prompt, /Confirm the operating system of office\.example\.ts\.net/);
  assert.match(prompt, /PowerShell.*Command Prompt.*macOS \/ Linux/);
  assert.match(prompt, /shell history/);
  assert.doesNotMatch(prompt, /do-not-copy|private#|[?]token|#private|run fleet-watch/);
  status.auth = "offline";
  status.health = "offline";
  await $("#fwConnectBtn").onclick();
  assert.equal(controller.state.status, "remote-offline");
  assert.doesNotMatch(panel.textContent, /isn't running/);
  status.auth = { enabled: true, authenticated: false };
  await $("#fwConnectBtn").onclick();
  assert.equal(panel.hidden, true);
  assert.equal(w.document.querySelectorAll("#fwCopySetupPrompt").length, 1);
  assert.ok($("#fwAuthLoginOverlay input[autocomplete=current-password]"));
  assert.equal($("#fwAuthLoginOverlay a").href, REMOTE + "/");
  assert.match($("#fwAuthLoginOverlay [aria-current]").textContent, /3\. Connected & ready/);
  assert.ok(calls.every(c => c.url.origin === REMOTE && !c.init.body));
});

test("Login on opens just the existing sign-in form, with a safe prompt and the current address", async t => {
  const { $, calls, copies, controller } = await open(t, REMOTE, { auth: { enabled: true, authenticated: false } });
  assert.equal(controller.state.status, "sign-in");
  assert.equal($("#fwConnectPanel"), null);
  assert.ok($("#fwAuthLoginOverlay form"));
  await $("#fwCopySetupPrompt").onclick();
  assert.match(copies[0], /existing account/);
  assert.ok(calls.every(c => c.url.origin === REMOTE));
});

test("a remote 401 leaves setup as the only message even if project sync starts before the probe finishes", async t => {
  const { controller, w, $ } = await open(t, REMOTE, { auth: { enabled: false } });
  const gate = Promise.withResolvers();
  const reads = [];
  const context = {
    isConnected: () => true, fwPairingReady: gate.promise,
    serialize: job => Promise.resolve().then(job),
    requestProject: method => { reads.push(method); throw new Error("Project sync failed (401)"); },
  };
  const code = page.slice(page.indexOf("let projectSync = null;"), page.indexOf("async function addProject(raw)"));
  vm.runInNewContext(page.match(/const demoEpoch = .*;/)[0] + "\n" + code, context);
  const syncing = context.syncProjects();
  await tick();
  gate.resolve(controller);
  await syncing;
  assert.deepEqual(reads, []);
  assert.equal($("#fwConnectPanel").hidden, false);
  assert.ok(w.document.body.textContent.includes("Enable Login"));
});

test("a late 401 hands the setup panel directly to the sign-in gate", async t => {
  const { $, w, status } = await open(t, REMOTE, { auth: { enabled: false } });
  status.auth = { enabled: true };
  await w.fwRemoteAccess.checkLiveFailure("HTTP 401");
  await tick();
  assert.equal($("#fwConnectPanel").hidden, true);
  assert.equal(w.document.querySelectorAll("#fwCopySetupPrompt").length, 1);
  assert.ok($("#fwAuthLoginOverlay form"));
});

test("a signed-in host needs no tutorial or pairing even with an old saved address", async t => {
  const { $, calls, controller } = await open(t, "https://dashboard.example.org", {
    auth: { enabled: true, authenticated: true }, saved: LOCAL,
  });
  assert.equal(controller.state.status, "connected");
  assert.equal($("#fwConnectPanel"), null);
  assert.equal($("#fwAuthLoginOverlay"), null);
  assert.ok(calls.every(c => c.url.hostname === "dashboard.example.org"));
});

test("a daemon health response or a 401 keeps non-Tailscale hosts off the viewer's loopback", async t => {
  for (const [auth, health] of [[404, { ok: true, service: "fw-daemon" }], [404, {}], [401, 404], [503, 401]]) {
    const { $, controller, calls } = await open(t, "https://dashboard.example.org", { auth, health });
    assert.equal(controller.state.status, "remote-unknown");
    assert.doesNotMatch($("#fwConnectPanel").textContent, /isn't running/);
    assert.ok(calls.every(c => c.url.hostname === "dashboard.example.org"));
  }
});

const CONFIRMABLE = { enabled: false, owner_confirmation_available: true };

test("first run shows terminal steps, not the browser form, and follows Login once it is on", async t => {
  const { $, w, status, settings, calls } = await open(t, LOCAL, { auth: { enabled: false } });
  assert.match($("#fwConnectPanel").textContent, /Use Orbis on other devices/);
  assert.equal($("#fwSetupInstructions a").href, LOGIN);
  $("#fwConnectBtn").click();
  assert.deepEqual(settings, ["general", "fwLoginSetup"]);
  assert.equal($("#fwConnectPanel").hidden, true);
  const card = $("#fwAuthInitCard");
  assert.equal(card.hidden, false);
  assert.equal(w.document.activeElement, $("#fwAuthInitCheck"));
  const terminal = $("#fwAuthInitTerminal");
  assert.equal(terminal.hidden, false);
  assert.equal(terminal.querySelector("code").textContent, "fleet-watch auth init");
  assert.match(terminal.textContent, /cannot turn on Login from the browser/);
  assert.doesNotMatch(terminal.textContent, /confirm-init|confirmation code/);
  assert.equal($("#fwAuthInitForm").style.display, "none");
  status.auth = { enabled: true, authenticated: true };
  $("#fwAuthInitCheck").click();
  await tick();
  assert.equal(card.hidden, true);
  assert.ok(calls.every(c => c.url.pathname !== "/v1/auth/init"));
});

test("a build with an owner check opens the local form and preserves recovery codes through status refresh", async t => {
  const { $, w, settings, calls, copies } = await open(t, LOCAL, { auth: CONFIRMABLE });
  assert.match($("#fwConnectPanel").textContent, /Use Orbis on other devices/);
  assert.equal($("#fwSetupInstructions a").href, LOGIN);
  $("#fwConnectBtn").click();
  assert.deepEqual(settings, ["general", "fwLoginSetup"]);
  assert.equal($("#fwConnectPanel").hidden, true);
  assert.equal($("#fwAuthInitCard").hidden, false);
  assert.equal($("#fwAuthInitTerminal").hidden, true);
  assert.equal(w.document.activeElement, $("#fwAuthInitCode"));
  assert.match($("#fwAuthInitHostStep").textContent, /fleet-watch auth confirm-init/);
  $("#fwAuthInitCode").value = " abcd-1234 ef-56 ";
  $("#fwAuthInitPassword").value = "example-input";
  $("#fwAuthInitConfirm").value = "example-input";
  $("#fwAuthInitForm").requestSubmit();
  await tick();
  await w.fwRemoteAccess.refresh();
  await tick();
  assert.equal(calls.filter(c => c.url.pathname === "/v1/auth/init" && c.init.method === "POST").length, 1);
  const { init } = calls.find(c => c.url.pathname === "/v1/auth/init" && c.init.method === "POST");
  assert.deepEqual(JSON.parse(init.body), {
    username: "owner", password: "example-input", confirmation_code: "abcd1234ef56",
  });
  assert.equal(init.credentials, "same-origin");
  assert.deepEqual(Object.keys(init.headers), ["Content-Type"]);
  assert.equal($("#fwAuthInitCode").value, "");
  assert.equal($("#fwAuthInitPassword").value, "");
  assert.equal($("#fwAuthInitCard").hidden, false);
  assert.equal($("#fwAuthInitForm").style.display, "none");
  assert.equal($("#fwAuthInitRecoveryCodes").textContent, "example-code-1\nexample-code-2");
  assert.equal($("#fwAuthInitCard").querySelectorAll(".fw-step-done").length, 3);
  assert.deepEqual(copies, []);
  $("#fwAuthInitRecoveryBox button:last-child").click();
  assert.equal($("#fwAuthInitRecoveryCodes").textContent, "");
  assert.equal(settings.at(-1), "tour");
});

test("setup without a host confirmation code sends nothing and keeps no secret", async t => {
  const { $, calls } = await open(t, LOCAL, { auth: CONFIRMABLE });
  $("#fwConnectBtn").click();
  $("#fwAuthInitPassword").value = "example-input";
  $("#fwAuthInitConfirm").value = "example-input";
  $("#fwAuthInitForm").noValidate = true;
  $("#fwAuthInitForm").requestSubmit();
  await tick();
  assert.ok(calls.every(c => c.url.pathname !== "/v1/auth/init"));
  assert.match($("#fwAuthInitStatus").textContent, /confirmation code/);
  assert.equal($("#fwAuthInitPassword").value, "");
  assert.equal($("#fwAuthInitConfirm").value, "");
});

test("localhost users can stay local and the deep link can reopen setup after onboarding", async t => {
  const auth = { enabled: false };
  const local = await open(t, LOCAL, { auth });
  local.$("#fwLocalOnly").click();
  assert.deepEqual(local.settings, ["tour"]);
  assert.ok(local.calls.every(c => !c.init.body));
  const familiar = await open(t, LOCAL, { auth, onboarded: true });
  assert.equal(familiar.$("#fwConnectPanel"), null);
  familiar.w.location.hash = "#login";
  await new Promise(resolve => familiar.w.addEventListener("hashchange", resolve, { once: true }));
  await tick();
  assert.deepEqual(familiar.settings, ["general", "fwLoginSetup"]);
  const deep = await open(t, LOGIN, { auth, onboarded: true });
  assert.deepEqual(deep.settings, ["general", "fwLoginSetup"]);
  assert.equal(deep.$("#fwAuthInitCard").hidden, false);
});

test("tabs copy runnable host commands without embedding the remote URL or credentials", async t => {
  const { $, copies, w } = await open(t, REMOTE, { auth: { enabled: false } });
  const tabs = [...w.document.querySelectorAll("[role=tab]")];
  assert.deepEqual(tabs.map(b => b.textContent),
    ["Browser (Easiest)", "PowerShell", "Command Prompt (cmd)", "macOS / Linux"]);
  assert.equal(tabs[0].getAttribute("aria-selected"), "true");
  for (const [i, pattern] of [[1, /^Start-Process '/], [2, /^start "" "/], [3, /xdg-open/]]) {
    tabs[i].click();
    assert.equal(tabs[i].getAttribute("aria-selected"), "true");
    await $("#fwConnectCopyBtn").onclick();
    const text = copies.pop();
    assert.match(text, pattern);
    if (i === 3) assert.equal(text, `if command -v xdg-open >/dev/null; then xdg-open "${LOGIN}"; else open "${LOGIN}"; fi`);
    assert.ok(text.includes(LOGIN));
    assert.doesNotMatch(text, /password|office|run fleet-watch/i);
  }
  tabs[3].dispatchEvent(new w.KeyboardEvent("keydown", { key: "ArrowRight" }));
  assert.equal(w.document.activeElement, tabs[0]);
  assert.equal($("#fwSetupInstructions a").href, LOGIN);
});

test("a static site falls back to the local daemon and offers copyable startup help when offline", async t => {
  const { $, controller, copies, calls } = await open(t, "https://static.example.org", { auth: "html", health: "html" });
  assert.equal(controller.state.status, "unreachable");
  assert.ok(calls.some(c => c.url.origin === LOCAL && c.init.mode === "no-cors"));
  assert.equal($("#fwSetupInstructions a").href, LOCAL + "/");
  for (const [i, pattern] of [[1, /install.ps1/], [2, /^powershell.exe -NoProfile/], [3, /install.sh/]]) {
    $("#fwSetupTab" + i).click();
    await $("#fwConnectCopyBtn").onclick();
    assert.match(copies.pop(), pattern);
    await $("#fwCopyStart").onclick();
    const daemon = i === 3 ? '"$HOME/.fleet-watch/bin/fw-daemon"' : "fw-daemon";
    assert.equal(copies.pop(), daemon + " --run --web --port 39180");
  }
});

test("clipboard denial leaves selectable instructions and dev links stay on dev", async t => {
  const { $ } = await open(t, "https://" + HOST + ":8447", { auth: { enabled: false }, denyCopy: true });
  assert.equal($("#fwSetupInstructions a").href, "http://127.0.0.1:39280/#login");
  await $("#fwCopySetupPrompt").onclick();
  const field = $("textarea");
  assert.match(field.value, /39280/);
  assert.equal(field.selectionEnd, field.value.length);
});
