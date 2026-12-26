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
  const html = require("./support/web_page.cjs").dashboardPage();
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

function prompter() {
  const projects = ["a", "b"].map(id => ({ id, mainThreadId: "t3:" + id, goal: "Goal " + id }));
  const pending = new Map();
  const input = { value: "", addEventListener(type, fn) { this[type] = fn; } };
  const send = { addEventListener(type, fn) { this[type] = fn; } };
  const status = { textContent: "Ready" }, goal = {};
  const document = {
    documentElement: { getAttribute() {} }, querySelectorAll: () => [],
    getElementById: id => ({ fwProjPrompterSendBtn: send, fwProjPrompterInput: input,
      fwProjPrompterStatus: status, fwProjDetGoalInput: goal })[id]
  };
  const window = {
    FW_DEMO: true, __fwPullToRefreshInstalled: true, addEventListener() {}, switchTab() {},
    fwReplySettings: { mountProject() {} },
    fwSubmitProjectPrompt(project, text) {
      const request = Promise.withResolvers();
      pending.set(project.id, { ...request, text });
      return request.promise;
    }
  };
  const localStorage = { getItem: key => key === "fw.projects.v1" ? JSON.stringify(projects) : null };
  vm.runInNewContext(require("./support/web_page.cjs").bundle("projects-overhaul.js"),
    { window, document, localStorage, liveQueueData: null, requestAnimationFrame() {} });
  const open = window.FW_PROJECTS_API.open;
  open("a");
  function type(text) { input.value = text; input.input?.(); }
  return { open, type, send, input, status, goal, pending };
}

test("Project Prompter only clears the unchanged input for the submitted project", async () => {
  for (const change of ["none", "edit", "switch", "return"]) {
    const { open, type, send, input, pending } = prompter();
    type("first");
    const sent = send.click();
    if (change === "switch" || change === "return") open("b");
    if (change === "return") open("a");
    if (change !== "none") type("second");
    pending.get("a").resolve({ ok: true, accepted: true });
    await sent;
    assert.equal(input.value, change === "none" ? "" : "second", change);
    assert.equal(send.disabled, false);
  }
});

test("switching projects isolates prompts, in-flight sends, statuses and unsaved goal edits", async () => {
  const { open, type, send, input, status, goal, pending } = prompter();
  type("Ask A");
  const first = send.click();
  assert.equal(send.disabled, true);
  open("b");
  assert.equal(input.value, "");
  assert.equal(status.textContent, "Ready");
  assert.equal(send.disabled, false);
  type("Ask B");
  open("a");
  assert.equal(input.value, "Ask A");
  assert.equal(send.disabled, true);
  open("b");
  assert.equal(input.value, "Ask B");
  const second = send.click();
  assert.equal(pending.get("b").text, "Ask B");
  goal.value = "Unsaved goal B";
  type("Next draft B");
  pending.get("a").resolve({ accepted: true });
  await first;
  assert.equal(goal.value, "Unsaved goal B");
  assert.equal(input.value, "Next draft B");
  assert.equal(send.disabled, true);
  assert.match(status.textContent, /Running/);
  pending.get("b").reject(new Error("Offline"));
  await second;
  assert.equal(goal.value, "Unsaved goal B");
  assert.equal(input.value, "Next draft B");
  assert.equal(send.disabled, false);
  assert.equal(status.textContent, "Offline");
  open("a");
  assert.equal(input.value, "");
  assert.equal(status.textContent, "Sent to T3");
  open("b");
  assert.equal(input.value, "Next draft B");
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
