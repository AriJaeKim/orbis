const {test} = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
require("../web/assets/schedule-run.js");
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
    between("  function fwsStatus(s) {", "  async function fwsRun(") +
    between("  function renderFws(st, force) {", "  function fwsField(");
  const ctx = {
    FWS: {sig: ""}, ScheduleRun: globalThis.ScheduleRun,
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

test("a queued manual run supersedes a paused schedule's previous success and surfaces failure", () => {
  const item = { id: "s", status: "paused", last_outcome: "old success", run_history: [{status: "pending"}] };
  assert.ok(renderSchedules({ items: [item] }).rows.includes("QUEUED"));
  item.last_run_status = "running";
  assert.ok(renderSchedules({ items: [item] }).rows.includes("RUNNING"));
  item.run_history[0] = { status: "failed", summary: "auth_error" };
  const failed = renderSchedules({ items: [item] }).rows;
  assert.ok(failed.includes("FAILED") && failed.includes("auth_error"));
});

test("run tracking distinguishes the running occurrence from a later pending one", () => {
  const a = { status: "pending", occurrence_id: "A", run_status: "running" };
  const b = { status: "pending", occurrence_id: "B", run_status: "queued" };
  const record = { last_run_status: "queued", run_history: [a, b] };
  assert.equal(ScheduleRun.state(record, a), "running");
  assert.equal(ScheduleRun.state(record, b), "queued");
});

test("failed menu uses the receipt from history even without last_run_status", () => {
  const wrap = fakeNode("div");
  const item = {run_history: [{status: "failed", summary: 'cli_failed {"provider":"gemini","exit_code":41,"failure_category":"auth_error"}'}]};
  const src = between("    const failed = stv[1]", "    const acts = el(");
  vm.runInNewContext(src, { wrap, item, isFw: true, stv: ["bad", "FAILED"], ScheduleRun,
    el: (tag, cls, text) => ({...fakeNode(tag), textContent: text}) });
  assert.match(wrap.children[0].textContent, /^gemini .* auth_error .* exit 41$/);
  assert.equal(wrap.children[0].dataset.tone, "bad");
});

test("offline toggle only queues status and never restores stale daemon fields", async () => {
  const cached = {id:"custom-test", schedule_id:"sched-1", prompt:"old", cadence:"daily", desc:"old", enabled:false};
  const store = {custom:{[cached.id]:cached}, overrides:{}};
  const daemon = {id:"sched-1", prompt:"fresh", desc:"updated", cadence:"hourly", status:"paused"};
  const ctx = { readLoopOverrides: () => store, writeLoopOverrides() {}, nativeSchedulesById: {"sched-1":daemon},
    loopsLiveMap:{}, catalogImprovement:[], catalogAutopilot:[], ALL_CURATED_LOOPS:[], CURATED_LOOP_BY_ID:{},
    LOOP_CAT_AUTOPILOT:"autopilot", LOOP_CAT_IMPROVEMENT:"improvement", isScheduleBackedId: id => id.startsWith("sched-"),
    normalizeLoopCategory: (value, fallback) => value || fallback, deriveShortDesc: (_, desc) => desc,
    normalizeProviderValue: p => p, formatScheduleCadence: cadence => cadence, setBothLoopBanners() {},
    apiJson: async () => ({ok:false,status:0}), isWaveBUnavailableStatus: () => true, toast() {}, renderAllLoops() {} };
  const source = between("  function pendingLoopFields(", "  function openLoopEditor(")
    + between("  async function toggleLoop(", "  function toDaemonScheduleCategory(");
  vm.runInNewContext(source, ctx);
  await ctx.toggleLoop(cached.id, true);
  assert.deepEqual([...store.custom[cached.id].pending_fields], ["enabled"]);
  const loop = ctx.findLoopById(cached.id);
  assert.deepEqual([loop.enabled, loop.prompt, loop.cadence, loop.desc], [true, "fresh", "hourly", "updated"]);
  const patch = { name:"cached", prompt:"old", cadence:"daily", provider:"auto", status:"active" };
  const sourcePatch = between("    const pendingFields = new Set(activeEditingLoop", "    loopCompute?.apply(createSchedulePayload, false);");
  vm.runInNewContext(sourcePatch, { activeEditingLoop:loop, ...loop, cadenceRaw:loop.cadence,
    patchSchedulePayload:patch, loopCompute:null });
  assert.deepEqual(patch, {status:"active"});
  ctx.apiJson = async () => ({ok:true, data:{}});
  ctx.loopsNotRunning = () => false;
  ctx.loopsScheduler = null;
  await ctx.toggleLoop(cached.id, true);
  assert.equal(ctx.findLoopById(cached.id).pendingSync, false);
});

test("temporary Run Now never deletes an adopted schedule or a rejected run", async () => {
  const source = between("  function scheduleItemUrl(id)", "  async function deleteOrResetLoopFromEditor()");
  for (const ok of [true, false]) {
    const calls = [], messages = [];
    const ctx = {
      activeEditingLoop:{id:"custom", name:"Report", prompt:"Check status"}, loopEditName:null,
      loopEditCategory:null, loopEditCadence:null, loopEditProvider:null, loopEditPrompt:null,
      loopCompute:null, loopEditRunNowBtn:null, loopEditStatusBanner:null, ScheduleRun,
      LOOP_CAT_IMPROVEMENT:"improvement", LOOP_RUN_NOW_PREFIX:"[run-now] ", LOOP_SINGLE_RUN:1,
      CALIBRATION_LOOP_ID:"calibration", normalizeLoopCategory:()=> "custom", normalizeProviderValue:()=> "auto",
      setStatus: (_, msg) => messages.push(msg), setBothLoopBanners() {}, toast() {},
      isScheduleBackedId: id => id.startsWith("sched-"), extractScheduleIdFromResponse: d => d.id,
      buildDaemonCreateSchedulePayload: () => ({payload:{}}), formatLoopApiError: () => "rejected",
      apiJson: async (url, opts) => {
        calls.push(opts.method);
        if (url === "/v1/schedules") return {ok:true, data:{id:"sched-once"}};
        return {ok, status:ok ? 202 : 429, data:{occurrence_id:"a", queued:true}};
      },
      apiJsonLive: async () => ({ok:true, data:{schedule:{auto_retire:false,
        run_history:[{occurrence_id:"a", status:"succeeded"}]}}})
    };
    await vm.runInNewContext(source + "runLoopNowFromEditor()", ctx);
    assert.deepEqual(calls, ["POST", "POST"]);
    assert.match(messages.at(-1), ok ? /succeeded/ : /Run Now failed/);
  }
});

test("only eligible native rows expose Run now and stop propagation", () => {
  const source = between("  function wireScheduleRow(", "  function openScheduleActionMenu(");
  const calls = [];
  const ctx = { ScheduleRun: globalThis.ScheduleRun, FWX_W4_DEMO: false,
    fwsBtn: (text, cls, click) => ({text, click}), fwsRun: id => calls.push(id) };
  const wire = vm.runInNewContext(source + "wireScheduleRow", ctx);
  for (const [kind, item, allowed] of [
    ["fw", {id: "s", status: "paused"}, true],
    ["fw", {id: "s", status: "completed"}, false],
    ["fw", {id: "s", last_run_status: "queued"}, false],
    ["fw", {id: "s", running: true}, false],
    ["t3", {id: "s", thread_id: "t"}, false],
  ]) {
    const row = fakeNode("row"), right = fakeNode("right");
    wire(row, right, kind, item, "Report");
    const run = right.children.find(b => b.text === "Run now");
    assert.equal(!!run, allowed);
    assert.equal(!!row.dataset.runSchedule, allowed);
    run?.click({ stopPropagation() { calls.push("stop"); } });
  }
  assert.deepEqual(calls, ["stop", "s"]);
});

test("Run now follows the queued occurrence even when a later run succeeds", async () => {
  const statuses = [];
  const receipt = { run_status: "queued", occurrence_id: "one" };
  const diagnostic = {provider: "gemini", exit_code: 41, failure_category: "auth_error", diagnostic: "Sign in again"};
  const read = async () => ({run_history: [
    {occurrence_id: "one", status: "failed", summary: "HTTP 502: cli_failed " + JSON.stringify(diagnostic)},
    {occurrence_id: "two", status: "succeeded"},
  ]});
  await ScheduleRun.track(receipt, read, (status, reason) => statuses.push([status, reason]));
  assert.deepEqual(statuses, [["queued", undefined], ["failed", "gemini · auth_error · exit 41 · Sign in again"]]);
  await assert.rejects(ScheduleRun.track(receipt, async () => ({}), () => {}), /unavailable/);
});

test("fwsStatus checks completed and paused before last run status and shares idle override with action menu", () => {
  const completed = { id: "c1", name: "Once", status: "completed", last_run_status: "succeeded", last_outcome: "ok" };
  const pausedOk = { id: "p1", name: "Paused", status: "paused", last_run_status: "succeeded", last_outcome: "ok" };
  const pausedSkip = { id: "p2", name: "PausedSkip", status: "paused", last_run_status: "skipped" };
  const res = renderSchedules({ items: [completed, pausedOk, pausedSkip] });
  assert.ok(res.rows.includes("COMPLETED"), "completed supersedes succeeded");
  assert.ok(res.rows.includes("PAUSED"), "paused supersedes succeeded/skipped");
  assert.ok(!res.rows.includes("SUCCEEDED"), "succeeded must not override completed or paused");
  assert.ok(!res.rows.includes("SKIPPED"), "skipped must not override paused");

  const src = between("  function fwsEnabled(s) {", "  function fwsIsoFrom") +
    between("  function fwsStatus(s) {", "  async function fwsRun(");
  const fn = vm.runInNewContext(src + "\nfwsDisplayStatus", { ScheduleRun: globalThis.ScheduleRun });
  assert.deepEqual([...fn(completed, false)], ["", "COMPLETED"]);
  assert.deepEqual([...fn(pausedOk, false)], ["", "PAUSED"]);
  assert.deepEqual([...fn({ id: "a1", status: "active", last_run_status: "running" }, true)], ["amber", "NOT RUNNING"]);
  assert.match(
    between("  function openScheduleActionMenu(", "  function renderFws("),
    /fwsDisplayStatus\(item,\s*!canRun\)/,
    "action menu shares idle override via fwsDisplayStatus"
  );
});
