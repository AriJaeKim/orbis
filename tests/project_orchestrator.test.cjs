const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const source = fs.readFileSync(require.resolve("../web/assets/project_orchestrator.js"), "utf8");

function element() {
  return {
    children: [],
    replaceChildren() { this.children = []; },
    append(...items) { this.children.push(...items); },
  };
}

test("project preview reads the saved conversation and ignores a late previous project", async () => {
  const window = { V1_ROUTES: { getThreads: "/v1/threads" } };
  const requests = new Map();
  vm.runInNewContext(source, { window, document: { createElement: element },
    fetch: url => new Promise(resolve => requests.set(url, resolve)) });
  const log = element();
  const first = window.fwProjectOrchestrator.preview(log, "proj_one");
  const second = window.fwProjectOrchestrator.preview(log, "proj_two");
  function finish(id) {
    requests.get("/v1/threads/" + id)({ ok: true, json: async () => ({ thread: {
      id, messages: [{ role: "user", content: "Hello" }, { role: "assistant", content: id }],
    } }) });
  }
  finish("proj_two");
  await second;
  finish("proj_one");
  await first;
  assert.deepEqual(log.children.map(row => row.children[1].textContent), ["Hello", "proj_two"]);
  assert.equal(log.children[1].children[0].textContent, "Orchestrator");
});

test("both sources lead the project once and clearing restores ordinary order", () => {
  const window = {};
  vm.runInNewContext(source, { window });
  const project = { id: "p", name: "Demo", threads: [{ id: "native" }] };
  const rows = [{ id: "native", title: "Chat" }, { id: "t3:mcp:1", project_id: "p", title: "Local", detached: true }];
  for (const id of ["native", "t3:mcp:1", null]) {
    project.orchestrator_thread_id = id;
    const result = window.fwProjectOrchestrator.ordered(project, rows);
    assert.equal(result.length, 2);
    assert.equal(result[0].id, id || "native");
    assert.equal(result.filter(t => t.role === "Project Orchestrator").length, id ? 1 : 0);
    if (id === "t3:mcp:1") assert.equal(result[0].status, "detached");
  }
});

test("project detail combines live, manual, ad-hoc and T3 rows without making automatic links removable", () => {
  const html = fs.readFileSync(require.resolve("../web/index.html"), "utf8");
  const project = { id: "demo", name: "Demo", mainThreadId: "t3:lead",
    threads: [{ id: "local-link", thread_id: "manual", role: "Worker" }] };
  const window = {
    __fwAllThreads: [{ id: "manual", title: "Manual" }, { id: "auto", title: "Updated" }],
    __fwAllAdhocThreads: [{ id: "adhoc", project_id: "demo" }],
    __fwT3Threads: [{ id: "t3:lead", detached: true }, { id: "t3:extra", project_id: "demo" },
      { id: "t3:archived", project_id: "demo", archived: true }, { id: "t3:other", project_id: "other" }]
  };
  const ctx = { window, projects: [project], projectCounts: { demo: { threads: 8 } },
    liveQueueData: { threads: [{ id: "auto", repo: "demo" }] } };
  vm.runInNewContext(source, ctx);
  vm.runInNewContext(html.slice(html.indexOf("function projectMatchKeys("), html.indexOf("function projectQueueCount(")), ctx);
  const rows = ctx.projectLiveThreads(project);
  assert.deepEqual(Array.from(rows, t => t.id), ["t3:lead", "manual", "auto", "adhoc", "t3:extra"]);
  assert.equal(rows[0].role, "Project Orchestrator");
  assert.equal(rows[0].status, "detached");
  assert.equal(rows[1].role, "Worker");
  assert.ok(!rows[1].autoMatched);
  assert.equal(rows[2].title, "Updated");
  assert.ok(rows.slice(2).every(t => t.autoMatched));
  assert.equal(ctx.projectThreadCount(project), 8);
  ctx.projectCounts = {};
  assert.equal(ctx.projectThreadCount(project), rows.length);
  assert.equal(project.threads[0].id, "local-link");
});

test("Project Prompter only clears the unchanged input for the submitted project", async () => {
  const html = fs.readFileSync(require.resolve("../web/index.html"), "utf8");
  const start = html.indexOf('const sendBtn = byId("fwProjPrompterSendBtn")');
  const code = html.slice(start, html.indexOf('// Re-wire "Levers"', start));
  for (const change of ["none", "edit", "switch", "return"]) {
    let click, accept;
    const input = { value: "first" }, status = {};
    const send = { addEventListener: (_, fn) => { click = fn; } };
    const ctx = { projects: [{ id: "a", mainThreadId: "t3:lead" }], activeProjectId: "a",
      byId: id => ({ fwProjPrompterSendBtn: send, fwProjPrompterInput: input, fwProjPrompterStatus: status })[id],
      window: { fwSubmitProjectPrompt: () => new Promise(resolve => { accept = resolve; }) },
      renderDetail() {} };
    vm.runInNewContext(code, ctx);
    const pending = click();
    if (change === "return" || change === "switch") ctx.activeProjectId = "b";
    if (change !== "none") input.value = "second";
    if (change === "return") ctx.activeProjectId = "a";
    accept({ ok: true, accepted: true });
    await pending;
    assert.equal(input.value, change === "none" ? "" : "second", change);
    assert.equal(send.disabled, false);
  }
});

test("appointed T3 preview and send use the literal bridge id", async () => {
  const window = { V1_ROUTES: { getIntegrationsT3: "/v1/integrations/t3" } };
  const calls = [];
  vm.runInNewContext(source, { window, document: { createElement: element }, fetch: async (url, init) => {
    calls.push([url, init.body]);
    return { ok: true, json: async () => init.body ? { accepted: true } :
      { id: "mcp:1", detached: true, messages: [{ role: "assistant", content: "Saved" }] } };
  }});
  const log = element();
  await window.fwProjectOrchestrator.preview(log, "t3:mcp:1");
  assert.equal(log.children[0].children[1].textContent, "Saved");
  await assert.rejects(window.fwProjectOrchestrator.send("t3:mcp:1", "Hi", [{ name: "local.png" }]), /uploaded files/);
  assert.equal((await window.fwProjectOrchestrator.send("t3:mcp:1", "Hi")).accepted, true);
  assert.deepEqual(calls, [["/v1/integrations/t3/threads/mcp%3A1", undefined],
    ["/v1/integrations/t3/threads/mcp%3A1/send", '{"message":"Hi"}']]);
});
