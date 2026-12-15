const {test} = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync("web/index.html", "utf8");

function between(start, end) {
  const from = html.indexOf(start);
  assert.ok(from >= 0, "missing: " + start);
  const to = html.indexOf(end, from);
  assert.ok(to > from, "missing: " + end);
  return html.slice(from, to);
}

test("loops UI treats only an executing scheduler as running", () => {
  const source = between("  let loopsScheduler = null;", "  let loopsLiveMap");
  const probe = (status) =>
    vm.runInNewContext(source + "\nloopsScheduler = " + JSON.stringify(status) + ";\nloopsNotRunning()");
  assert.equal(probe(null), false, "older daemon without the field is not flagged");
  assert.equal(probe({mode: "executing", executes: true}), false);
  assert.equal(probe({mode: "record_only", executes: false}), true);
  assert.equal(probe({mode: "edit_only", executes: false}), true);
  assert.equal(probe({mode: "disabled", executes: false}), true);
});

test("enabled loops the daemon will not run are not counted active", () => {
  const counted = between("const activeCount = loopsNotRunning()", ";");
  const filter = vm.runInNewContext(
    "(allItems) => " + counted.replace("const activeCount = ", ""), {loopsNotRunning: () => false});
  const items = [
    {enabled: true, runs: true},
    {enabled: true, runs: null},
    {enabled: true, runs: false},
    {enabled: false, runs: false},
  ];
  assert.equal(filter(items), 2);
});

test("loop catalog reads daemon scheduler status and effective_active", () => {
  const fetchSource = between("  async function fetchLoopsCatalog()", "  // Wire Loop Editor controls");
  assert.match(fetchSource, /loopsScheduler = \(res\.ok && res\.data && res\.data\.scheduler\) \|\| null/);
  assert.match(fetchSource, /NOT running: scheduler is/);
  assert.match(html, /live\.effective_active/);
  assert.match(html, /"Not running · "/);
});

function fakeNode(tag) {
  const n = {tag, className: "", textContent: "", children: [], dataset: {}, style: {}};
  n.appendChild = (c) => { n.children.push(c); return c; };
  n.append = (...cs) => cs.forEach(n.appendChild);
  n.replaceChildren = () => { n.children = []; };
  n.setAttribute = () => {};
  n.addEventListener = () => {};
  n.querySelector = (sel) => (sel === ".fws-list" ? n.list : n.tagNode);
  Object.defineProperty(n, "childElementCount", {get: () => n.children.length});
  return n;
}

function texts(n) {
  return [n.textContent].concat(...n.children.map(texts));
}

function renderSchedules(state) {
  const card = fakeNode("card");
  card.list = fakeNode("list");
  card.tagNode = fakeNode("tag");
  const src = between("  function fwsEnabled(s) {", "  function fwsIsoFrom") +
    between("  function renderFws(st, force) {", "  function fwsField(");
  const ctx = {
    FWS: {sig: ""},
    $: () => card,
    document: {createElement: fakeNode},
    el: (tag, cls, text) => {
      const n = fakeNode(tag);
      n.className = cls || "";
      n.textContent = text == null ? "" : text;
      return n;
    },
    fwsIsoFrom: () => null, fwsCadenceLabel: () => "", fwsOutputLabel: () => "", when: () => "",
    fwsAction() {}, openScheduleActionMenu() {}, wireScheduleRow() {},
  };
  vm.runInNewContext(src + "\nrenderFws(" + JSON.stringify(state) + ", true);", ctx);
  return {tag: card.tagNode, rows: texts(card.list)};
}

test("schedule dashboard is not green-active when the scheduler cannot execute", () => {
  const item = {id: "s1", name: "Nightly", enabled: true};
  const live = renderSchedules({items: [item], scheduler: {mode: "executing", executes: true}});
  assert.equal(live.tag.textContent, "1/1 active");
  assert.match(live.tag.className, /\bok\b/);
  const idle = renderSchedules({
    items: [item], scheduler: {mode: "record_only", executes: false, reason: "no dispatcher"},
  });
  assert.doesNotMatch(idle.tag.textContent, /1\/1 active/);
  assert.match(idle.tag.textContent, /not running/);
  assert.doesNotMatch(idle.tag.className, /\bok\b/);
  assert.ok(idle.rows.some((t) => /NOT running: scheduler is record only/.test(t)), "banner");
  assert.ok(idle.rows.includes("NOT RUNNING"), "row pill");
  assert.ok(!idle.rows.includes("ACTIVE"));
});

test("stale running flags never show RUNNING when the scheduler cannot execute", () => {
  const stale = {id: "s2", name: "Stale", enabled: true, running: true, last_run_status: "running"};
  const idle = renderSchedules({items: [stale], scheduler: {mode: "record_only", executes: false}});
  assert.ok(idle.rows.includes("NOT RUNNING"), "row pill");
  assert.ok(!idle.rows.includes("RUNNING"), "no stale RUNNING pill");
});

test("custom loops do not count active when the scheduler cannot execute", () => {
  const counted = between("const activeCount = loopsNotRunning()", ";");
  const count = (executes, items) => vm.runInNewContext(
    "(allItems) => " + counted.replace("const activeCount = ", ""),
    {loopsNotRunning: () => !executes})(items);
  const custom = [{enabled: true, runs: null}];
  assert.equal(count(true, custom), 1);
  assert.equal(count(false, custom), 0);
  assert.equal(count(false, [{enabled: true, runs: true}]), 0);
});

test("toggle banner follows effective_active, never claiming active", async () => {
  const src = between("  async function toggleLoop(", "    if (isWaveBUnavailableStatus(res.status)");
  const run = async (data) => {
    const banners = [];
    const ctx = {
      loopsLiveMap: {}, catalogImprovement: [], catalogAutopilot: [], nativeSchedulesById: {},
      loopsScheduler: null, loopsBackendAvailable: false,
      findLoopById: () => ({name: "L", schedule_id: ""}),
      isScheduleBackedId: () => false,
      setBothLoopBanners: (msg, tone) => banners.push([msg, tone]),
      apiJson: async () => ({ok: true, status: 200, data}),
      readLoopOverrides: () => ({overrides: {}, custom: {}}), writeLoopOverrides() {},
      toast() {}, renderAllLoops() {},
    };
    ctx.loopsNotRunning = () => !!(ctx.loopsScheduler && ctx.loopsScheduler.executes === false);
    await vm.runInNewContext(src + "\n}\ntoggleLoop('l1', true)", ctx);
    return banners[banners.length - 1];
  };
  const [okMsg, okTone] = await run({loop: {effective_active: true}});
  assert.match(okMsg, /" active\./);
  assert.equal(okTone, "is-ok");
  const [msg, tone] = await run({
    loop: {enabled: true, effective_active: false, inactive_reason: "scheduler_record_only"},
  });
  assert.doesNotMatch(msg, /" active/);
  assert.match(msg, /NOT running \(scheduler record only\)/);
  assert.equal(tone, "is-warn");
  const [m2] = await run({scheduler: {mode: "record_only", executes: false}});
  assert.match(m2, /NOT running/);
});
