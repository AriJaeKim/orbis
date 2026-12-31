const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const SOURCE_PATH = require.resolve("../web/assets/backlog_panel.js");
const SUMMARY_URL = "/v1/backlog/status-summary";
const SUMMARY = "## Backlog\nCounts: " + JSON.stringify({total: 3, by_status: {blocked: 1, todo: 2},
  by_priority: {P0: 1, P2: 2}}) + "\nlast_reconciled_at: 2026-12-15T10:00:00Z\n**degraded** github rate limited\n"
  + "P0 BL-0001 blocked org/app <test>\n";

// Runs the classic script in a fresh context whose dynamic import() loads the real generated V1_ROUTES module.
function run(context) {
  vm.runInNewContext(fs.readFileSync(SOURCE_PATH, "utf8"), context, {
    filename: SOURCE_PATH, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
  });
}
const settle = () => new Promise(resolve => setTimeout(resolve, 20));

class Element {
  constructor(tag) { this.tag = tag; this.children = []; this.value = ""; }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  setAttribute(name, value) { this[name] = value; }
  reset() { for (const child of this.children) child.value = ""; }
  nodes() { return [this, ...this.children.flatMap(child => child.nodes())]; }
}

test("backlog panel filters, creates, transitions by ID and submits receipts", async () => {
  let panel, fail = false;
  const calls = [];
  const item = {id:"BL-0001", title:"<test>", repo:"org/app", priority:"P0",
    status:"blocked", source:"schedule:test", notes:"check logs"};
  const document = {
    getElementById: id => id === "backlogPanel" && {before: node => { panel = node; }},
    createElement: tag => new Element(tag)
  };
  const fetch = async (url, opts) => {
    calls.push([url, opts.method, opts.body && JSON.parse(opts.body)]);
    return {ok: !fail, status: fail ? 503 : 200, json: async () => ({items:[item], counts:{total:1}}),
      text: async () => SUMMARY};
  };
  run({document, fetch, URLSearchParams});
  await settle();
  const find = label => panel.nodes().find(n => n.textContent === label || n["aria-label"] === label);
  const submit = form => form.onsubmit({preventDefault() {}});
  const posts = () => calls.filter(call => call[1] === "POST");
  const summaryCalls = () => calls.filter(call => call[0] === SUMMARY_URL).length;
  const summary = () => panel.nodes().find(n => n.id === "backlogStatusSummary");
  assert.deepEqual(calls[0].slice(0,2), ["/v1/backlog?limit=25&offset=0","GET"]);
  assert.deepEqual(calls[1].slice(0,2), [SUMMARY_URL, "GET"]);
  assert.equal(summary().textContent, "Active: 3 (blocked 1, todo 2) · P0 1 · Reconciled: 2026-12-15T10:00:00Z"
    + " · Degraded: github rate limited");
  assert.equal(summary().className, "backlog-summary is-degraded");
  for (const text of ["P0","schedule:test","check logs"," BL-0001 · <test>"]) assert.ok(find(text));
  const filter = find("Filter by status");
  filter.value = "blocked";
  await filter.onchange();
  assert.match(calls.at(-1)[0], /status=blocked/);
  assert.equal(summaryCalls(), 1, "filtering and paging do not refetch the summary");
  item.status = "todo";
  await find("Unblock → todo").onclick();
  assert.deepEqual(posts().at(-1), ["/v1/backlog","POST",{id:item.id, action:"unblock"}]);
  assert.equal(summaryCalls(), 2, "a mutation refreshes the status summary");
  await find("Approve → in progress").onclick();
  assert.equal(posts().at(-1)[2].action, "approve");
  find("Title").value = "New";
  find("Repository").value = "org/app";
  await submit(panel.nodes().find(n => n.tag === "form"));
  assert.deepEqual(posts().at(-1)[2], {title:"New", repo:"org/app", priority:"P2",
    status:"todo", notes:null, source:"web_backlog"});
  for (const [label, kind] of [["Complete","merged_pr"],["Drop","dropped_by_owner"]]) {
    const form = panel.nodes().find(n => n.children.includes(find(label))).children[1];
    form.children[0].value = "org/app#12";
    form.children[1].value = "reviewed";
    await submit(form);
    const [url, method, body] = posts().at(-1);
    assert.equal(url, "/v1/backlog/BL-0001/close");
    assert.equal(method, "POST");
    assert.equal(body.receipt.kind, kind);
    assert.equal(body.receipt.note, "reviewed");
    assert.ok(Date.parse(body.receipt.at));
  }
  fail = true;
  await find("Refresh").onclick();
  assert.match(panel.nodes().find(n => n.role === "status").textContent, /unavailable/);
  assert.equal(summary().textContent, "Status summary unavailable. Request failed (503).");
});

test("manual proposals use review actions only and surface duplicate matches", async () => {
  let panel, duplicate = false;
  const posts = [];
  const item = {id: "BL-0071", title: "Review", repo: "app", status: "proposed", priority: "P1"};
  const document = {
    getElementById: id => id === "backlogPanel" && {before: node => { panel = node; }},
    createElement: tag => new Element(tag)
  };
  const fetch = async (url, opts) => {
    if (opts.method === "POST") posts.push([url, JSON.parse(opts.body)]);
    return {ok: true, text: async () => SUMMARY, json: async () => opts.method === "POST"
      ? {deduped: duplicate, existing_id: item.id, existing_status: "proposed"}
      : {items: [item], counts: {total: 1}}};
  };
  run({document, fetch, URLSearchParams});
  await settle();
  const find = label => panel.nodes().find(n => n.textContent === label || n["aria-label"] === label);
  const submit = form => form.onsubmit({preventDefault() {}});
  for (duplicate of [false, true]) {
    find("Initial status").value = "proposed";
    find("Title").value = " Review ";
    find("Repository").value = "app";
    find("Priority").value = "P1";
    find("Notes").value = " why ";
    await submit(panel.nodes().find(n => n.tag === "form"));
    assert.deepEqual(posts.at(-1), ["/v1/backlog/propose",
      {project: "app", title: "Review", priority: "P1", description: "why", source: "manual"}]);
    assert.equal(find("Filter by status").value, duplicate ? "all" : "proposed");
  }
  assert.ok(find("Already exists: BL-0071 (proposed). 1 items"));
  for (const label of ["Complete", "Drop", "Approve ? in progress"]) assert.equal(find(label), undefined);
  await find("Promote to todo").onclick();
  assert.deepEqual(posts.at(-1), ["/v1/backlog/BL-0071/promote", {}]);
  const reason = find("Dismissal reason");
  const dismiss = panel.nodes().find(n => n.children.includes(reason));
  reason.value = " ";
  await submit(dismiss);
  assert.equal(posts.length, 3);
  reason.value = " obsolete ";
  await submit(dismiss);
  assert.deepEqual(posts.at(-1), ["/v1/backlog/BL-0071/dismiss", {reason: "obsolete"}]);
});

test("backlog status summary reports a clean ledger and rejects unrecognised bodies", async () => {
  let panel, body = "## Backlog\nCounts: {\"total\":0,\"by_status\":{},\"by_priority\":{}}\nlast_reconciled_at: 2026-12-15T09:00:00Z\n";
  const document = {
    getElementById: id => id === "backlogPanel" && {before: node => { panel = node; }},
    createElement: tag => new Element(tag)
  };
  const fetch = async () => ({ok: true, status: 200, json: async () => ({items: [], counts: {total: 0}}),
    text: async () => body});
  run({document, fetch, URLSearchParams});
  await settle();
  const summary = panel.nodes().find(n => n.id === "backlogStatusSummary");
  assert.equal(summary.textContent, "Active: 0 · Reconciled: 2026-12-15T09:00:00Z");
  assert.equal(summary.className, "backlog-summary");
  body = "<html>login</html>";
  await panel.nodes().find(n => n.textContent === "Refresh").onclick();
  assert.equal(summary.textContent, "Status summary unavailable. Summary format not recognised.");
});

test("a leased task names its holder and is released only after a confirmation", async () => {
  let panel;
  const posts = [];
  const host = "<img src=x onerror=alert(1)>";
  const free = {id: "BL-0002", title: "free", repo: "app", priority: "P2", status: "todo", claim_owner_host: null};
  const held = {...free, id: "BL-0001", status: "in_progress", claim_owner_host: host, claim_worker_id: "w1",
    claim_expires_at: new Date(Date.now() + 65.5 * 60000).toISOString()};
  const items = [held, free, {...held, id: "BL-0003", claim_worker_id: null, claim_expires_at: null}];
  const document = {
    getElementById: id => id === "backlogPanel" && {before: node => { panel = node; }},
    createElement: tag => new Element(tag)
  };
  const fetch = async (url, opts) => {
    if (opts.method === "POST") posts.push([url, JSON.parse(opts.body)]);
    return {ok: true, status: 200, json: async () => ({items, counts: {total: 3}}), text: async () => SUMMARY};
  };
  run({document, fetch, URLSearchParams});
  await settle();
  const texts = () => panel.nodes().map(n => n.textContent);
  assert.ok(texts().includes("Claimed by " + host + " (w1) · 1 h 5 min left"));
  assert.ok(texts().includes("Claimed by " + host));
  assert.equal(texts().filter(text => text === "Force Release").length, 2, "an unclaimed task has no release button");
  const release = panel.nodes().find(n => n.textContent === "Force Release");
  await release.onclick();
  assert.deepEqual(posts, []);
  assert.equal(release.textContent, "Confirm Force Release");
  await release.onclick();
  assert.deepEqual(posts, [["/v1/backlog/BL-0001/release", {force: true}]]);
});
