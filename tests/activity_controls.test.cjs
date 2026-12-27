const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();
function section(from, to) {
  const i = html.indexOf(from), j = html.indexOf(to, i);
  assert.ok(i >= 0 && j > i, from);
  return html.slice(i, j);
}
const sheet = section("function provMatchesKey(", "function findProviderCard(");
const projectRequest = section("async function requestProject(", "function serialize(job)");
const projects = section("async listLive()", "list: () => projects.slice()");
function element(tag) {
  return {
    tag, children: [], style: {}, value: "",
    append(...nodes) { this.children.push(...nodes); },
    appendChild(node) { this.append(node); },
    replaceChildren(...nodes) { this.children = nodes; },
    setAttribute(key, value) { this[key] = value; },
    addEventListener(name, fn) { this[name] = fn; },
    all() { return [this, ...this.children.flatMap(n => n.all())]; }
  };
}
async function open(routes) {
  const puBody = element("div"), calls = [];
  const window = { async fwSubmitProjectPrompt(p, text) { calls.push([p, text]); return { ok: true }; } };
  const ctx = vm.createContext({ window, puBody, puTitle: {}, puLed: {}, document: { createElement: element },
    puDlg: { open: true, close() { this.open = false; } },
    fetch: async (url, init) => ({ ok: init.method === "GET" && !!routes[url], json: async () => routes[url] }),
    fwPanelRead: async url => { if (!routes[url]) throw Error(url); return { data: routes[url] }; },
    renderSubNode(node, depth, openThread) { const row = element("thread"); row.click = () => openThread(node.thread_id); return row; },
    openInspectorOverOrch(id) { calls.push(id); }
  });
  vm.runInContext(section("const LEGACY_SAMPLE_PROJECT_NAMES", "function loadProjects()") +
    section("function classifySubStatus(", "function subStatusLabel(") +
    projectRequest + "window.FW_PROJECTS_API = {" + projects + "};" + sheet, ctx);
  await ctx.openProviderUsageSheet("codex", "Codex");
  return { nodes: puBody.all(), calls, ctx };
}

test("Activity & Controls only uses canonical endpoints and the project composer", () => {
  assert.doesNotMatch(sheet + projects, /Sample Web App|API Service|KNOWN_PROJECTS|\/api\/|https?:|localhost|demo|requestSubmit/i);
  assert.match(sheet, /window\.fwColabSettings\.patch\(/);
  assert.match(html, /window\.fwColabSettings = \{\s*path: "\/v1\/colab\/settings"/);
  for (const path of ["threads", "projects", "toggles", "prompt"])
    assert.ok((sheet + projectRequest).includes("/v1/" + path));
});

test("the live project ID and provider reach the composer, and activity opens its real thread", async () => {
  const { nodes, calls, ctx } = await open({
    "/v1/projects": { projects: [
      { id: "proj-sample-web", name: "Sample Web App", mainThreadId: "sample" },
      { id: "old", name: "Archived", archived: true, mainThreadId: "archived" },
      { id: "app", name: "My project", mainThreadId: "live" }
    ] },
    "/v1/threads?limit=40": { threads: [{ id: "live", provider: "codex", state: "working" }] },
    "/v1/toggles": { provider_pacing: { codex: { always_active: true } } }
  });
  assert.deepEqual(nodes.filter(n => n.tag === "option").map(n => n.value), ["app"]);
  assert.equal(nodes.find(n => n.role === "switch")["aria-checked"], "true");
  nodes.find(n => n.tag === "input").value = "Check tests";
  await nodes.find(n => n.textContent?.startsWith("Start Work")).click();
  assert.equal(calls[0][0].mainThreadId, "live");
  assert.equal(calls[0][0].target.provider, "codex");
  assert.equal(calls[0][1], "Check tests");
  assert.equal(ctx.puDlg.open, false);
  nodes.find(n => n.tag === "thread").click();
  assert.equal(calls[1], "live");
});

test("failed reads show unavailable states without a fallback launch or an enabled switch", async () => {
  const { nodes } = await open({});
  assert.ok(nodes.some(n => n.textContent === "Projects unavailable."));
  assert.ok(nodes.some(n => n.textContent === "Activity unavailable"));
  assert.equal(nodes.find(n => n.role === "switch").disabled, true);
  assert.ok(!nodes.some(n => n.textContent?.startsWith("Start Work")));
});

test("cards without a pacing menu still identify the provider", () => {
  const ctx = vm.createContext({});
  vm.runInContext(section("function extractProviderFromCard(", "// Long-press (or ContextMenu"), ctx);
  assert.match(html, /card.setAttribute\("data-provider-card", p.id\)/);
  for (const attr of ["data-provider-card", "data-overview-provider"]) {
    const card = { getAttribute: name => name === attr ? "codex" : null, querySelector: () => null };
    assert.equal(ctx.extractProviderFromCard(card).pid, "codex");
  }
});

test("inspector uses generated routes and supports the native thread detail fallback", async () => {
  const calls = [];
  const ctx = vm.createContext({
    AbortSignal, fetch: async url => {
      calls.push(url);
      return { ok: calls.length > 1, json: async () => ({ id: "a:b", messages: [{ text: "saved" }] }) };
    }
  });
  ctx.V1_ROUTES = (await import("../web/assets/generated/v1-routes.js")).V1_ROUTES;
  vm.runInContext(
    section("async function fwReadThread(", "const fwPanelReads").replace(/const \{ V1_ROUTES \} = await import\(.*\);/, "") +
    section("async function readActivityThread(", "async function openThreadInFullChatById("), ctx);
  const thread = await ctx.readActivityThread("a:b");
  assert.deepEqual(calls, ["/v1/thread-output?id=a%3Ab", "/v1/threads/a%3Ab"]);
  assert.equal(thread.messages[0].content, "saved");
});

test("Start Work sends only the selected project context to /v1/prompt", async () => {
  const { nodes, ctx } = await open({
    "/v1/projects": { projects: [{ id: "app", name: "App", mainThreadId: "selected" }] }
  });
  const requests = [];
  const draft = ["private.txt"];
  Object.assign(ctx, {
    AbortController, state: { attachments: draft }, apiProfiles: new Map(), instanceIds: new Map(),
    $: () => ({ ...element("div"), classList: { add() {}, remove() {} } }),
    getAskClarify: () => false, getDelegationSummary: () => "", showToast() {},
    openPromptConsoleForSubmission() {}, activePromptAbort: null,
    fetch: async (url, init) => {
      requests.push([url, JSON.parse(init.body)]);
      return { ok: true, json: async () => ({ ok: true, reply: "OK" }) };
    }
  });
  ctx.window.__fwActiveChatThreadId = "unrelated";
  ctx.window.fwReplySettings = { notify() {} };
  ctx.document.documentElement = { getAttribute: () => null };
  ctx.document.querySelectorAll = () => [
    { dataset: { kind: "assistant", rawMessage: "private history" }, querySelector: () => null }
  ];
  vm.runInContext(section("window.fwSubmitProjectPrompt =", "const onboardingDraft ="), ctx);
  nodes.find(n => n.tag === "select").value = "app";
  nodes.find(n => n.tag === "input").value = "Run tests";
  await nodes.find(n => n.textContent?.startsWith("Start Work")).click();
  assert.equal(requests.length, 1);
  const [[url, body]] = requests;
  assert.equal(url, "/v1/prompt");
  assert.equal(body.project, "app");
  assert.equal(body.thread_id, "selected");
  assert.equal(body.provider, "codex");
  assert.equal(body.prompt, "Run tests");
  assert.deepEqual(body.attachments, []);
  assert.deepEqual(body.history, []);
  assert.deepEqual(draft, ["private.txt"]);
  assert.equal(ctx.puDlg.open, false);
});
