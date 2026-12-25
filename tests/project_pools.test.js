const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

class Node {
  constructor(tag) { this.tag = tag; this.children = []; this.attributes = {}; this.value = ""; }
  setAttribute(key, value) { this.attributes[key] = value; }
  append(...nodes) { for (const node of nodes) { node.parent = this; this.children.push(node); } }
  replaceChildren(...nodes) { this.children = []; this.append(...nodes); }
  remove() { this.parent.children = this.parent.children.filter((node) => node !== this); }
  all() { return [this, ...this.children.flatMap((node) => node.all())]; }
  get text() { return this.all().map((node) => node.textContent ?? "").join("\n"); }
}
const project = (id, extra = {}) => ({
  settings: {project_id: id}, active_workers: 3, queued_demand: 2, allocated_budget: 5, stretched_slots: 4,
  runs_locally: true, placements: [{host_id: "local", workers: 2}], reason: "demand_met", ...extra
});
const engine = () => ({
  disk_free_gb: 50, limits: {max_open_prs: 4},
  slot_refill: {enabled: true, min_active_streams: 2, max_active_streams: 8, project_pools: [{project_id: "orbis", label: "Orbis"}]}
});

async function mount(state = {engine_settings: engine()}) {
  const patches = [];
  const page = new Node("div");
  page.offsetParent = page;
  const live = {
    refill_enabled: true, pools_configured: true, max_active_streams: 8, active_workers: 3, global_available_slots: 5,
    projects: [project("orbis"), project("elnath", {reason: "cpu_gated"})],
    hosts: [
      {host_id: "local", label: "tower", online: true, ram_pct: 40, max_ram_pct: 85, cpu_pct: 90, max_cpu_pct: 90, cpu_gated: true, available_slots: 0},
      {host_id: "linked.test", label: "linked.test", online: false}
    ]
  };
  const context = {
    TextEncoder,
    document: {getElementById: (id) => id === "settingsPageEngine" ? page : null, createElement: (tag) => new Node(tag)},
    window: {clearTimeout() {}, setTimeout(fn) { this.tick = fn; }},
    fetch: async (url, options) => {
      if (url === "/v1/slot-refill/pools") return {ok: true, json: async () => live};
      assert.equal(url, "/v1/toggles");
      if (options.method === "PATCH") {
        const patch = JSON.parse(options.body);
        patches.push(patch);
        state = {...state, ...patch};
      }
      return {ok: true, json: async () => ({ok: true, toggles: structuredClone(state)})};
    }
  };
  const filename = path.resolve(__dirname, "../web/assets/project_pools.js");
  vm.runInNewContext(fs.readFileSync(filename, "utf8"), context, {
    filename, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
  });
  const section = page.children[0];
  section.open = true;
  await section.ontoggle();
  const find = (match) => section.all().filter(match);
  return {
    section, patches, live, window: context.window,
    change: (update) => { state = update(state); },
    click: (text) => find((node) => node.tag === "button" && node.textContent === text)[0].onclick(),
    inputs: (label) => find((node) => node.attributes["aria-label"] === label),
    status: () => find((node) => node.attributes.role === "status")[0].textContent
  };
}

test("shows live workers, stretching and computer gates", async () => {
  const {section, window, live} = await mount();
  assert.match(section.text, /3 active \/ 5 allocated \/ 4 stretched, 2 queued\. All queued work has a slot\. Next: 2 on local/);
  assert.match(section.text, /elnath: .*Waiting for CPU/);
  assert.match(section.text, /tower \(this computer\): CPU 90% of 90% \(holding new work\), RAM 40% of 85%/);
  assert.match(section.text, /linked\.test: offline/);
  live.active_workers = 7;
  await window.tick();
  assert.match(section.text, /7 of 8 workers active/);
});

test("adds, edits and removes pools without changing other engine settings", async () => {
  const ui = await mount();
  ui.inputs("Maximum workers")[0].value = "6";
  ui.inputs("Repository name")[0].value = " PMH Sidekick ";
  ui.click("Add project");
  ui.click("Set limits for elnath");
  ui.inputs("Minimum workers")[2].value = "2";
  await ui.click("Save pools");
  assert.equal(ui.status(), "Saved.");
  const sent = ui.patches[0].engine_settings;
  assert.equal(sent.disk_free_gb, 50);
  assert.equal(sent.slot_refill.max_active_streams, 8);
  assert.deepEqual(sent.slot_refill.project_pools.map((p) => [p.project_id, p.label, p.min_workers, p.max_workers]),
    [["orbis", "Orbis", 0, 6], ["pmh-sidekick", "PMH Sidekick", 0, null], ["elnath", "elnath", 2, null]]);
  ui.click("Remove orbis");
  await ui.click("Save pools");
  assert.deepEqual(ui.patches[1].engine_settings.slot_refill.project_pools.map((p) => p.project_id), ["pmh-sidekick", "elnath"]);
});

test("saves computer limits and rejects invalid values", async () => {
  const ui = await mount();
  ui.click("Set default for any computer");
  ui.click("Add computer limit");
  ui.inputs("Computer")[1].value = "tower";
  await ui.click("Save pools");
  assert.match(ui.status(), /tower: set a CPU or RAM limit/);
  ui.inputs("CPU limit %")[1].value = "101";
  await ui.click("Save pools");
  assert.match(ui.status(), /from 10 to 100/);
  assert.equal(ui.patches.length, 0);
  ui.inputs("CPU limit %")[1].value = "90";
  await ui.click("Save pools");
  assert.deepEqual(ui.patches[0].engine_settings.slot_refill.host_guards, [
    {host: "*", max_cpu_pct: 85, max_ram_pct: null}, {host: "tower", max_cpu_pct: 90, max_ram_pct: null}]);
});

test("keeps the draft when another client changed the pools", async () => {
  const ui = await mount();
  ui.inputs("Maximum workers")[0].value = "6";
  ui.change((state) => { const next = structuredClone(state); next.engine_settings.slot_refill.project_pools = []; return next; });
  await ui.click("Save pools");
  assert.match(ui.status(), /changed elsewhere/);
  assert.equal(ui.patches.length, 0);
  assert.equal(ui.inputs("Maximum workers")[0].value, "6");
});

test("keeps refill on when no engine settings are saved", async () => {
  const ui = await mount({});
  await ui.click("Save pools");
  assert.equal(ui.patches[0].engine_settings.slot_refill.enabled, true);
});

test("cleans repository names and rejects long ones", async () => {
  const ui = await mount();
  const add = (name) => { ui.inputs("Repository name")[0].value = name; ui.click("Add project"); };
  add("/Owner//Repo/");
  add("//");
  add("a".repeat(129));
  assert.match(ui.status(), /Shorten the repository name to 128 characters/);
  add("a".repeat(128));
  await ui.click("Save pools");
  assert.deepEqual(ui.patches[0].engine_settings.slot_refill.project_pools.map((p) => p.project_id),
    ["orbis", "owner/repo", "a".repeat(128)]);
});

test("rejects long saved names and labels over 128 bytes", async () => {
  const state = engine();
  state.slot_refill.project_pools.push({project_id: "a".repeat(129), label: "Long"});
  const ui = await mount({engine_settings: state});
  await ui.click("Save pools");
  assert.match(ui.status(), /Shorten the repository name to 128 characters/);
  ui.click("Remove " + "a".repeat(129));
  const label = ui.inputs("Label")[0];
  label.value = "é".repeat(65);
  await ui.click("Save pools");
  assert.match(ui.status(), /orbis: Shorten the label to 128 bytes/);
  assert.equal(ui.patches.length, 0);
  label.value = "é".repeat(64);
  await ui.click("Save pools");
  assert.equal(ui.patches[0].engine_settings.slot_refill.project_pools[0].label, "é".repeat(64));
});

test("round-trips refill_mode and shows empty_backlog_paused status", async () => {
  const state = engine();
  state.slot_refill.project_pools = [{project_id: "orbis", label: "Orbis", refill_mode: "burn_until_on_pace"}];
  const ui = await mount({engine_settings: state});
  assert.equal(ui.inputs("Refill mode")[0].value, "burn_until_on_pace");
  ui.live.empty_backlog_paused = true;
  ui.live.projects[0].reason = "empty_backlog_paused";
  await ui.window.tick();
  assert.match(ui.section.text, /Empty backlog — refill paused/);
  assert.match(ui.section.text, /Paused \(empty backlog\)/);

  ui.inputs("Repository name")[0].value = "elnath";
  ui.click("Add project");
  assert.equal(ui.inputs("Refill mode")[1].value, "always");
  ui.inputs("Refill mode")[1].value = "burn_until_on_pace";
  ui.inputs("Refill mode")[0].value = "always";
  await ui.click("Save pools");
  assert.equal(ui.status(), "Saved.");
  assert.deepEqual(
    ui.patches[0].engine_settings.slot_refill.project_pools.map((p) => [p.project_id, p.refill_mode]),
    [["orbis", "always"], ["elnath", "burn_until_on_pace"]]
  );
  assert.equal(ui.inputs("Refill mode")[0].value, "always");
  assert.equal(ui.inputs("Refill mode")[1].value, "burn_until_on_pace");
});
