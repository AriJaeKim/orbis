// Regression coverage for the Web UI Ad-Hoc inbox: /api/adhoc records must survive /api/threads
// polls, track live status, open as threads, and surface backend errors instead of hiding them.
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  assert.equal(html.indexOf(start, i + 1), -1, "unique anchor: " + start);
  return html.slice(i, j);
}
const noop = () => {};
const cards = section("const RAG_TRACE_UI =", "window.fwCreateRagTraceCard = fwCreateRagTraceCard;")
  + "window.fwCreateRagTraceCard = fwCreateRagTraceCard;\n"
  + section("function fmtTraceDuration(ms)", "function syncOrchWorkingBubble(")
  + section("function entryTrace(meta)", "function setStatus(label, tone, model")
  + "window.__fwOrchAddEntry = addEntry;\n";
const adhocCore = section("const pendingAdhocIds = new Set();", "function saveMainConsoleSnapshot()");
const adhocView = section("const adhocViewKey = (a) =>", "async function loadThread(");
const adhocLoad = section('if (String(tid).startsWith("adhoc_")) {', 'if (String(tid).startsWith("t3del_")');
const workers = section("function isOpenWorker(item)", "if (sbMainTabs) {");
const pollMerge = "allThreads = withMainConsole(mergeAdhocThreads(localUnsynced.concat(items), allThreads));";

function el(tag) {
  const node = {
    tag, dataset: {}, children: [], attrs: {}, style: {}, textContent: "", scrollTop: 0, scrollHeight: 0,
    classList: { toggle: noop, contains: () => false },
    _html: "",
    get innerHTML() { return this._html; },
    set innerHTML(v) { this._html = v; this.children = []; },
    prepend(...kids) { this.children.unshift(...kids); },
    setAttribute(k, v) { this.attrs[k] = v; },
    get firstElementChild() { return this.children[0]; },
    append(...kids) { for (const kid of kids) { kid.parentNode = this; this.children.push(kid); } },
    querySelector(selector) {
      return this.children.find(k => k.className?.split(" ").includes(selector.slice(1)))
        || this.children.map(k => k.querySelector(selector)).find(Boolean);
    },
    appendChild(kid) { this.children.push(kid); return kid; },
    replaceChildren(...kids) { this.children = []; this.append(...kids); },
    querySelectorAll: () => [],
    addEventListener(type, fn) { this["on" + type] = fn; }
  };
  return node;
}
const text = (node) => [node.textContent, ...node.children.map(text)].join(" ");

function setup({ responses = {}, adhoc } = {}) {
  const calls = [], toasts = [], renders = [];
  const detail = el("div"), list = el("div"), badge = el("span");
  const buttons = {};
  const window = { showToast: (m) => toasts.push(m) };
  if (adhoc) window.__fwAllAdhocThreads = adhoc;
  const ctx = vm.createContext({
    AbortSignal, fwApplyRouteToTelemetryLines: lines => lines, fwResolvedRouteLabel: noop,
    window, console, Date, Set, Map, Promise, Error, JSON, encodeURIComponent,
    document: {
      addEventListener: noop, createElement: el,
      getElementById: (id) => detail.innerHTML.includes('id="' + id + '"') ? (buttons[id] ||= el("button")) : null
    },
    fwPanelReadsInvalidate: noop,
    allThreads: [], streamEl: el("div"), orchStream: null, isDockedOrch: false,
    titleEl: el("h2"), orchTitleEl: null, srcTagEl: el("span"), activeThreadId: null,
    sbWorkersList: list, sbWorkerDetail: detail, sbWorkersBadge: badge,
    activeWorkerFilter: "all", selectedWorkerKey: null, adhocLoadError: "",
    withMainConsole: (rows) => rows, isMainConsoleThread: (t) => t && t.id === "main-console",
    renderThreadList: noop, renderSideChatsBar: noop, renderChatPoll: () => renders.push("poll"),
    loadThread: (id) => calls.push("load " + id), setDrawerOpen: noop, openInspector: noop,
    esc: (s) => String(s).replace(/[&<>"]/g, (c) => "&#" + c.charCodeAt(0) + ";"),
    normStatus: (t) => String((t && t.status) || "").toLowerCase(),
    isRunningStatus: (s) => s === "running", isCompletedStatus: (s) => s === "completed",
    classifySubStatus: (it) => it.status === "running" ? { bucket: "in_progress", tone: "warn" } : { bucket: "done", tone: "ok" },
    collectSubagentEntries: () => [],
    fetch: async (url, init = {}) => {
      const method = init.method || "GET";
      calls.push(method + " " + url);
      const r = responses[method + " " + url];
      if (r instanceof Error) throw r;
      if (!r) throw new Error("unexpected " + method + " " + url);
      const res = typeof r === "function" ? await r() : r;
      return { ok: res.status < 400, status: res.status, json: async () => res.body };
    }
  });
  vm.runInContext(cards + adhocCore + adhocView + workers
    + "\nasync function loadAdhoc(tid, tsDirect) {\n" + adhocLoad + "}\n"
    + "function pollActive(items) { const localUnsynced = []; " + pollMerge + " return allThreads; }\n", ctx);
  return { ctx, window, calls, toasts, renders, detail, list, buttons, run: (src) => vm.runInContext(src, ctx) };
}

const T0 = Date.UTC(2026, 11, 13, 12, 0, 0);
const rec = (id, status, extra = {}) => ({ id, status, provider: "claude", model: "opus", prompt_preview: "check " + id,
  created_at_ms: T0, updated_at_ms: T0 + 1000, ...extra });
const ok = (body) => ({ status: 200, body });
const ids = (rows) => rows.map((t) => t.id).join(",");
const defer = () => { let resolve; const p = new Promise((r) => { resolve = r; }); return { p, resolve }; };
const strip = section("const adhocEpoch = ", "const allSubs = [];");

test("every inline <script> in web/index.html parses", () => {
  const re = /<script\b([^>]*)>([\s\S]*?)<\/script>/gi;
  let m, count = 0;
  while ((m = re.exec(html))) {
    const attrs = m[1];
    if (/\bsrc=/.test(attrs) || (/\btype=/.test(attrs) && !/type=["'](text|application)\/javascript["']/.test(attrs))) continue;
    assert.doesNotThrow(() => new vm.Script(m[2], { filename: "index.html#script" + count }), "script " + count);
    count++;
  }
  assert.ok(count > 10, "found inline scripts: " + count);
});

test("a created Ad-Hoc thread survives /api/threads polls until /api/adhoc lists it, then tracks its status", () => {
  const { ctx, window, run } = setup({ adhoc: [] });
  const entry = run('registerAdhocThread({ id: "adhoc_1", status: "running", prompt_preview: "inbox", created_at_ms: ' + T0 + " })");
  assert.equal(entry.thread_id, "adhoc_1");
  assert.equal(entry.updated_at, new Date(T0).toISOString());
  const server = [{ id: "t1", thread_id: "t1", updated_at: new Date(T0 - 5000).toISOString() }];
  assert.equal(ids(ctx.pollActive(server)), "adhoc_1,t1", "pending entry kept across poll");

  run("syncAdhocThreads(" + JSON.stringify([rec("adhoc_1", "completed", { reply: "done", updated_at_ms: T0 + 9000 })]) + ")");
  const row = ctx.pollActive(server).find((t) => t.id === "adhoc_1");
  assert.equal(row.status, "completed", "sidebar row reflects live status");
  assert.equal(row.updated_at, new Date(T0 + 9000).toISOString());
  assert.equal(window.__fwAllThreads.length, 2);

  run("syncAdhocThreads([])");
  assert.equal(ids(ctx.pollActive(server)), "t1", "dismissed record drops out");
});

test("before /api/adhoc has ever loaded, existing ad-hoc rows are not discarded", () => {
  const { ctx, run } = setup();
  run('registerAdhocThread({ id: "adhoc_2", status: "running", created_at_ms: ' + T0 + " })");
  assert.equal(ids(ctx.pollActive([])), "adhoc_2");
});

test("first turn shares the card footer and hydrates the prompt trace without replacing follow-ups", async () => {
  const trace = defer(), prompt_id = "p/1";
  const { ctx, calls } = setup({ responses: { "GET /api/prompt/trace?id=p%2F1": () => trace.p } });
  const thread = rec("adhoc_a", "completed", { prompt_id, reply: "result", finished_at_ms: T0 + 60000 });
  ctx.activeThreadId = thread.id;
  const view = ctx.streamEl;
  ctx.renderAdhocThread(view, thread);
  const [user, answer] = view.children;
  const time = ms => new Date(ms).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  for (const [row, ms] of [[user, T0], [answer, thread.finished_at_ms]]) {
    assert.equal(row.className, "orch-entry");
    const foot = row.querySelector(".fw-md-foot");
    assert.equal(foot.querySelector(".fw-md-copy").textContent, "Copy");
    assert.equal(foot.children[1].textContent, time(ms));
  }
  assert.equal(answer.querySelector(".tag").textContent, "claude · opus");
  const next = el("article");
  view.append(next);
  ctx.renderAdhocThread(view, thread);
  assert.deepEqual(calls, ["GET /api/prompt/trace?id=p%2F1"]);
  trace.resolve(ok({ found: true, prompt_id, rag_trace: { engine: "local", status: "ok", hits: 2 },
    events: [{ kind: "tool", title: "Read files" }] }));
  await new Promise(setImmediate);
  assert.equal(view.children[1], answer);
  assert.equal(view.children[2], next);
  assert.match(text(answer), /RAG Trace.*local.*Execution trace & tasks.*Read files.*result.*Copy/s);
  ctx.renderAdhocThread(view, { ...thread, updated_at_ms: T0 + 70000, rag: { engine: "saved" }, events: [{ title: "Saved step" }] });
  assert.match(text(view.children[1]), /Saved step/);
  assert.equal(view.children[2], next);
});

test("late trace never hydrates a switched thread or its detached card", async () => {
  const trace = defer();
  const { ctx } = setup({ responses: { "GET /api/prompt/trace?id=old": () => trace.p } });
  const view = ctx.streamEl;
  ctx.activeThreadId = "adhoc_a";
  ctx.renderAdhocThread(view, rec("adhoc_a", "completed", { prompt_id: "old" }));
  const old = view.children[1];
  ctx.activeThreadId = "adhoc_b";
  ctx.renderAdhocThread(view, rec("adhoc_b", "completed", { reply: "new reply" }));
  trace.resolve(ok({ found: true, prompt_id: "old", events: [{ title: "private step" }] }));
  await new Promise(setImmediate);
  assert.match(text(view), /new reply/);
  assert.doesNotMatch(text(view) + text(old), /private step|Execution trace/);
});

test("failed records show their real error in the sidebar snippet and thread view", async () => {
  const failed = rec("adhoc_3", "failed", { error: "interrupted: worker no longer running (daemon restarted)" });
  const { ctx } = setup({ responses: { "GET /api/adhoc/adhoc_3": ok({ ok: true, thread: failed }) } });
  assert.match(ctx.adhocThreadEntry(failed).snippet, /^interrupted/);
  ctx.activeThreadId = "adhoc_3";
  const view = el("div");
  await ctx.loadAdhoc("adhoc_3", view);
  assert.match(text(view), /Ad-Hoc thread failed: interrupted/);
  assert.equal(view.children[1].dataset.streaming, "false");
});

test("opening an Ad-Hoc thread renders it, and a backend error is shown instead of falling through", async () => {
  const { ctx, calls } = setup({ responses: {
    "GET /api/adhoc/adhoc_4": ok({ ok: true, thread: rec("adhoc_4", "running") }),
    "GET /api/adhoc/adhoc_5": { status: 404, body: { schema_version: 1, error: { code: "not_found" } } },
    "GET /api/adhoc/adhoc_6": new Error("Failed to fetch")
  } });
  const view = el("div");
  ctx.activeThreadId = "adhoc_4";
  await ctx.loadAdhoc("adhoc_4", view);
  assert.match(text(view), /check adhoc_4[\s\S]*Running…/);
  assert.equal(view.children[1].dataset.streaming, "true");
  assert.equal(ctx.titleEl.textContent, "Ad-Hoc: check adhoc_4");

  for (const [tid, msg] of [["adhoc_5", "not_found"], ["adhoc_6", "Failed to fetch"]]) {
    ctx.activeThreadId = tid;
    await ctx.loadAdhoc(tid, view);
    assert.equal(view.children.length, 1);
    assert.equal(view.children[0].attrs.role, "alert");
    assert.equal(view.children[0].textContent, "Ad-Hoc thread unavailable: " + msg);
  }
  assert.ok(!calls.some((c) => c.includes("/v1/threads/")), "never falls back to /v1/threads");
});

test("a status change in the polled list re-renders the open Ad-Hoc thread", () => {
  const { ctx, run } = setup({ adhoc: [] });
  ctx.activeThreadId = "adhoc_7";
  run("syncAdhocThreads(" + JSON.stringify([rec("adhoc_7", "running")]) + ")");
  assert.match(text(ctx.streamEl), /Running…/);
  run("syncAdhocThreads(" + JSON.stringify([rec("adhoc_7", "completed", { reply: "all good", updated_at_ms: T0 + 5000 })]) + ")");
  assert.match(text(ctx.streamEl), /all good/);
  assert.equal(ctx.streamEl.dataset.adhocKey, "adhoc_7|completed|" + (T0 + 5000));
});

test("Workers tab loads /api/adhoc, offers Open Thread, and shows load errors", async () => {
  let fail = false;
  const env = setup({ responses: {
    "GET /api/adhoc": () => fail
      ? { status: 503, body: { schema_version: 1, error: { code: "adhoc_unavailable", message: "store unreadable" } } }
      : ok({ ok: true, threads: [rec("adhoc_8", "completed", { reply: "r" })] })
  } });
  const { ctx, list, detail, buttons, calls, renders, window } = env;
  await env.run("fetchAdhocWorkers()");
  assert.equal(window.__fwAllAdhocThreads.length, 1);
  assert.ok(renders.length > 0, "sidebar re-rendered");
  assert.match(list.innerHTML, /data-worker-key="adhoc:adhoc_8"/);
  env.run('selectedWorkerKey = "adhoc:adhoc_8"; renderWorkersTab();');
  assert.match(detail.innerHTML, /fwSbWdOpenThreadBtn/);
  assert.match(detail.innerHTML, new RegExp(new Date(T0 + 1000).toISOString().replace(/\./g, "\\.")));
  buttons.fwSbWdOpenThreadBtn.onclick();
  assert.ok(calls.includes("load adhoc_8"));

  fail = true;
  await env.run("fetchAdhocWorkers()");
  assert.equal(list.children[0].attrs.role, "alert");
  assert.equal(list.children[0].textContent, "Ad-Hoc threads unavailable: store unreadable");
  assert.match(list.innerHTML, /adhoc:adhoc_8/, "last real data stays, labelled by the error");
  env.run("window.__fwAllAdhocThreads = []; renderWorkersTab();");
  assert.equal(list.innerHTML, "", "empty list shows only the error node");
  assert.equal(list.children[0].attrs.role, "alert");
  assert.equal(ctx.adhocLoadError, "Ad-Hoc threads unavailable: store unreadable");
});

test("a failed Dismiss is surfaced, a successful one refreshes the list", async () => {
  let deleted = false;
  const env = setup({ responses: {
    "DELETE /api/adhoc/adhoc_9": () => deleted
      ? ok({ ok: true, deleted: true })
      : { status: 409, body: { schema_version: 1, error: { code: "adhoc_still_running" } } },
    "GET /api/adhoc": () => ok({ ok: true, threads: deleted ? [] : [rec("adhoc_9", "completed")] })
  }, adhoc: [rec("adhoc_9", "completed")] });
  env.run('selectedWorkerKey = "adhoc:adhoc_9"; renderWorkersTab();');
  await env.buttons.fwSbWdDismissBtn.onclick();
  assert.deepEqual(env.toasts, ["Dismiss failed: adhoc_still_running"]);
  deleted = true;
  env.run("renderWorkersTab();");
  await env.buttons.fwSbWdDismissBtn.onclick();
  await new Promise((r) => setImmediate(r));
  assert.equal(env.toasts.length, 1);
  assert.equal(env.window.__fwAllAdhocThreads.length, 0);
  assert.match(env.list.innerHTML, /No ephemeral workers/);
});

test("the poll, subagent strip and scope chip use the real Ad-Hoc fields and settings key", () => {
  assert.ok(html.includes(pollMerge), "pollChatList merges ad-hoc rows");
  assert.ok(html.includes("if (window.__fwSyncAdhocThreads) window.__fwSyncAdhocThreads(adhocList);"));
  assert.ok(html.includes("updated_at: a.updated_at_ms ?? a.finished_at_ms ?? a.created_at_ms"));
  assert.ok(!/fw_adhoc_mode_v1/.test(html), "no reads of the never-written key");
  const chip = section("const adhocMode = window.__fwPromptRouting?.adhocMode", "\n");
  const read = (routing, stored) => vm.runInNewContext(chip + "; adhocMode",
    { window: { __fwPromptRouting: routing }, localStorage: { getItem: (k) => k === "fw_orch_adhoc_mode_v1" ? stored : null } });
  assert.equal(read(undefined, null), "auto");
  assert.equal(read(undefined, "off"), "off");
  assert.equal(read({ adhocMode: "always" }, "off"), "always");
});

test("an older /api/adhoc response never overwrites newer completed state (out-of-order race)", async () => {
  const gates = [defer(), defer()];
  let n = 0;
  const env = setup({ responses: { "GET /api/adhoc": () => gates[n++].p } });
  const older = env.run("fetchAdhocWorkers()");
  const newer = env.run("fetchAdhocWorkers()");
  gates[1].resolve(ok({ ok: true, threads: [rec("adhoc_a", "completed", { reply: "done", updated_at_ms: T0 + 9000 })] }));
  await newer;
  assert.equal(env.window.__fwAllAdhocThreads[0].status, "completed");

  gates[0].resolve(ok({ ok: true, threads: [rec("adhoc_a", "running")] }));
  await older;
  assert.equal(env.window.__fwAllAdhocThreads[0].status, "completed", "older running response discarded");
});

test("an older failed /api/adhoc response cannot flag an error after a newer read succeeded", async () => {
  const gates = [defer(), defer()];
  let n = 0;
  const env = setup({ responses: { "GET /api/adhoc": () => gates[n++].p } });
  const older = env.run("fetchAdhocWorkers()");
  const newer = env.run("fetchAdhocWorkers()");
  gates[1].resolve(ok({ ok: true, threads: [rec("adhoc_b", "completed")] }));
  await newer;
  gates[0].resolve({ status: 503, body: { error: { code: "adhoc_unavailable" } } });
  await older;
  assert.equal(env.ctx.adhocLoadError, "");
  assert.equal(env.window.__fwAllAdhocThreads.length, 1);
});

test("a stale empty /api/adhoc read cannot erase a thread created after it started", async () => {
  const gate = defer();
  let n = 0;
  const env = setup({ adhoc: [], responses: {
    "GET /api/adhoc": () => (n++ === 0 ? gate.p : ok({ ok: true, threads: [rec("adhoc_new", "completed", { reply: "r" })] }))
  } });
  const older = env.run("fetchAdhocWorkers()");
  env.run('registerAdhocThread({ id: "adhoc_new", status: "running", prompt_preview: "x", created_at_ms: ' + T0 + " })");
  await env.run("fetchAdhocWorkers()");
  assert.equal(ids(env.window.__fwAllThreads), "adhoc_new");
  assert.equal(env.window.__fwAllThreads[0].status, "completed");
  gate.resolve(ok({ ok: true, threads: [] }));
  await older;
  assert.equal(ids(env.window.__fwAllThreads), "adhoc_new", "older empty response discarded");
  assert.equal(env.window.__fwAllAdhocThreads.length, 1);

  const gate2 = defer();
  const env2 = setup({ adhoc: [], responses: { "GET /api/adhoc": () => gate2.p } });
  const stale = env2.run("fetchAdhocWorkers()");
  env2.run('registerAdhocThread({ id: "adhoc_p", status: "running", prompt_preview: "x", created_at_ms: ' + T0 + " })");
  const before = env2.window.__fwAllAdhocThreads;
  gate2.resolve(ok({ ok: true, threads: [] }));
  await stale;
  assert.equal(env2.window.__fwAllAdhocThreads, before, "local create supersedes the in-flight read");
  assert.equal(ids(env2.window.__fwAllThreads), "adhoc_p");
});

test("a read started before a Dismiss cannot resurrect the dismissed thread", async () => {
  const gate = defer();
  let n = 0;
  const env = setup({ adhoc: [rec("adhoc_9", "completed")], responses: {
    "GET /api/adhoc": () => (n++ === 0 ? gate.p : ok({ ok: true, threads: [] })),
    "DELETE /api/adhoc/adhoc_9": ok({ ok: true, deleted: true })
  } });
  const older = env.run("fetchAdhocWorkers()");
  env.run('selectedWorkerKey = "adhoc:adhoc_9"; renderWorkersTab();');
  await env.buttons.fwSbWdDismissBtn.onclick();
  await new Promise((r) => setImmediate(r));
  assert.equal(env.window.__fwAllAdhocThreads.length, 0);
  gate.resolve(ok({ ok: true, threads: [rec("adhoc_9", "completed")] }));
  await older;
  assert.equal(env.window.__fwAllAdhocThreads.length, 0, "stale pre-dismiss response discarded");
});

test("the subagent-strip /api/adhoc reader honours the same epoch", async () => {
  const gates = { adhoc: defer() };
  const adhocWindow = { __fwSyncAdhocThreads(list) { adhocWindow.__fwAllAdhocThreads = list; } };
  const reply = (body) => ({ ok: true, json: async () => body });
  const ctx = vm.createContext({
    window: adhocWindow, Array, Number, Promise, AbortController, setTimeout, clearTimeout,
    fetch: (url) => url === "/api/adhoc" ? gates.adhoc.p : Promise.resolve(reply({}))
  });
  vm.runInContext(section("async function fwTimedRequest", "function fwOnReconnect") + "let stripRequest = 0;\nasync function strip() {\nconst request = ++stripRequest;\n" + strip + "\n}", ctx);
  const staleRun = ctx.strip();
  adhocWindow.__fwAdhocFetchEpoch += 1; // newer read or local create/dismiss
  adhocWindow.__fwAllAdhocThreads = [rec("adhoc_c", "completed")];
  gates.adhoc.resolve(reply({ threads: [] }));
  await staleRun;
  assert.equal(adhocWindow.__fwAllAdhocThreads.length, 1, "stale strip response did not overwrite newer state");

  gates.adhoc = defer();
  const freshRun = ctx.strip();
  gates.adhoc.resolve(reply({ threads: [rec("adhoc_d", "running")] }));
  await freshRun;
  assert.equal(adhocWindow.__fwAllAdhocThreads[0].id, "adhoc_d", "a current response still applies");
});

test("untrusted failure and load-error text is rendered as plain text, never rich text or innerHTML", async () => {
  const evil = "<img src=x onerror=alert(1)> **bold** [x](javascript:alert(1))";
  const failed = rec("adhoc_x", "failed", { error: evil, events: [{ title: "Failed step" }] });
  const env = setup({ responses: {
    "GET /api/adhoc/adhoc_x": ok({ ok: true, thread: failed }),
    "GET /api/adhoc": { status: 503, body: { error: { message: evil } } }
  } });
  const rich = [];
  env.window.fwRenderRichText = (node, md) => { rich.push(md); node.innerHTML = md; };
  env.ctx.activeThreadId = "adhoc_x";
  const view = el("div");
  await env.ctx.loadAdhoc("adhoc_x", view);
  const body = view.children[1].querySelector(".fw-md");
  assert.match(text(view), /Failed step/);
  assert.equal(body.textContent, "Ad-Hoc thread failed: " + evil);
  assert.equal(body.innerHTML, "");
  assert.deepEqual(rich, [], "rich-text renderer not used for failed threads");

  const ok2 = rec("adhoc_y", "completed", { reply: "**fine**" });
  const realFetch = env.ctx.fetch;
  env.ctx.fetch = async () => ({ ok: true, status: 200, json: async () => ({ ok: true, thread: ok2 }) });
  env.ctx.activeThreadId = "adhoc_y";
  await env.ctx.loadAdhoc("adhoc_y", el("div"));
  env.ctx.fetch = realFetch;
  assert.deepEqual(rich, ["**fine**"], "normal replies still use the rich-text renderer");

  await env.run("fetchAdhocWorkers()");
  const note = env.list.children[0];
  assert.equal(note.attrs.role, "alert");
  assert.equal(note.textContent, "Ad-Hoc threads unavailable: " + evil);
  assert.ok(!env.list.innerHTML.includes("<img"), "error text never reaches innerHTML");
});

test("a fresh subagent-strip refresh clears a stale Workers-tab load error and renders the fresh records", async () => {
  const env = setup({ responses: { "GET /api/adhoc": { status: 503, body: { error: { message: "backend down" } } } } });
  await env.run("fetchAdhocWorkers()");
  assert.equal(env.list.children[0].textContent, "Ad-Hoc threads unavailable: backend down", "banner shown after failed fetch");
  assert.equal(env.ctx.adhocLoadError, "Ad-Hoc threads unavailable: backend down");

  // The subagent strip applies a fresh successful /api/adhoc read through the shared sync hook.
  env.window.__fwSyncAdhocThreads([rec("adhoc_fresh", "running")]);
  assert.equal(env.ctx.adhocLoadError, "", "error state cleared");
  assert.equal(env.list.children.length, 0, "error banner removed");
  assert.match(env.list.innerHTML, /data-worker-key="adhoc:adhoc_fresh"/, "fresh record rendered");
});
