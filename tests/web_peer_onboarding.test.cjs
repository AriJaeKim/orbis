"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const oss = require("../web/assets/oss_onboarding.js");
const cards = require("../web/assets/onboarding_cards.js");

async function mount(t, state = "unconfigured") {
  const { V1_ROUTES: routes } = await import("../web/assets/generated/v1-routes.js");
  const dom = new JSDOM('<div class="onboarding-body"></div>', {url: "https://dashboard.test/"});
  const {window} = dom;
  const {document} = window;
  t.after(() => window.close());
  window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  window.HTMLDialogElement.prototype.close = function () { this.open = false; };
  const facts = {
    schema_version: 1, host: "local.example.test", state, reasons: [], role: null,
    identities: [{node_id:"main.example.test", eligible:true, pinned:true, reasons:[]},
      {node_id:"other.example.test", eligible:false, pinned:false, reasons:["not_pinned"]}],
    roots: [{name:"library", repo:"github.com/org/library", project_id:"books", reasons:[]}],
    projects: [{id:"books", name:"Library", root:"library", shared:true}],
    providers: [{provider:"codex", instance:"codex", catalog_id:"codex", installed:true, authenticated:null,
      admitted:false, local_eligible:false, remote_eligible:false, reasons:["provider_admission_held"],
      models:[{id:"<exact>"}, {id:"retired",retired:true}], catalog_fetched_at:new Date().toISOString()}],
    runners: [{kind:"builtin", id:"codex", enabled:true}],
  };
  const calls = [], overrides = {};
  async function fetch(url, options) {
    const body = options.body && JSON.parse(options.body);
    calls.push({url, body, options});
    const reply = overrides[url]?.(body);
    if (reply) return reply;
    const data = {
      [routes.getOnboardingDiscover]: facts,
      [routes.getPeers]: {config_sync:{status:"in_sync"}},
      [routes.getDoctor]: {daemon:{status:"connected"}},
      [routes.getProjects]: {roots:[]},
      [routes.postModelsProbe]: {},
      [routes.postOnboardingPlan]: {host:facts.host, desired:{projects:[], runners:[], ...body},
        plan_hash:"a".repeat(64), audience:[...new Set([...(facts.incoming?.senders || []), ...(body?.incoming?.senders || [])])], projects:[],
        changes:[{action:"remove", section:"shared_project", value:"old"}],
        confirmations:[{code:"review_changes"}], blockers:[]},
      [routes.postOnboardingApply]: {host:facts.host, state:"active", status:"applied",
        plan_hash:body?.plan_hash, role:body?.desired?.role, sender_verification_pending:body?.desired?.incoming.allow, drift:[]},
      [routes.postOnboardingVerify]: {eligible:true, launched:false, receiver_checked:true, blockers:[], target_node:body?.target_node},
    }[url];
    assert.ok(data, url);
    return {ok:true, json:async () => structuredClone(data)};
  }
  const env = {window, document, routes, fetch};
  window.fwOssOnboarding = oss.createController(env);
  const controller = cards.createController(env);
  const dialog = () => document.querySelector("dialog");
  const find = (selector, label) => {
    const node = [...dialog().querySelectorAll(selector)].find(n => n.textContent.trim() === label);
    assert.ok(node, label + " in " + dialog().textContent);
    return node;
  };
  const click = label => {
    const btn = find("button", label);
    assert.equal(btn.disabled, false);
    return btn.onclick();
  };
  const input = label => find("label", label).querySelector("input");
  const toggle = label => input(label).click();
  function fill(label, value) {
    const node = input(label);
    node.value = value;
    node.dispatchEvent(new window.Event("input"));
  }
  const posts = () => calls.filter(c => c.body);
  return {env, controller, dialog, input, click, toggle, fill, find, posts, calls, facts, overrides, routes};
}

test("doctor opens local setup, skip persists only explicit opt-out and manual repair stays available", async t => {
  const {env, controller, dialog, input, click, toggle, posts, calls} = await mount(t);
  controller.mountIntoDom();
  await controller.checkComputer();
  await env.document.getElementById("fwSetupComputerBtn").onclick();
  assert.match(dialog().textContent, /local.example.test.*Config sync · in_sync.*Incoming consent.*Runnable capacity/);
  assert.equal(input("Local only").checked, true);
  toggle("Don't ask on every launch");
  await click("Skip");
  const count = calls.length;
  await controller.openSetup(true);
  assert.equal(calls.length, count);
  await controller.openSetup();
  assert.equal(dialog().open, true);
  assert.deepEqual(posts(), []);
  await click("Skip");
  env.window.fwPairing = {crossOrigin: () => true, base: () => "https://paired.test"};
  await controller.openSetup();
  assert.match(dialog().textContent, /Open the dashboard directly/);
  assert.deepEqual(posts(), []);
});

test("models and projects are explicit, probe is manual, root previews never leave the browser", async t => {
  const {controller, dialog, input, click, fill, posts, routes} = await mount(t);
  await controller.openSetup();
  await click("Next");
  assert.match(dialog().textContent, /authenticated unknown.*held yes.*provider_admission_held.*min old/);
  assert.equal(input("retired (retired)").disabled, true);
  await click("Recheck");
  assert.equal(posts().length, 0);
  await click("Refresh");
  assert.equal(posts()[0].url, routes.postModelsProbe);
  await click("Next");
  assert.equal(input("Use library").checked, false);
  fill("New root name", "extra");
  fill("Local path", "/private/example");
  assert.match(dialog().textContent, /\+ "extra": "\/private\/example"/);
  await click("Next");
  await click("Review changes");
  assert.deepEqual(posts()[1].body, {role:"local_only", schema_version:1, projects:[], runners:[], incoming:{allow:false}});
  assert.match(dialog().textContent, /remove · shared_project · old/);
  await click("Back");
  assert.equal(posts().length, 2);
});

async function incoming(ui) {
  const {controller, click, toggle, input, find, posts} = ui;
  await controller.openSetup();
  toggle("Receive read-only");
  await click("Next");
  toggle("<exact>");
  await click("Next");
  toggle("Use library");
  await click("Next");
  assert.ok(input("other.example.test · pinned no · not_pinned").disabled);
  toggle("main.example.test · pinned yes · none");
  toggle("Include portable tasks without a project");
  toggle("Include schedules and failover leases");
  await click("Review changes");
  assert.deepEqual(posts()[0].body, {schema_version:1, role:"receive_read_only",
    projects:[{root:"library", repo:"github.com/org/library", preferred_id:"books", name:"Library"}],
    runners:[{provider:"codex", instance:"codex", models:["<exact>"]}],
    incoming:{allow:true, senders:["main.example.test"], roots:["library"], providers:["codex"], portable:true, schedules:true}});
  assert.equal(ui.dialog().querySelector("exact"), null);
  for (const label of ["Allow incoming read-only work", "Allow portable tasks", "Allow schedules and failover leases", "Accept the listed confirmations"]) {
    assert.equal(input(label).checked, false);
    assert.equal(find("button", "Apply reviewed changes").disabled, true);
    toggle(label);
  }
}

test("apply binds consent to the reviewed hash, checks the receiver and revokes via review", async t => {
  const ui = await mount(t);
  const {click, toggle, fill, dialog, posts, routes, overrides} = ui;
  ui.facts.incoming = {allow:true, senders:["old.test"], providers:[], roots:[]};
  await incoming(ui);
  ui.find("p", "Trusted senders · main.example.test");
  ui.find("p", "Affected computers · old.test, main.example.test");
  await click("Apply reviewed changes");
  assert.equal(posts()[1].url, routes.postOnboardingApply);
  assert.equal(posts()[1].body.plan_hash, "a".repeat(64));
  assert.ok(posts()[1].body.client_request_id);
  assert.deepEqual(posts()[1].body.desired, posts()[0].body);
  assert.match(dialog().textContent, /Waiting for Main verification/);
  for (const [label, value] of [["Receiver","peer.test"],["GitHub repository","github.com/org/library"],
    ["Parent thread","thread"],["Provider","codex"],["Exact model ID","<exact>"]]) fill(label,value);
  overrides[routes.postOnboardingVerify] = () => ({ok:true,json:async () => ({eligible:true, receiver_checked:false,
    launched:false, stage:"sender", blockers:["peer_offline"]})});
  await click("Verify (dry-run)");
  assert.match(dialog().textContent, /sender · peer_offline/);
  assert.deepEqual(posts()[2].body, {dry_run:true, task_kind:"research", permission_mode:"read_only", target_node:"peer.test",
    repo:"github.com/org/library", parent_thread_id:"thread", provider:"codex", model:"<exact>"});
  delete overrides[routes.postOnboardingVerify];
  await click("Retry verification");
  assert.match(dialog().textContent, /Receiver verified/);
  await click("Revoke");
  assert.equal(posts().at(-1).url, routes.postOnboardingPlan);
  toggle("Accept the listed confirmations");
  await click("Apply reviewed changes");
  assert.deepEqual(posts().at(-1).body.desired.incoming, {allow:false});
});

for (const status of [403,409,422,503]) test("apply refusal " + status + " preserves safe recovery", async t => {
  const ui = await mount(t);
  const {controller, click, toggle, input, dialog, overrides, routes, posts, facts} = ui;
  await incoming(ui);
  overrides[routes.postOnboardingApply] = () => ({ok:false,status,json:async () => ({
    error:{code:"apply_failed"},stage:"projects",blockers:[{code:"check_root",subject:"library"}]})});
  await click("Apply reviewed changes");
  assert.match(dialog().textContent, /apply_failed · projects · check_root library/);
  delete overrides[routes.postOnboardingApply];
  if (status !== 503) {
    assert.doesNotMatch(dialog().textContent, /Apply reviewed changes/);
    await click("Review changes");
    assert.equal(input("Allow incoming read-only work").checked, false);
    return;
  }
  await click("Skip");
  facts.state = "denied";
  await controller.openSetup();
  await click("Resume");
  for (const label of ["Allow incoming read-only work", "Allow portable tasks", "Allow schedules and failover leases", "Accept the listed confirmations"]) toggle(label);
  await click("Apply reviewed changes");
  assert.deepEqual(posts()[2].body, posts()[1].body);
});

for (const state of ["denied", "corrupt"]) test(state + " without a browser journal rebuilds choices and blockers prevent apply", async t => {
  const {controller, click, dialog, overrides, routes, facts} = await mount(t, state);
  await controller.openSetup();
  await click("Resume");
  await click("Next");
  await click("Next");
  overrides[routes.postOnboardingPlan] = desired => ({ok:true,json:async () => ({
    desired, host:facts.host, plan_hash:"hash", projects:[], audience:[], changes:[], confirmations:[], blockers:[{code:"blocked"}]})});
  await click("Review changes");
  assert.match(dialog().textContent, /Blockers · blocked/);
  assert.doesNotMatch(dialog().textContent, /Apply reviewed changes/);
});

test("existing role and sharing are visible but never substitute for incoming consent", async t => {
  const ui = await mount(t, "active");
  const {facts, controller, input, click, posts, dialog} = ui;
  facts.role = "send_and_receive";
  facts.incoming = {allow:true, providers:["codex"], roots:["library"], senders:["main.example.test"], portable:true, schedules:true};
  await controller.openSetup();
  assert.ok(input("Both").checked);
  assert.match(dialog().textContent, /Saved senders · main.example.test/);
  await click("Next");
  assert.equal(input("<exact>").checked, false);
  await click("Next");
  assert.equal(input("Use library").checked, false);
  await click("Next");
  assert.equal(input("main.example.test · pinned yes · none").checked, false);
  assert.equal(input("Include portable tasks without a project").checked, false);
  assert.equal(input("Include schedules and failover leases").checked, false);
  assert.deepEqual(posts(), []);
});

test("Quick Connect returns to the provider step without a hidden probe", async t => {
  const {env, controller, click, dialog, posts} = await mount(t);
  const {window, document} = env;
  const settings = document.createElement("div");
  settings.id = "settingsBackdrop";
  const quick = document.createElement("button");
  quick.id = "fwxTabQuick";
  let clicked = false;
  quick.onclick = () => { clicked = true; };
  document.body.append(settings, quick);
  window.fwOpenSettings = page => {
    assert.equal(page, "providers");
    settings.classList.add("is-open");
  };
  await controller.openSetup();
  await click("Next");
  await click("Quick Connect");
  assert.equal(dialog().open, false);
  assert.ok(clicked);
  settings.classList.remove("is-open");
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(dialog().open);
  assert.match(dialog().textContent, /Providers & models/);
  assert.deepEqual(posts(), []);
});

test("peer settings entry opens setup and a successful apply refreshes visible manual controls", async t => {
  const {env, controller, click, toggle} = await mount(t);
  const {window, document} = env;
  const fs = require("node:fs");
  const vm = require("node:vm");
  const html = fs.readFileSync(require.resolve("../web/index.html"), "utf8");
  for (const id of ["peerPairingTemplate", "peerNodesTemplate"]) {
    const start = html.indexOf('<template id="' + id + '"');
    assert.ok(start > 0);
    document.body.insertAdjacentHTML("beforeend", html.slice(start, html.indexOf("</template>", start) + 11));
  }
  document.body.insertAdjacentHTML("beforeend", '<div id="settingsPageGeneral"></div><div id="overviewParallelLanesPanel"></div>');
  window.fwOnboardingCards = controller;
  const filename = require.resolve("../web/assets/peer_nodes.js");
  vm.runInNewContext(fs.readFileSync(filename, "utf8"), {window, document, AbortController, fetch:env.fetch},
    {filename, importModuleDynamically:vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER});
  const section = document.getElementById("peerNodes");
  let refreshes = 0;
  section.ontoggle = () => { refreshes++; };
  section.open = true;
  await new Promise(resolve => window.setTimeout(resolve, 5));
  const before = refreshes;
  const setup = Array.from(document.querySelectorAll("#peerPairing button")).find(b => b.textContent === "Set up this computer");
  await setup.onclick();
  await click("Next");
  await click("Next");
  await click("Next");
  await click("Review changes");
  assert.equal(refreshes, before);
  toggle("Accept the listed confirmations");
  await click("Apply reviewed changes");
  assert.equal(refreshes, before + 1);
});

async function startup(t, state) {
  const {env, calls, routes} = await mount(t, state);
  if (state === "active") env.window.localStorage.setItem("fw_live_onboarded_v13", "1");
  const {window, document, fetch} = env;
  const fs = require("node:fs");
  const vm = require("node:vm");
  const filename = require.resolve("../web/assets/onboarding_cards.js");
  window.fwPairing = {state:{status:"connected"}, crossOrigin: () => false};
  window.fwWhenShown = () => {};
  vm.runInNewContext(fs.readFileSync(filename, "utf8"), {window, document, fetch, MutationObserver:window.MutationObserver},
    {filename, importModuleDynamically:vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER});
  await new Promise(resolve => setImmediate(resolve));
  return {window, document, calls, routes};
}

test("active policy never auto-opens on page load or reconnect", async t => {
  const {window, document, calls, routes} = await startup(t, "active");
  assert.equal(calls.filter(c => c.url === routes.getOnboardingDiscover).length, 1);
  assert.equal(document.querySelector("dialog[open]"), null);
  window.dispatchEvent(new window.Event("fw:pairing-connected"));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls.filter(c => c.url === routes.getOnboardingDiscover).length, 1);
  assert.equal(document.querySelector("dialog[open]"), null);
});

test("only a connected local experience completion offers the wizard automatically", async t => {
  const {window, document, calls, routes} = await startup(t);
  assert.equal(calls.length, 0);
  const tour = document.createElement("dialog");
  tour.id = "fwTourDialog";
  document.body.append(tour);
  window.localStorage.setItem("fw_live_onboarded_v13", "1");
  tour.dispatchEvent(new window.Event("close"));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls.filter(c => c.url === routes.getOnboardingDiscover).length, 1);
  assert.equal(calls.some(c => c.body), false);
  assert.ok(document.querySelector("dialog[open]"));
  document.querySelector("dialog[open]").close();
  tour.dispatchEvent(new window.Event("close"));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(document.querySelector("dialog[open]"), null);
  assert.equal(calls.filter(c => c.url === routes.getOnboardingDiscover).length, 1);
});

test("automatic discovery skips active policy, failed discovery and open backdrops", async t => {
  for (const fail of [false, true]) {
    const {controller, env, overrides, routes, calls, dialog} = await mount(t, "active");
    const backdrop = env.document.createElement("div");
    env.document.body.append(backdrop);
    backdrop.className = "is-open";
    for (const id of ["settingsBackdrop", "onboardingBackdrop"]) {
      backdrop.id = id;
      await controller.openSetup(true);
      assert.equal(calls.length, 0);
    }
    backdrop.remove();
    if (fail) overrides[routes.getOnboardingDiscover] = () => ({ok:false, status:503, json:async () => ({})});
    await controller.openSetup(true);
    assert.equal(dialog().open, false);
    assert.equal(calls.filter(c => c.url === routes.getOnboardingDiscover).length, 1);
    await controller.openSetup();
    assert.equal(dialog().open, true);
  }
});

async function revoke(t) {
  const ui = await mount(t, "active");
  ui.facts.role = "receive_read_only";
  ui.facts.incoming = {allow:true, senders:["old.test"], providers:[], roots:[]};
  await ui.controller.openSetup();
  await ui.click("Verify & revoke");
  await ui.click("Revoke");
  ui.find("p", "Trusted senders · None");
  ui.find("p", "Affected computers · old.test");
  return ui;
}

for (const status of [403,409,422]) test("revoke keeps local-only intent through Back and refusal " + status, async t => {
  const {click, toggle, posts, overrides, routes} = await revoke(t);
  await click("Back");
  await click("Review changes");
  overrides[routes.postOnboardingApply] = () => ({ok:false, status, json:async () => ({})});
  toggle("Accept the listed confirmations");
  await click("Apply reviewed changes");
  await click("Review changes");
  const plans = posts().filter(c => c.url === routes.postOnboardingPlan);
  assert.equal(plans.length, 3);
  for (const {body} of plans) assert.deepEqual(body, {schema_version:1,role:"local_only",incoming:{allow:false}});
});

test("resumed revoke with superseded receipt rediscovers policy without reporting success", async t => {
  const {env, click, toggle, posts, calls, controller, dialog, overrides, routes, facts} = await revoke(t);
  let events = 0;
  env.window.addEventListener("fw:peer-setup-applied", () => events++);
  overrides[routes.postOnboardingApply] = () => ({ok:false, status:503, json:async () => ({})});
  toggle("Accept the listed confirmations");
  await click("Apply reviewed changes");
  await click("Skip");
  await controller.openSetup(true);
  assert.ok(dialog().open);
  await click("Resume");
  overrides[routes.postOnboardingApply] = body => ({ok:true, json:async () => ({
    state:"active", status:"applied", host:facts.host, plan_hash:body.plan_hash, drift:[{code:"policy_superseded"}]})});
  facts.incoming.senders = ["new.test"];
  toggle("Accept the listed confirmations");
  await click("Apply reviewed changes");
  assert.deepEqual(posts()[2].body, posts()[1].body);
  assert.equal(calls.filter(c => c.url === routes.getOnboardingDiscover).length, 3);
  assert.equal(events, 0);
  assert.equal(env.window.sessionStorage.getItem("orbis.peerSetup.pending"), null);
  assert.match(dialog().textContent, /Policy changed.*review again.*Saved senders · new.test/);
  assert.doesNotMatch(dialog().textContent, /Setup applied|Resume|Apply reviewed changes/);
});
