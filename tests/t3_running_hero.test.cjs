const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");

function element() {
  return {
    style: {}, dataset: {}, children: [], setAttribute() {}, querySelector() { return null; },
    replaceChildren() { this.children = []; },
    append(...nodes) { this.children.push(...nodes); },
    appendChild(node) { this.append(node); },
    addEventListener(type, handler) { this[type] = handler; }
  };
}

function setup(saved = null) {
  const ctx = vm.createContext({
    document: { getElementById: element, createElement: element },
    localStorage: { getItem: key => ["fw.t3Running.v1", "fw.t3Console.v1"].includes(key) ? saved : null },
    window: {}, allSchedules: [], allDelegates: [], streamEl: element(),
    activeFilter: "", activeThreadId: "", isDockedOrch: false,
    updateFloatingPill() { ctx.renderMainConsoleLiveFeed(); }, isRunningStatus: status => status === "running",
    collectRunningItems: () => [{ thread_id: "existing" }],
    loadThread: (tid, replies, thread) => { ctx.opened = { tid, replies, thread }; }
  });
  function run(start, end) {
    const i = html.indexOf(start);
    const j = html.indexOf(end, i);
    assert.ok(i >= 0 && j > i);
    vm.runInContext(html.slice(i, j), ctx);
  }
  run("function delegatePreview(", "function subsCardPreview");
  run("function parseScheduledTimestampMs(", "function firstScheduledTimestampMs(");
  run("let t3Snapshot = [];", "let t3Pending;");
  run("function collectOrchestratorOutputItems()", 'window.addEventListener("fw:orch-prompt-finished"');
  return ctx;
}

test("Running and console output default on, and saved choices win", () => {
  for (const saved of [null, "0", "1"]) {
    const ctx = setup(saved);
    assert.equal(vm.runInContext("t3Running.checked", ctx), saved !== "0");
    assert.equal(vm.runInContext("t3Console.checked", ctx), saved !== "0");
  }
});

test("T3 refresh renders unique running threads and opens the tapped thread", () => {
  const ctx = setup();
  const thread = { id: "one", title: "Build", model: "model", preview: "Starting", openRun: true };
  ctx.threads = [thread, thread, { id: "existing", openRun: true }, { id: "idle", status: "idle" },
    { id: "two", status: "running" }];
  vm.runInContext("t3Snapshot = threads; refreshT3Views()", ctx);
  const [header, existing, first, second] = ctx.streamEl.children[0].children;
  assert.equal(header.textContent, "Running now (3)");
  assert.equal(first.children[1].textContent, "Build");
  assert.match(first.children[2].textContent, /model.*T3/);
  assert.match(first.children[3].textContent, /Starting/);
  assert.match(second.children[3].textContent, /running/);
  existing.click();
  assert.equal(ctx.opened.tid, "t3:existing");
  first.click();
  assert.deepEqual(ctx.opened, { tid: "t3:one", replies: null, thread });
});

test("delegate previews unwrap string results before truncation and preserve other text", () => {
  const ctx = setup();
  for (const field of ["summary", "text", "result"]) {
    ctx.allDelegates = [{ id: "d", [field]: JSON.stringify({ telemetry: "x".repeat(300), result: " Done " }) }];
    assert.equal(ctx.collectOrchestratorOutputItems()[0].text, "Done");
  }
  for (const summary of ["plain", "{partial", '{"result":" "}', '{"result":42}', "{}"]) {
    ctx.allDelegates = [{ id: "d", summary }];
    assert.equal(ctx.collectOrchestratorOutputItems()[0].text, summary);
  }
});

test("a T3 child already listed as a delegate contributes one navigable live run", () => {
  const ctx = setup();
  ctx.collectRunningItems = () => [{ thread_id: "t3:child", title: "Child" }];
  ctx.threads = [{ id: "child", openRun: true }, { id: "child", openRun: true }];
  vm.runInContext("t3Snapshot = threads; refreshT3Views()", ctx);
  assert.equal(ctx.collectLiveRuns().runningItems.length, 1);
  const [header, child] = ctx.streamEl.children[0].children;
  assert.equal(header.textContent, "Running now (1)");
  child.click();
  assert.equal(ctx.opened.tid, "t3:child");
});
