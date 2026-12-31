"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");

const read = path => readFileSync(join(__dirname, "..", path), "utf8");
const source = read("web/assets/peer_security.js");
// The canonical generated routes, so a renamed route fails here.
const routes = Object.fromEntries([...read("web/assets/generated/v1-routes.js").matchAll(/^\s+(\w+): "([^"]+)",/gm)]
  .map(([, name, path]) => [name, path]));
const HEX = "ab".repeat(32);
const tick = () => new Promise(resolve => setImmediate(resolve));

const snapshot = overrides => ({
  mode: "observe",
  identity: {peer_id: "desk.example", active_key_id: "key-host", public_key_hex: HEX},
  trusted_peers: [{peer_id: "laptop.example", label: "<img src=x onerror=alert(1)>", revoked: false,
    keys: [{key_id: "key-peer", public_key_hex: HEX, state: "active", valid_until_secs: null}]}],
  recent_failures: [{at_secs: 1760000000, code: "peer_signature_missing", reason: "<b>unsigned</b>",
    method: "GET", path: "/v1/peers", mode: "observe"}],
  ...overrides,
});

async function open(view = snapshot(), {confirmed = true, failure} = {}) {
  const dom = new JSDOM("<div id=root></div>", {runScripts: "outside-only"});
  const {window} = dom;
  window.eval(source);
  const sent = [], asked = [], copied = [];
  Object.defineProperty(window.navigator, "clipboard", {value: {writeText: async text => copied.push(text)}});
  const fetch = async (url, options) => {
    if (options.method === "GET") return {ok: true, json: async () => view};
    sent.push([url, options.method, JSON.parse(options.body)]);
    return failure ? {ok: false, status: 409, json: async () => ({error: {code: failure}})}
      : {ok: true, json: async () => ({})};
  };
  const root = window.document.getElementById("root");
  await window.fwPeerSecurity.mount(root, {routes, fetch, confirm: message => { asked.push(message); return confirmed; }});
  const button = name => [...root.querySelectorAll("button")]
    .find(node => (node.getAttribute("aria-label") || node.textContent) === name);
  const click = async name => { button(name).click(); await tick(); };
  const submit = async (label, values) => {
    const form = root.querySelector(`form[aria-label="${label}"]`);
    for (const [name, value] of Object.entries(values)) form.elements.namedItem(name).value = value;
    form.dispatchEvent(new window.Event("submit", {cancelable: true}));
    await tick();
  };
  const toggle = async () => { root.querySelector("[role=switch]").click(); await tick(); };
  return {window, root, sent, asked, copied, button, click, submit, toggle};
}

test("canonical identity routes exist", () => {
  assert.equal(routes.getPeersIdentity, "/v1/peers/identity");
  for (const name of ["Host", "Pin", "Rotate", "Revoke"]) {
    assert.equal(routes["postPeersIdentity" + name], "/v1/peers/identity/" + name.toLowerCase());
  }
  assert.equal(routes.patchToggles, "/v1/toggles");
});

test("shows identity, peers and failures as text only, and copies the public key", async () => {
  const page = await open();
  assert.match(page.root.textContent, /desk\.example[\s\S]*key-host/);
  assert.ok(page.root.textContent.includes("<img src=x onerror=alert(1)>"));
  assert.ok(page.root.textContent.includes("<b>unsigned</b>"));
  assert.equal(page.root.querySelector("img, b"), null);
  assert.doesNotMatch(source, /innerHTML|outerHTML|insertAdjacentHTML/);
  await page.click("Copy public key");
  assert.deepEqual(page.copied, [HEX]);
});

test("a failed, partial or unknown reply shows nothing as trusted", async () => {
  for (const view of [null, {identity: null}, snapshot({mode: "unknown"}), snapshot({trusted_peers: [{peer_id: "p"}]})]) {
    const page = await open(view);
    assert.match(page.root.textContent, /Peer identity is unavailable/);
    assert.doesNotMatch(page.root.textContent, /Trusted peers|key-host/);
    assert.equal(page.root.querySelector("[role=switch]"), null);
  }
});

test("revoked and expired keys are never reported active", async () => {
  const {window} = await open();
  const status = window.fwPeerSecurity.keyStatus;
  assert.equal(status({revoked: true}, {state: "active"}, 1), "revoked");
  assert.equal(status({revoked: false}, {state: "retiring", valid_until_secs: 100}, 100), "expired");
  assert.equal(status({revoked: false}, {state: "retiring", valid_until_secs: 100}, 99), "retiring");
});

test("initializes, stages and activates the host key", async () => {
  const empty = await open(snapshot({identity: null}));
  await empty.submit("Initialize host key", {peer_id: "desk.example"});
  assert.deepEqual(empty.sent, [[routes.postPeersIdentityHost, "POST", {action: "init", peer_id: "desk.example"}]]);
  const ready = await open();
  await ready.click("Stage new host key");
  assert.deepEqual(ready.sent[0][2], {action: "stage", peer_id: null});
  const staged = snapshot({identity: {...snapshot().identity, staged_key_id: "key-next", staged_public_key_hex: HEX}});
  const declined = await open(staged, {confirmed: false});
  await declined.click("Activate staged key");
  assert.deepEqual(declined.sent, []);
  const activated = await open(staged);
  await activated.click("Activate staged key");
  assert.deepEqual(activated.sent[0][2], {action: "activate", peer_id: null});
});

test("revoke needs explicit confirmation", async () => {
  const declined = await open(snapshot(), {confirmed: false});
  await declined.click("Revoke peer laptop.example");
  await declined.click("Revoke key key-peer of laptop.example");
  assert.equal(declined.asked.length, 2);
  assert.deepEqual(declined.sent, []);
  const page = await open();
  await page.click("Revoke key key-peer of laptop.example");
  await page.click("Revoke peer laptop.example");
  assert.deepEqual(page.sent, [
    [routes.postPeersIdentityRevoke, "POST", {peer_id: "laptop.example", key_id: "key-peer"}],
    [routes.postPeersIdentityRevoke, "POST", {peer_id: "laptop.example", key_id: null}],
  ]);
});

test("pins and rotates peer keys", async () => {
  const page = await open();
  await page.submit("Pin new peer key", {peer_id: "new.example", public_key_hex: HEX});
  await page.submit("Rotate peer key", {new_public_key_hex: HEX, overlap_secs: "60"});
  assert.deepEqual(page.sent, [
    [routes.postPeersIdentityPin, "POST", {peer_id: "new.example", label: null, public_key_hex: HEX, key_id: null}],
    [routes.postPeersIdentityRotate, "POST", {peer_id: "laptop.example", new_public_key_hex: HEX, new_key_id: null, overlap_secs: 60}],
  ]);
});

test("verification mode is patched after confirmation and reread from the daemon", async () => {
  const declined = await open(snapshot(), {confirmed: false});
  await declined.toggle();
  assert.deepEqual(declined.sent, []);
  const page = await open();
  await page.toggle();
  assert.deepEqual(page.sent, [[routes.patchToggles, "PATCH", {peer_verify_mode: "require"}]]);
  assert.equal(page.root.querySelector("[role=switch]").checked, false);
});

test("a refused change reports the daemon's code", async () => {
  const page = await open(snapshot(), {failure: "rotation_already_staged"});
  await page.click("Stage new host key");
  assert.equal(page.root.querySelector("[role=status]").textContent, "Change not confirmed: rotation_already_staged");
});

const deferred = () => {
  let resolve;
  return {promise: new Promise(done => { resolve = done; }), resolve};
};
const reply = view => ({ok: true, json: async () => view});

function panelWith(fetch, loadRoutes = async () => ({V1_ROUTES: routes})) {
  const {window} = new JSDOM("<div id=panel></div>", {runScripts: "outside-only"});
  window.eval(source);
  window.fetch = fetch;
  window.confirm = () => true;
  const section = window.fwPeerSecurity.attach(window.document.getElementById("panel"), loadRoutes);
  // jsdom queues its own toggle events; drive the handler directly.
  const handler = section.ontoggle;
  section.ontoggle = null;
  const toggle = open => { section.open = open; return handler(); };
  return {window, section, toggle};
}

test("malformed identity or key material shows nothing as trusted", async () => {
  const identity = snapshot().identity;
  const badKey = snapshot();
  badKey.trusted_peers[0].keys[0].public_key_hex = "ab";
  for (const view of [badKey,
    ...[{public_key_hex: "ab"}, {public_key_hex: "z".repeat(64)}, {staged_key_id: 7, staged_public_key_hex: HEX},
      {staged_key_id: "key-next", staged_public_key_hex: {}}, {staged_key_id: "key-next"}]
      .map(bad => snapshot({identity: {...identity, ...bad}}))]) {
    const page = await open(view);
    assert.match(page.root.textContent, /Peer identity is unavailable/);
    assert.doesNotMatch(page.root.textContent, /Trusted peers|key-host/);
  }
});

test("declining to activate or discard a staged key sends nothing", async () => {
  const staged = snapshot({identity: {...snapshot().identity, staged_key_id: "key-next", staged_public_key_hex: HEX}});
  const page = await open(staged, {confirmed: false});
  await page.click("Activate staged key");
  await page.click("Discard staged key");
  assert.equal(page.asked.length, 2);
  assert.deepEqual(page.sent, []);
});

test("a change is reported done only when the readback shows it", async () => {
  for (const [after, expected] of [
    [snapshot({mode: "require"}), "Verification mode set to require."],
    [snapshot(), "Change not confirmed: the daemon's state does not show it."],
    [null, "Change sent, but reading it back failed. Do not assume it applied."],
  ]) {
    const readback = deferred();
    let reads = 0;
    const panel = panelWith(async (url, options) => {
      if (options.method !== "GET") return reply({});
      return reads++ === 0 ? reply(snapshot()) : readback.promise;
    });
    await panel.toggle(true);
    panel.section.querySelector("[role=switch]").click();
    await tick();
    const status = panel.section.querySelector("[role=status]");
    assert.equal(status.textContent, "Saving…");
    readback.resolve(reply(after));
    await tick();
    assert.equal(status.textContent, expected);
  }
});

test("a change pending across close and reopen reports to the live panel", async () => {
  const patch = deferred();
  let mode = "observe", patches = 0, reads = 0;
  const panel = panelWith(async (url, options) => {
    if (options.method === "GET") { reads++; return reply(snapshot({mode})); }
    patches++;
    return patch.promise;
  });
  await panel.toggle(true);
  panel.section.querySelector("[role=switch]").click();
  await panel.toggle(false);
  await panel.toggle(true);
  assert.equal(panel.section.querySelector("[role=status]").textContent, "Saving…");
  panel.section.querySelector("[role=switch]").click();
  mode = "require";
  patch.resolve(reply({}));
  await tick();
  assert.equal(patches, 1);
  assert.equal(reads, 3);
  assert.equal(panel.section.querySelectorAll("[role=status]").length, 1);
  assert.equal(panel.section.querySelector("[role=status]").textContent, "Verification mode set to require.");
  assert.equal(panel.section.querySelector("[role=switch]").checked, true);
});

test("a readback superseded by reopening writes no banner", async () => {
  for (const stale of [snapshot({mode: "require"}), snapshot(), null]) {
    const readback = deferred();
    let reads = 0;
    const panel = panelWith(async (url, options) => {
      if (options.method !== "GET") return reply({});
      return ++reads === 2 ? readback.promise : reply(snapshot());
    });
    await panel.toggle(true);
    panel.section.querySelector("[role=switch]").click();
    await tick();
    await panel.toggle(false);
    await panel.toggle(true);
    readback.resolve(reply(stale));
    await tick();
    assert.equal(panel.section.querySelector("[role=status]").textContent, "");
    assert.equal(panel.section.querySelector("[role=switch]").checked, false);
  }
});

test("a discard is confirmed only if the active key did not change", async () => {
  const identity = snapshot().identity;
  const staged = {...identity, staged_key_id: "key-next", staged_public_key_hex: "cd".repeat(32)};
  for (const [after, expected] of [
    [identity, "Host key discard done."],
    [{...identity, staged_key_id: "", staged_public_key_hex: "cd".repeat(32)},
      "Change not confirmed: the daemon's state does not show it."],
    [{...identity, active_key_id: "key-next", public_key_hex: "cd".repeat(32)},
      "Change not confirmed: the daemon's state does not show it."],
  ]) {
    let changed = false;
    const panel = panelWith(async (url, options) => {
      if (options.method !== "GET") { changed = true; return reply({}); }
      return reply(snapshot({identity: changed ? after : staged}));
    });
    await panel.toggle(true);
    [...panel.section.querySelectorAll("button")].find(node => node.textContent === "Discard staged key").click();
    await tick();
    assert.equal(panel.section.querySelector("[role=status]").textContent, expected);
  }
});

test("a change that finishes after close is discarded without reading", async () => {
  const patch = deferred();
  let reads = 0;
  const panel = panelWith(async (url, options) => {
    if (options.method !== "GET") return patch.promise;
    reads++;
    return reply(snapshot());
  });
  await panel.toggle(true);
  panel.section.querySelector("[role=switch]").click();
  await panel.toggle(false);
  patch.resolve(reply({}));
  await tick();
  assert.equal(reads, 1);
  assert.doesNotMatch(panel.section.textContent, /desk\.example|Verification mode set/);
});

test("older reads and route loads never replace a newer panel", async () => {
  const gets = [], loads = [];
  const panel = panelWith(() => { const get = deferred(); gets.push(get); return get.promise; },
    () => { const load = deferred(); loads.push(load); return load.promise; });
  const first = panel.toggle(true);
  panel.toggle(false);
  const second = panel.toggle(true);
  loads[1].resolve({V1_ROUTES: routes});
  loads[0].resolve({V1_ROUTES: routes});
  await tick();
  assert.equal(gets.length, 1);
  panel.toggle(false);
  const third = panel.toggle(true);
  loads[2].resolve({V1_ROUTES: routes});
  await tick();
  gets[1].resolve(reply(snapshot({trusted_peers: []})));
  await tick();
  gets[0].resolve(reply(snapshot()));
  await Promise.all([first, second, third]);
  assert.match(panel.section.textContent, /No peer keys pinned/);
  assert.doesNotMatch(panel.section.textContent, /key-peer/);
});

test("the Peer computers panel wires the security controls, which read only when opened", async () => {
  assert.match(read("web/assets/peer_nodes.js"),
    /import\("\.\/peer_security\.js"\)\.then\(\(\) => window\.fwPeerSecurity\.attach\(section, routes\)\)/);
  const {window} = new JSDOM("<details id=panel></details>", {runScripts: "outside-only"});
  window.eval(source);
  const reads = [];
  window.fetch = async url => { reads.push(url); return {ok: true, json: async () => snapshot()}; };
  const panel = window.document.getElementById("panel");
  const section = window.fwPeerSecurity.attach(panel, async () => ({V1_ROUTES: routes}));
  assert.equal(section.parentNode, panel);
  assert.deepEqual(reads, []);
  section.open = true;
  await section.ontoggle();
  assert.deepEqual(reads, [routes.getPeersIdentity]);
  assert.match(section.textContent, /desk\.example/);
  section.open = false;
  await section.ontoggle();
  assert.doesNotMatch(section.textContent, /desk\.example/);
});
