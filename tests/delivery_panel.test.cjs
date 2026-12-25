"use strict";
// Tests for web/assets/delivery_panel.js: rendering, actions, and unknown values.
const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const rootDir = path.join(__dirname, "..");
const read = (...parts) => readFileSync(path.join(rootDir, ...parts), "utf8");
const source = read("web", "assets", "delivery_panel.js");
const generated = read("web", "assets", "generated", "v1-routes.js");
const V1 = "/v1/messages";

function makeNode(tag) {
  const listeners = new Map();
  return {
    tagName: tag.toUpperCase(), id: "", className: "", textContent: "", value: "", disabled: false, children: [],
    append(...items) { this.children.push(...items); },
    replaceChildren(...items) { this.children = [...items]; },
    addEventListener(type, fn) { listeners.set(type, fn); },
    async emit(type) { await listeners.get(type)({ target: this }); }
  };
}
function findAll(root, pred, hits = []) {
  if (pred(root)) hits.push(root);
  for (const child of root.children || []) findAll(child, pred, hits);
  return hits;
}
const allText = root => findAll(root, n => n.textContent).map(n => n.textContent).join(" ");

// The real generated table, so a renamed route fails here.
const ROUTES = Object.fromEntries([...generated.matchAll(/^ {2}(\w+): "([^"]+)",$/gm)].map(m => [m[1], m[2]]));

const COUNTS = { pending: 1, attempting: 0, retry_wait: 0, unconfirmed: 1, delivered: 7, dead_letter: 1, cancelled: 0 };
const SETTINGS = {
  chain_window_s: 600, max_chain_hops: 32, repeat_window_s: 300, max_identical_payloads: 2, auth_hold_s: 900
};
const delivery = (id, state, extra) => ({
  id, seq: 1, transport: "t3", message_id: "msg_1", target: "t3:one", generation: 0, state, attempts: 1,
  last_code: null, possible_duplicate: false, next_attempt_ms: null, created_ms: 1, updated_ms: 1, ...extra
});

function setup(overrides = {}) {
  const calls = [];
  const replies = {
    ["GET " + V1 + "/deliveries"]: { schema_version: 1, ledger: "ok", counts: COUNTS, deliveries: [], next_before: null },
    ["GET " + V1 + "/dead-targets"]: { schema_version: 1, ledger: "ok", targets: [] },
    ["GET " + V1 + "/loop-guard"]: { schema_version: 1, ledger: "ok", settings: SETTINGS, holds: [] },
    ...overrides
  };
  const window = {
    fwPrivateFetch: async (url, options) => {
      assert.equal(options.credentials, "same-origin");
      assert.equal(options.redirect, "error");
      assert.equal(options.cache, "no-store");
      const body = options.body === undefined ? undefined : JSON.parse(options.body);
      calls.push({ url, method: options.method, body });
      const reply = replies[options.method + " " + url.split("?")[0]] ?? {};
      const status = reply.status || 200;
      return { ok: status < 300, status, json: async () => reply.body || reply };
    }
  };
  vm.runInNewContext(source, { window, document: { createElement: makeNode } });
  const host = makeNode("div");
  const panel = window.fwDeliveryPanel.mount(host, async () => ROUTES);
  const by = id => findAll(host, n => n.id === id)[0];
  const button = text => findAll(host, n => n.tagName === "BUTTON" && n.textContent === text)[0];
  const input = label => findAll(host, n => n.tagName === "INPUT" && n.ariaLabel === label)[0];
  return { host, panel, calls, replies, by, button, input, writes: () => calls.filter(c => c.method !== "GET") };
}

test("the asset is embedded, loaded before ops_panels.js, and builds text nodes only", () => {
  assert.ok(source.split("\n").length < 500);
  assert.doesNotMatch(source, /\b(innerHTML|outerHTML|insertAdjacentHTML|document\.write|setInterval)\b/);
  const html = require("./support/web_page.cjs").dashboardPage();
  const at = html.indexOf('<script defer src="assets/delivery_panel.js"></script>');
  assert.ok(at > 0 && at < html.indexOf('<script defer src="assets/ops_panels.js"></script>'));
  assert.match(read("rust/crates/fw-daemon/src/web_host_routes/web_ui/embedded_assets.rs"), /web\/assets\/delivery_panel\.js/);
  assert.match(read("web", "assets", "ops_panels.js"), /fwDeliveryPanel\?\.mount\(wakeCard\.card\)/);
});

test("shows counts, reasons, holds and limits", async () => {
  const h = setup();
  h.replies["GET " + V1 + "/deliveries"].deliveries = [
    delivery("a", "dead_letter", { last_code: "thread_archived" }), delivery("b", "attempting"), delivery("c", "delivered")
  ];
  h.replies["GET " + V1 + "/loop-guard"].holds = [{ target: "*", provider: "claude", reason: "authentication", until_ms: 1 }];
  await h.panel.load();
  assert.match(allText(h.by("fwDeliveryCounts")), /Delivered 7/);
  assert.match(allText(h.by("fwDeliveryList")), /t3:one · Stopped · Thread is archived/);
  assert.match(allText(h.by("fwDeliveryHolds")), /All claude threads · sign-in problem/);
  assert.equal(h.input("Replies in one chain").value, "32");
  const labels = findAll(h.by("fwDeliveryList"), n => n.tagName === "BUTTON").map(n => n.textContent);
  assert.deepEqual(labels, ["Send again", "Discard"], "a running or finished send has no actions");
});

test("an unreadable ledger is unknown, never zero or empty", async () => {
  const none = Object.fromEntries(Object.keys(COUNTS).map(key => [key, null]));
  const h = setup({
    ["GET " + V1 + "/deliveries"]: { ledger: "unavailable", counts: none, deliveries: [], next_before: null },
    ["GET " + V1 + "/dead-targets"]: { ledger: "unavailable", targets: null },
    ["GET " + V1 + "/loop-guard"]: { ledger: "unavailable", settings: null, holds: null }
  });
  await h.panel.load();
  assert.doesNotMatch(allText(h.by("fwDeliveryCounts")), /\d/);
  assert.match(allText(h.by("fwDeliveryCounts")), /Pending —/);
  assert.match(allText(h.by("fwDeliveryList")), /state is unknown/);
  assert.match(allText(h.by("fwDeadTargets")), /unknown/);
  assert.match(allText(h.by("fwDeliveryHolds")), /unknown/);
  assert.equal(h.input("Replies in one chain").value, "");
  assert.ok(h.by("fwLoopGuardSave").disabled);
});

test("one failed request does not hide the other parts", async () => {
  const h = setup({ ["GET " + V1 + "/deliveries"]: { status: 500, body: {} } });
  await h.panel.load();
  assert.match(allText(h.by("fwDeliveryCounts")), /HTTP 500/);
  assert.match(allText(h.by("fwDeadTargets")), /No closed targets/);
});

test("an unconfirmed message is sent again only after a second choice", async () => {
  const h = setup();
  h.replies["GET " + V1 + "/deliveries"].deliveries = [delivery("ab12", "unconfirmed")];
  await h.panel.load();
  await h.button("Send again…").emit("click");
  assert.equal(h.writes().length, 0);
  assert.match(allText(h.host), /may already have arrived/);
  await h.button("Keep waiting").emit("click");
  await h.button("Send again…").emit("click");
  await h.button("Send anyway").emit("click");
  assert.deepEqual(h.writes(), [
    { url: V1 + "/deliveries/ab12/replay", method: "POST", body: { accept_possible_duplicate: true } }
  ]);
  assert.match(allText(h.by("fwDeliveryStatus")), /Queued to send again/);
});

test("discard, clear and failed actions report their result", async () => {
  const h = setup({ ["POST " + V1 + "/deliveries/ab12/replay"]: { status: 409, body: { error: { code: "delivery_superseded" } } } });
  h.replies["GET " + V1 + "/deliveries"].deliveries = [delivery("ab12", "dead_letter")];
  h.replies["GET " + V1 + "/dead-targets"].targets = [{ target: "t3:one", code: "project_deleted" }];
  await h.panel.load();
  await h.button("Send again").emit("click");
  assert.match(allText(h.by("fwDeliveryStatus")), /newer attempt already exists/);
  await h.button("Discard").emit("click");
  await h.button("Clear").emit("click");
  await h.button("Clear all").emit("click");
  assert.deepEqual(h.writes().map(c => [c.url, c.body]), [
    [V1 + "/deliveries/ab12/replay", { accept_possible_duplicate: false }],
    [V1 + "/deliveries/ab12/discard", {}],
    [V1 + "/dead-targets/clear", { target: "t3:one" }],
    [V1 + "/dead-targets/clear", {}]
  ]);
});

test("limits are checked, kept while editing, and saved", async () => {
  const h = setup();
  await h.panel.load();
  const hops = h.input("Replies in one chain");
  for (const bad of ["", "0", "1.5", "1001"]) {
    hops.value = bad;
    await h.by("fwLoopGuardSave").emit("click");
    assert.match(allText(h.by("fwDeliveryStatus")), /from 1 to 1000/);
  }
  assert.equal(h.writes().length, 0);
  hops.value = "8";
  await hops.emit("input");
  await h.panel.load();
  assert.equal(hops.value, "8", "a refresh keeps the edit");
  await h.by("fwLoopGuardSave").emit("click");
  assert.deepEqual(h.writes(), [{ url: V1 + "/loop-guard", method: "PUT", body: { ...SETTINGS, max_chain_hops: 8 } }]);
});

test("filter and paging build the expected queries", async () => {
  const h = setup();
  h.replies["GET " + V1 + "/deliveries"].next_before = 41;
  await h.panel.load();
  await h.button("Older").emit("click");
  h.by("fwDeliveryFilter").value = "dead_letter";
  await h.by("fwDeliveryFilter").emit("change");
  const lists = h.calls.filter(c => c.url.startsWith(V1 + "/deliveries")).map(c => c.url.split("?")[1]);
  assert.deepEqual(lists, ["limit=20", "limit=20&before=41", "limit=20&state=dead_letter"]);
});
