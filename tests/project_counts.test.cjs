const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const html = fs.readFileSync(require.resolve("../web/index.html"), "utf8");
const functions = html.slice(html.indexOf("function projectMatchKeys("), html.indexOf("function projectQueueCount("));
const ordering = fs.readFileSync(require.resolve("../web/assets/project_orchestrator.js"), "utf8");

function page(counts, bridge = [], manual = [], lead = "t3:lead") {
  const project = { id: "work", name: "Work", threads: manual, mainThreadId: lead, orchestrator_thread_id: lead };
  const ctx = { window: { __fwAllThreads: [{ id: "one", project_id: "work" }], __fwT3Threads: bridge },
    liveQueueData: null, projects: [project], projectCounts: { work: counts } };
  vm.runInNewContext(ordering, ctx);
  vm.runInNewContext(functions, ctx);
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

test("manual IDs use the trimmed target, falling back to the row ID on empty links", () => {
  const manual = [{ id: "m", thread_id: " t3:extra " }, { id: "m2", thread_id: "t3:extra" },
    { id: "one", thread_id: " " }, { id: "t3:old", archived: true }];
  const bridge = [{ id: "t3:extra", project_id: "work" }];
  assert.deepEqual(page(undefined, bridge, manual, null), { ids: ["t3:extra", "one"], count: 2 });
});
