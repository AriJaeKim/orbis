const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const html = fs.readFileSync(require.resolve("../web/index.html"), "utf8");
const functions = html.slice(html.indexOf("function projectMatchKeys("), html.indexOf("function projectQueueCount("));
const ordering = fs.readFileSync(require.resolve("../web/assets/project_orchestrator.js"), "utf8");

function mountPage(counts, bridge = [], manual = [], lead = "t3:lead") {
  const project = { id: "work", name: "Work", threads: manual, mainThreadId: lead, orchestrator_thread_id: lead };
  const ctx = { window: { __fwAllThreads: [{ id: "one", project_id: "work" }], __fwT3Threads: bridge },
    liveQueueData: null, projects: [project], projectCounts: { work: counts } };
  vm.runInNewContext(ordering, ctx);
  vm.runInNewContext(functions, ctx);
  return { ctx, project };
}

function page(...args) {
  const { ctx, project } = mountPage(...args);
  const rows = ctx.projectLiveThreads(project);
  const count = ctx.projectThreadCount(project);
  assert.equal(ctx.projectThreadCount(project, rows.length), count, "list and detail totals agree");
  return { ids: Array.from(rows, t => t.id), count };
}

test("one of three native rows plus a detached T3 lead totals four before and after sync", () => {
  const bridge = [{ id: "t3:lead", detached: true, project_id: "work" }];
  const synced = { threads: 4, daemon_threads: 3, t3_thread_ids: ["t3:lead"] };
  for (const counts of [{ threads: 3, daemon_threads: 3 }, synced]) {
    assert.deepEqual(page(counts, bridge), { ids: ["t3:lead", "one"], count: 4 });
  }
  assert.equal(page(synced).count, 4);
});

test("off-page ownership and new T3 rows form a union with duplicate manual links", () => {
  const counts = { threads: 6, daemon_threads: 3, t3_thread_ids: ["t3:lead", "t3:hidden"] };
  const manual = [{ id: "a", thread_id: "t3:lead" }, { id: "b", thread_id: "t3:lead" },
    { id: "c", thread_id: "one" }, { id: "note" }];
  const bridge = [{ id: "t3:lead", detached: true }, { id: "t3:other", project_id: "other" },
    { id: "t3:new", project_id: "work" }, { id: "t3:new", project_id: "work" }];
  assert.deepEqual(page(counts, bridge, manual), { ids: ["t3:lead", "one", "note", "t3:new"], count: 7 });
});

test("archived or deleted links cannot reappear through a manual link or the lead placeholder", () => {
  const manual = [{ id: "x", thread_id: "t3:lead" }, { id: "old" }, { id: "gone", deleted: true }];
  const counts = { threads: 3, daemon_threads: 3, t3_thread_ids: [], inactive_thread_ids: ["t3:lead", "old"] };
  assert.deepEqual(page(counts, [], manual), { ids: ["one"], count: 3 });
  const prior = { threads: 4, daemon_threads: 3, t3_thread_ids: ["t3:lead"], inactive_thread_ids: ["old"] };
  for (const flag of ["archived", "deleted"]) {
    const bridge = [{ id: "t3:lead", project_id: "work", [flag]: true }];
    assert.deepEqual(page(prior, bridge, manual), { ids: ["one"], count: 3 });
  }
});

test("a manual T3 link remains after the project releases its lead", () => {
  const counts = { threads: 4, daemon_threads: 3, t3_thread_ids: ["t3:lead"] };
  const links = [{ id: "manual", thread_id: "t3:lead" }];
  assert.deepEqual(page(counts, [], links, null), { ids: ["t3:lead", "one"], count: 4 });
});

for (const linked of [false, true]) for (const cached of [false, true]) {
  test("clearing a T3 lead updates both counts, linked=" + linked + ", cached=" + cached, async () => {
    const counts = { threads: 4, daemon_threads: 3, t3_thread_ids: ["t3:lead"] };
    const manual = linked ? [{ id: "link", thread_id: " t3:lead " }] : [];
    const bridge = cached ? [{ id: "t3:lead", project_id: "work", title: "Saved" }] : [];
    const { ctx, project } = mountPage(counts, bridge, manual);
    const list = () => ctx.projectThreadCount(project);
    const detail = () => ctx.projectThreadCount(project, ctx.projectLiveThreads(project).length);
    const rendered = [];
    Object.assign(ctx, {
      activeProjectId: project.id, serialize: job => job(), cacheProjects() {},
      renderOverviewPinned: () => rendered.push(list()), renderDetail: () => rendered.push(detail()),
      requestProject: async (method, id, body) => {
        assert.equal(method, "PATCH");
        assert.equal(id, project.id);
        assert.equal(body.orchestrator_thread_id, null);
        return { project: { mainThreadId: null, orchestrator_thread_id: null, revision: 2 } };
      }
    });
    vm.runInNewContext(html.slice(html.indexOf("function appoint(project, id)"), html.indexOf("window.FW_PROJECTS_API = {")), ctx);
    assert.deepEqual([list(), detail()], [4, 4]);
    await ctx.appoint(project, null);
    if (cached) assert.deepEqual(bridge, [{ id: "t3:lead", title: "Saved" }]);
    assert.deepEqual(Array.from(ctx.projectLiveThreads(project), t => t.id), linked ? ["t3:lead", "one"] : ["one"]);
    const expected = linked ? 4 : 3;
    assert.deepEqual([list(), detail()], [expected, expected]);
    assert.deepEqual(rendered, [expected, expected]);
    assert.equal(ctx.projectCounts.work.threads, expected);
    assert.deepEqual(Array.from(ctx.projectCounts.work.t3_thread_ids), linked ? ["t3:lead"] : []);
  });
}

test("manual IDs use the trimmed target, falling back to the row ID on empty links", () => {
  const manual = [{ id: "m", thread_id: " t3:extra " }, { id: "m2", thread_id: "t3:extra" },
    { id: "one", thread_id: " " }, { id: "t3:old", archived: true }];
  const bridge = [{ id: "t3:extra", project_id: "work" }];
  assert.deepEqual(page(undefined, bridge, manual, null), { ids: ["t3:extra", "one"], count: 2 });
});

test("replacing a lead releases only this project's prior T3 assignment across page rebuilds", async () => {
  const snapshot = [{ id: "lead", project_id: "work" }, { id: "keep", project_id: "work" }];
  const older = [{ id: "lead", project_id: "work" }, { id: "other", project_id: "elsewhere" }];
  const { ctx, project } = mountPage(undefined);
  Object.assign(ctx, {
    t3Snapshot: snapshot, t3Page: older, allThreads: [], renderThreadList() {}, t3Render() {},
    activeProjectId: null, serialize: job => job(), cacheProjects() {}, renderOverviewPinned() {}, renderHub() {},
    requestProject: async () => ({ project: { mainThreadId: "t3:new", orchestrator_thread_id: "t3:new", revision: 2 } })
  });
  vm.runInNewContext(html.slice(html.indexOf("function bridgeRows()"), html.indexOf("async function t3Monitor()")), ctx);
  vm.runInNewContext(html.slice(html.indexOf("window.__fwRefreshAppointment ="), html.indexOf("function t3Row(")), ctx);
  vm.runInNewContext(html.slice(html.indexOf("function appoint(project, id)"), html.indexOf("window.FW_PROJECTS_API = {")), ctx);
  ctx.window.__fwT3Threads = ctx.bridgeRows();
  const reassigned = { id: "t3:lead", project_id: "elsewhere" };
  ctx.window.__fwT3Threads.push(reassigned);
  await ctx.appoint(project, "t3:new");
  assert.equal(reassigned.project_id, "elsewhere");
  assert.equal(snapshot[0].project_id, undefined);
  assert.equal(older[0].project_id, undefined);
  ctx.window.__fwT3Threads = ctx.bridgeRows();
  assert.deepEqual(Array.from(ctx.projectLiveThreads(project), t => t.id), ["t3:new", "one", "t3:keep"]);
  assert.equal(older[1].project_id, "elsewhere");
});

for (const owner of ["work", "elsewhere"]) {
  test("unlink trims the target, preserves a colliding row ID and respects ownership by " + owner, () => {
    const counts = { threads: 5, daemon_threads: 3, t3_thread_ids: ["t3:extra", "t3:keep"] };
    const keep = { id: "t3:extra", thread_id: "t3:keep" };
    const bridge = [{ id: "t3:extra", project_id: owner }];
    const { ctx, project } = mountPage(counts, bridge, [{ id: "link", thread_id: " t3:extra " }, keep], null);
    let click, saves = 0;
    const button = { getAttribute: () => "t3:extra", addEventListener: (_, fn) => { click = fn; } };
    const list = { querySelectorAll: selector => selector === "[data-th-del]" ? [button] : [] };
    Object.assign(ctx, { p: project, esc: String, byId: id => id === "fwProjThreadsList" ? list : null,
      saveProjects() { saves++; }, renderDetail() {} });
    const start = html.indexOf('const thList = byId("fwProjThreadsList")');
    vm.runInNewContext(html.slice(start, html.indexOf("    // Prompter", start)), ctx);
    click();
    assert.equal(saves, 1);
    assert.deepEqual(project.threads, [keep]);
    assert.equal(bridge[0].project_id, owner);
    assert.equal(ctx.projectThreadCount(project), owner === "work" ? 5 : 4);
  });
}
