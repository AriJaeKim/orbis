const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

test("quota subtitle uses the displayed meters through a raw background refresh", () => {
  const elements = {};
  const state = { providers: [
    { id: "claude", win5h: 0 }, { id: "codex", win7d: 2 }, { id: "gemini", win7d: 95.6 }
  ], maximizeUsage: { enabled: true, modules: { spillover: true } } };
  const ctx = vm.createContext({ state, liveData: { providers: { claude: {} } },
    MAX_USAGE_LEVERS: [{ key: "spillover", gain: 1 }], $: id => elements[id] ??= {} });
  vm.runInContext(section("function fmtPctOrUnknown(", "function buildLiveProviders(") +
    section("function cloudQuota(", "function setMaxUsageEnabled("), ctx);
  ctx.syncTimelineQuotaSummary();
  const pill = elements.timelineQuotaSummaryPill;
  const sub = elements.timelineQuotaSummarySub;
  assert.equal(pill.textContent, "Claude 0% · Codex 2% · Gemini 95.6%");
  assert.match(sub.textContent, /Codex active \(2%\).*Claude active \(0%\).*Gemini active \(95.6%\)/);
  state.providers[1].unknown = true;
  state.providers[2] = { id: "gemini", win5h: 23 };
  ctx.syncTimelineQuotaSummary();
  assert.equal(pill.textContent, "Claude 0% · Codex Unknown · Gemini 23%");
  assert.equal(ctx.computeMaxUsageProjection().unknownProviders.map(p => p.name).join(), "Codex");
  state.providers[0].win5h = null;
  state.providers[2].win5h = NaN;
  ctx.syncTimelineQuotaSummary();
  assert.match(sub.textContent, /All cloud readings unknown/);
  assert.doesNotMatch(pill.textContent, /0%/);
});

test("Qwen4 shows independent host and commit measurements and keeps port in footer", () => {
  // buildLiveProviders also paints the slot-refill status line when the page has one.
  const ctx = vm.createContext({ state: { providers: [] }, fmtClockShort: () => "", document: { getElementById: () => null } });
  const start = html.indexOf("function buildLiveProviders(");
  const body = html.slice(html.indexOf("    const provs = (data && data.providers)", start), html.indexOf("  function buildLiveInbox(", start));
  vm.runInContext(section("function fmtPctOrUnknown(", "function buildLiveProviders(") + "function cards(data) {" + body, ctx);
  for (const commit_pct of [82.6, null]) {
    const q = ctx.cards({ hardware: { ram: { used_pct: 81.8, commit_pct } },
      services: { qwen4_local: { up: true, latency_ms: 7 } } }).find(p => p.id === "qwen4");
    assert.deepEqual([q.short, q.win5h, q.bar2Label, q.win7d], ["Host RAM", 81.8, "Commit RAM", commit_pct]);
    assert.equal(q.remainingText, "UP :8096 · 7ms");
  }
});

function nativeChat(fetch, window = {}) {
  const stream = { children: [], appendChild(node) { this.children.push(node); }, querySelector() { return null; },
    replaceChildren() { this.children = []; }, addEventListener() {},
    // Class selectors only, enough for the inline subagent card upsert/remove helpers.
    querySelectorAll(sel) {
      const cls = sel.startsWith(".") ? sel.slice(1) : null;
      return this.children.filter(node => cls && node.className === cls).map(node => Object.assign(node, {
        remove: () => { this.children = this.children.filter(child => child !== node); },
        replaceWith: next => { this.children = this.children.map(child => child === node ? next : child); },
      }));
    } };
  const ctx = vm.createContext({
    fetch, AbortSignal, URL, state: { attachments: [] }, renderAttachments() {},
    window, createReplyActivityDetails() { return null; }, activeThreadId: null, MAIN_CONSOLE_ID: "main-console",
    allThreads: [], titleEl: {}, orchTitleEl: {}, srcTagEl: {}, isDockedOrch: true, orchStream: stream,
    document: { getElementById() {}, createElement: () => ({
      dataset: {}, style: {}, children: [], listeners: {},
      addEventListener(type, fn) { this.listeners[type] = fn; },
      append(...children) { this.children.push(...children); },
      appendChild(child) { this.append(child); return child; }
    }) },
    $: () => ctx.inline, renderThreadList() {}, saveMainConsoleSnapshot() {}, restoreMainConsoleView() {}, setDrawerOpen() {},
    isMainConsoleThread: () => false, draft: {}, inline: {}, updateGoalClarity() {}
  });
  vm.runInContext(require("./chat_thread_selection.cjs")(html) + section("function esc(s) {", "function setDrawerOpen(") +
    section("function normStatus(obj) {", "function isCompletedStatus(st) {") +
    section("function fwThreadMessageKind(role) {", "window.__fwRecordLocalThreadMessage =") +
    section("async function sendT3Draft(", "function renderAttachments(") +
    section("const T3_ROOT =", "function t3List(") +
    require("./chat_thread_rows.cjs")(html) + section("let nativeT3 =", "window.__fwLoadChatThread =") +
    section("async function submitComposer(", "    if (!(submitOpts && submitOpts.skipNlRoute)") +
    "throw Error('Unexpected overview dispatch'); }" +
    "async function submit() {" + section("let message = draft.value.trim();", "// With Ad-Hoc on") +
    "throw Error('Unexpected local dispatch'); }", ctx, {
    // Generated route constants load by dynamic import, relative to the page.
    filename: require("node:path").join(__dirname, "../web/index.html"),
    importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER });
  return ctx;
}

test("native composer reads and replies to the same encoded T3 thread", async () => {
  const requests = [];
  const ctx = nativeChat(async (url, init) => {
    requests.push({ url, init });
    if (init.method === "POST") return { ok: true, json: async () => ({ accepted: true }) };
    return { ok: true, json: async () => ({ messages: [{ role: "assistant", content: "Done", truncated: true }] }) };
  });
  await ctx.loadThread("t3:a/b", null, { id: "a/b", title: "Work" });
  assert.equal(ctx.orchTitleEl.textContent, "Work");
  assert.equal(ctx.orchStream.children[0].dataset.rawMessage, "Done [truncated]");
  ctx.draft.value = "Continue";
  await ctx.submit();
  const path = "/v1/integrations/t3/threads/a%2Fb";
  assert.equal(requests[0].url, path + "?max_chars=32768");
  assert.equal(requests[1].url, path + "/send");
  assert.equal(requests[1].init.method, "POST");
  assert.deepEqual(JSON.parse(requests[1].init.body), { message: "Continue" });
  assert.equal(ctx.draft.value, "");
  await ctx.loadThread("main-console");
  assert.equal(ctx.window.__fwCurrentT3(), null);
});

test("a T3 send during a poll refreshes immediately and coalesces extra events", async () => {
  let reads = 0, sent = 0, finish;
  const ctx = nativeChat(async (_, init) => {
    if (init.method === "POST") {
      sent++;
      return { ok: true, json: async () => ({ accepted: true }) };
    }
    if (++reads === 2) return new Promise(resolve => { finish = resolve; });
    return { ok: true, json: async () => ({ messages: [{ role: "user", content: sent ? "New" : "First" }] }) };
  });
  await ctx.loadThread("t3:work", null, { id: "work" });
  const chat = ctx.window.__fwCurrentT3();
  const pending = ctx.refreshNativeT3(chat);
  assert.equal(await ctx.window.__fwReplyT3(chat, "New"), true);
  ctx.refreshNativeT3(chat);
  assert.equal(reads, 2);
  finish({ ok: true, json: async () => ({ messages: [{ role: "user", content: "First" }] }) });
  await pending;
  await new Promise(setImmediate);
  assert.equal(reads, 3);
  assert.equal(sent, 1);
  assert.equal(ctx.orchStream.children[0].dataset.rawMessage, "New");
});

test("a late T3 transcript cannot replace the main console", async () => {
  let finish;
  const ctx = nativeChat(() => new Promise(resolve => { finish = resolve; }));
  const pending = ctx.loadThread("t3:late", null, { id: "late" });
  await ctx.loadThread("main-console");
  finish({ ok: true, json: async () => ({ messages: [{ content: "late" }] }) });
  await pending;
  assert.equal(ctx.orchStream.children.length, 0);
});

test("overview replies retain the draft on unconfirmed T3 delivery", async () => {
  const ctx = nativeChat(async (url, init) => {
    if (init.method === "POST") throw Error("disconnected");
    return { ok: true, json: async () => ({ messages: [] }) };
  });
  let warning;
  ctx.window.alert = text => { warning = text; };
  await ctx.loadThread("t3:work", null, { id: "work" });
  ctx.inline.value = "Continue";
  assert.equal((await ctx.submitComposer()).ok, false);
  assert.equal(ctx.inline.value, "Continue");
  assert.match(warning, /unconfirmed/);
});

test("image alone enables docked T3 Send and only confirmed uploads are removed", async () => {
  let finish;
  const posts = [];
  const ctx = nativeChat(async (_, init) => {
    if (!init.method) return { ok: true, json: async () => ({ messages: [] }) };
    posts.push(JSON.parse(init.body));
    assert.ok(init.signal instanceof AbortSignal);
    return new Promise(resolve => { finish = resolve; });
  });
  await ctx.loadThread("t3:photo", null, { id: "photo" });
  Object.assign(ctx, { liveRunning: () => false, demoRunning: false, stopInlineBtn: null,
    send: { classList: { remove() {} }, setAttribute() {} } });
  vm.runInContext(section("function syncRunningComposerButtons()", "function setOrchSendRunning("), ctx);
  ctx.draft.value = "";
  ctx.syncRunningComposerButtons();
  assert.equal(ctx.send.disabled, true);
  ctx.state.attachments.push({ upload_id: "att-photo.png" });
  ctx.syncRunningComposerButtons();
  assert.equal(ctx.send.disabled, false);
  const pending = ctx.submit();
  await ctx.submit();
  assert.deepEqual(posts, [{ message: "", upload_ids: ["att-photo.png"] }]);
  const later = { upload_id: "att-later.png" };
  ctx.state.attachments.push(later);
  ctx.draft.value = "Next";
  finish({ ok: true, json: async () => ({ accepted: true }) });
  await pending;
  assert.deepEqual(ctx.state.attachments, [later]);
  assert.equal(ctx.draft.value, "Next");
  assert.equal(ctx.window.__fwCurrentT3().sending, false);
});

test("image alone enables Main Console Send once its upload is ready", () => {
  const ctx = nativeChat(() => assert.fail("button state should not send a request"));
  Object.assign(ctx, { liveRunning: () => false, demoRunning: false, stopInlineBtn: null,
    send: { classList: { remove() {} }, setAttribute() {} } });
  vm.runInContext(section("function syncRunningComposerButtons()", "function setOrchSendRunning("), ctx);
  ctx.draft.value = "";
  ctx.state.attachmentUploads = 1;
  ctx.syncRunningComposerButtons();
  assert.equal(ctx.send.disabled, true);
  ctx.state.attachments.push({ upload_id: "att-photo.png" });
  ctx.state.attachmentUploads = 0;
  ctx.syncRunningComposerButtons();
  assert.equal(ctx.send.disabled, false);
});

test("photo intake holds Send until upload finishes and reports a rejected image", async () => {
  let finish;
  const alerts = [];
  const ctx = nativeChat((url, request) => {
    assert.equal(url, "/v1/attachments");
    assert.equal(JSON.parse(request.body).data_url, "data:image/png;base64,iVBORw0KGgo=");
    return new Promise(resolve => { finish = resolve; });
  });
  Object.assign(ctx, {
    state: { attachments: [], attachmentUploads: 0 },
    showToast: message => alerts.push(message),
    isTextLikeFile: () => false,
    FileReader: class {
      readAsDataURL() {
        this.result = "data:image/png;base64,iVBORw0KGgo=";
        this.onload();
      }
    }
  });
  vm.runInContext(section("async function ingestAttachedFiles(", "    // Composer Ask Clarifying Questions"), ctx);
  const pending = ctx.window.fwAttachFiles([{ name: "screen.png", size: 8, type: "image/png" }]);
  assert.equal(ctx.state.attachmentUploads, 1);
  ctx.inline.value = "Check this screenshot";
  assert.equal((await ctx.submitComposer()).error, "attachment_upload_pending");
  assert.equal(ctx.inline.value, "Check this screenshot");
  finish({ ok: false, status: 400 });
  assert.equal(await pending, 0);
  assert.equal(ctx.state.attachments.length, 0);
  assert.equal(ctx.state.attachmentUploads, 0);
  assert.match(alerts.at(-1), /Could not attach screen.png/);
});

test("photo chips appear before upload, stay in order and respect removal", async () => {
  const uploads = [], released = [], paints = [];
  const ctx = nativeChat(() => new Promise(resolve => uploads.push(resolve)));
  Object.assign(ctx, {
    state: { attachments: [], attachmentUploads: 0 },
    showToast() {}, isTextLikeFile: () => false,
    renderAttachments: () => paints.push(ctx.state.attachments.map(item => item.previewUrl)),
    URL: { createObjectURL: file => "blob:" + file.name, revokeObjectURL: url => released.push(url) },
    FileReader: class {
      readAsDataURL() { this.result = "data:image/png;base64,iVBORw0KGgo="; this.onload(); }
    }
  });
  vm.runInContext(section("async function ingestAttachedFiles(", "    // Composer Ask Clarifying Questions"), ctx);
  const pick = names => ctx.window.fwAttachFiles(names.map(name => ({ name, size: 8, type: "image/png" })));
  const first = pick(["a.png", "b.png"]);
  const second = pick(["c.png"]);
  assert.deepEqual(paints.at(-1), ["blob:a.png", "blob:b.png", "blob:c.png"]);
  assert.equal(ctx.state.attachmentUploads, 2);
  await new Promise(setImmediate);
  ctx.removeAttachments([ctx.state.attachments[0]]);
  uploads[2]({ ok: true, json: async () => ({ upload_id: "att-c.png" }) });
  assert.equal(await second, 1);
  assert.equal(ctx.state.attachmentUploads, 1);
  uploads[0]({ ok: true, json: async () => ({ upload_id: "att-a.png" }) });
  uploads[1]({ ok: true, json: async () => ({ upload_id: "att-b.png" }) });
  assert.equal(await first, 1);
  assert.equal(ctx.state.attachmentUploads, 0);
  assert.deepEqual(ctx.state.attachments.map(item => item.upload_id), ["att-b.png", "att-c.png"]);
  assert.deepEqual(released, ["blob:a.png"]);
});

test("overview preserves failed uploads and retries an image without a caption", async () => {
  let attempts = 0;
  const ctx = nativeChat(async (_, init) => {
    if (!init.method) return { ok: true, json: async () => ({ messages: [] }) };
    attempts++;
    return { ok: true, json: async () => ({ accepted: attempts > 1 }) };
  });
  const warnings = [];
  ctx.window.alert = message => warnings.push(message);
  await ctx.loadThread("t3:photo", null, { id: "photo" });
  ctx.inline.value = "";
  ctx.state.attachments.push({ data_url: "data:image/png;base64,AA==" });
  assert.equal((await ctx.submitComposer()).ok, false);
  assert.match(warnings.pop(), /smaller PNG/);
  assert.equal(attempts, 0);
  ctx.state.attachments[0] = { upload_id: "att-photo.png" };
  assert.equal((await ctx.submitComposer()).ok, false);
  assert.match(warnings.pop(), /unconfirmed/);
  assert.equal(ctx.state.attachments.length, 1);
  assert.equal(ctx.window.__fwCurrentT3().sending, false);
  assert.equal((await ctx.submitComposer()).ok, true);
  assert.equal(ctx.state.attachments.length, 0);
});

test("native wake summaries hide encoded IDs and preserve escaped details in both layouts", async () => {
  const messages = [
    'Delegated task node:delegated-task:command%3Amcp%3Aabc "Slice <two>" completed.\n<img onerror=bad>',
    "Update on pull request #175\nchecks pending",
    "Pull request #176 was merged into dev",
    "Explain Update on pull request #175",
  ].map(content => ({ role: "user", content }));
  const ctx = nativeChat(async () => ({ ok: true, json: async () => ({ messages }) }));
  await ctx.loadThread("t3:events", null, { id: "events" });
  const bodies = ctx.orchStream.children.map(row => row.children.find(el => el.className === "fw-md"));
  assert.match(bodies[0].innerHTML, /^<details class="fw-t3-wake"><summary>Delegate completed · Slice &lt;two&gt;<\/summary>/);
  assert.match(bodies[0].innerHTML, /command%3Amcp%3Aabc.*\n&lt;img onerror=bad&gt;/);
  assert.match(bodies[1].innerHTML, /<summary>PR #175 update<\/summary>/);
  assert.match(bodies[2].innerHTML, /<summary>PR #176 merged<\/summary>/);
  assert.equal(bodies[3].textContent, messages[3].content);
  ctx.isDockedOrch = false;
  ctx.MAIN_CONSOLE_TITLE = "Main";
  const rich = [];
  ctx.window.fwRenderRichText = (_, text) => rich.push(text);
  ctx.streamEl = { ...ctx.orchStream, children: [] };
  ctx.renderConversation("t3:events", {}, messages, [], true);
  assert.equal(ctx.streamEl.children[0].children[1].innerHTML, bodies[0].innerHTML);
  assert.deepEqual(rich, [messages.at(-1).content]);
  ctx.renderConversation("other", {}, messages, []);
  assert.deepEqual(rich.slice(1), messages.map(m => m.content));
});

const CHILD = "thread:delegated-task:abc123";
const wakeHeader = (title, status = "completed", child = CHILD) =>
  "Delegated task node:delegated-task:command%3Amcp%3Aabc (" + title + ") in child thread " + child + " [" + status + "]:\nbody";
const wakeCtx = () => nativeChat(async () => ({ ok: true, json: async () => ({ messages: [] }) }));

test("delegate wake extracts a parenthesized title, nested parens included, and links the child thread", () => {
  const out = wakeCtx().t3WakeMarkup(wakeHeader("Orbis: Fix bubble (menu-zoom clamp)"));
  assert.match(out, /<summary><span class="fw-t3-wake-title">Delegate completed \u00b7 Orbis: Fix bubble \(menu-zoom clamp\)<\/span>/);
  assert.match(out, /<button type="button" class="fw-t3-wake-link" data-t3-thread-id="thread:delegated-task:abc123" data-t3-thread-title="Orbis: Fix bubble \(menu-zoom clamp\)">Open thread \u2197<\/button><\/summary>/);
  assert.doesNotMatch(out.split("</summary>")[0], /command%3a|node:delegated-task:/i);
});

test("delegate wake reports each terminal status without reading statuses out of the title", () => {
  const ctx = wakeCtx();
  for (const status of ["completed", "failed", "cancelled", "canceled", "blocked", "finished"]) {
    assert.match(ctx.t3WakeMarkup(wakeHeader("Ship it", status)), new RegExp("Delegate " + status + " \\u00b7 Ship it<"));
  }
  assert.match(ctx.t3WakeMarkup(wakeHeader("Retry failed uploads")), /Delegate completed \u00b7 Retry failed uploads</);
});

test("delegate wake truncates long titles and rejects raw encoded ids", () => {
  const ctx = wakeCtx();
  const long = ctx.t3WakeMarkup(wakeHeader("  " + "word ".repeat(30) + "  "));
  const title = long.match(/<span class="fw-t3-wake-title">Delegate completed \u00b7 ([^<]*)<\/span>/)[1];
  assert.ok(title.length <= 72 && title.endsWith("\u2026"), title);
  const raw = ctx.t3WakeMarkup(wakeHeader("command%3Amcp%3Aabc"));
  assert.match(raw, /<span class="fw-t3-wake-title">Delegate completed<\/span>/);
  assert.match(raw, /data-t3-thread-title="thread:delegated-task:abc123"/);
  const none = ctx.t3WakeMarkup("Delegated task node:delegated-task:command%3Amcp%3Aabc completed.");
  assert.match(none, /^<details class="fw-t3-wake"><summary>Delegate completed<\/summary>/);
  assert.doesNotMatch(none, /fw-t3-wake-link/);
});

test("delegate wake escapes hostile titles and thread ids and drops unsafe ids", () => {
  const ctx = wakeCtx();
  const out = ctx.t3WakeMarkup(wakeHeader('<img src=x onerror="bad()">', "completed", "thread:a&b=c;d"));
  assert.doesNotMatch(out, /<img|onerror="/);
  assert.match(out, /&lt;img src=x onerror=&quot;bad\(\)&quot;&gt;/);
  assert.match(out, /data-t3-thread-id="thread:a&amp;b=c;d"/);
  assert.doesNotMatch(ctx.t3WakeMarkup(wakeHeader("Ok", "completed", 'thread:x"onmouseover="bad()')), /fw-t3-wake-link/);
  assert.doesNotMatch(ctx.t3WakeMarkup(wakeHeader("Ok", "completed", "notathread:1")), /fw-t3-wake-link/);
  assert.doesNotMatch(ctx.t3WakeMarkup(wakeHeader("Ok", "completed", "thread:<b>")), /fw-t3-wake-link/);
});

test("one delegated message Copy handler copies raw text and resets after the feedback delay", async () => {
  const ctx = wakeCtx();
  const handlers = [], writes = [], timers = [];
  ctx.stream = {
    contains: () => true,
    addEventListener(type, fn) { if (type === "click") handlers.push(fn); }
  };
  ctx.navigator = { clipboard: { async writeText(text) { writes.push(text); } } };
  ctx.setTimeout = (reset, ms) => timers.push({ reset, ms });
  vm.runInContext(section("const COPY_FEEDBACK_DURATION_MS =", "(function () {") +
    section("if (!stream.__fwDelegatedCopyBound)", "const ts = document.createElement("), ctx);
  ctx.bindT3WakeLinks(ctx.stream);
  assert.equal(handlers.length, 2); // wake navigation and message copy
  const entry = { dataset: { rawMessage: "**raw**" } };
  const button = { textContent: "Copy", closest: sel => sel === ".orch-entry" ? entry : null };
  for (const click of handlers) click({ target: { closest: sel => sel === ".fw-md-copy" ? button : null } });
  await Promise.resolve();
  assert.equal(button.textContent, "Copied");
  const timer = timers.shift();
  assert.equal(timer.ms, 1400);
  timer.reset();
  assert.equal(button.textContent, "Copy");
  assert.deepEqual(writes, ["**raw**"]);
});

test("delegate wake link opens the child T3 thread without toggling the details", () => {
  const ctx = wakeCtx();
  const handlers = [];
  const el = { addEventListener: (type, fn) => { if (type === "click") handlers.push(fn); } };
  ctx.bindT3WakeLinks(el);
  ctx.bindT3WakeLinks(el);
  assert.equal(handlers.length, 1);
  const calls = [];
  ctx.loadThread = (...args) => calls.push(args);
  const attrs = { "data-t3-thread-id": CHILD, "data-t3-thread-title": "Fix bubble" };
  const link = { getAttribute: name => attrs[name] };
  const event = target => ({ target, prevented: 0, stopped: 0,
    preventDefault() { this.prevented++; }, stopPropagation() { this.stopped++; } });
  const click = event({ closest: sel => sel === ".fw-t3-wake-link" ? link : null });
  handlers[0](click);
  assert.deepEqual([click.prevented, click.stopped], [1, 1]);
  assert.deepEqual(JSON.parse(JSON.stringify(calls)), [["t3:" + CHILD, null, { id: CHILD, title: "Fix bubble", model: "T3" }]]);
  const other = event({ closest: () => null });
  handlers[0](other);
  assert.deepEqual([other.prevented, other.stopped, calls.length], [0, 0, 1]);
  attrs["data-t3-thread-title"] = "";
  handlers[0](event({ closest: () => link }));
  assert.equal(calls[1][2].title, CHILD);
});

test("delegate wake link renders in the docked stream and binds the stream once", async () => {
  const messages = [{ role: "user", content: wakeHeader("Fix bubble") }];
  const ctx = nativeChat(async () => ({ ok: true, json: async () => ({ messages }) }));
  let binds = 0;
  ctx.orchStream.addEventListener = () => { binds++; };
  await ctx.loadThread("t3:events", null, { id: "events" });
  await ctx.loadThread("t3:events", null, { id: "events" });
  assert.equal(binds, 2); // one wake handler and one copy handler, across both loads
  assert.match(ctx.orchStream.children[0].children.find(el => el.className === "fw-md").innerHTML, /class="fw-t3-wake-link"/);
});

test("a cut T3 reply expands in place from the single-message route and stays expanded across polls", async () => {
  const requests = [];
  const page = { messages: [{ message_id: "m/1", role: "assistant", content: "Head", truncated: true, total_chars: 9, content_revision: "v1" }] };
  const ctx = nativeChat(async url => {
    requests.push(url);
    return { ok: true, json: async () => url.includes("/messages/")
      ? { message_id: "m/1", content: "Head tail", total_chars: 9, truncated: false, content_revision: "v1" } : page };
  });
  await ctx.loadThread("t3:work", null, { id: "work" });
  const row = ctx.orchStream.children[0];
  assert.equal(row.dataset.rawMessage, "Head");
  const button = row.children.find(child => child.className === "fw-chat-expand-message");
  assert.equal(button.textContent, "Expand full message (9 characters)");
  await button.listeners.click();
  const path = "/v1/integrations/t3/threads/work";
  assert.deepEqual(requests, [path + "?max_chars=32768", path + "/messages/m%2F1", path + "?max_chars=32768"]);
  const expanded = ctx.orchStream.children[0];
  assert.equal(expanded.dataset.rawMessage, "Head tail");
  assert.equal(expanded.children.some(child => child.className === "fw-chat-expand-message"), false);
  await ctx.refreshNativeT3(ctx.window.__fwCurrentT3());
  assert.equal(ctx.orchStream.children[0].dataset.rawMessage, "Head tail");
  // Only the hidden suffix changed. The preview and total length stayed identical.
  page.messages[0] = { ...page.messages[0], content_revision: "v2" };
  await ctx.refreshNativeT3(ctx.window.__fwCurrentT3());
  assert.equal(ctx.orchStream.children[0].dataset.rawMessage, "Head");
  assert.equal(ctx.window.__fwCurrentT3().expanded.size, 0);
});

test("T3 expansion requires matching length, prefix and revision, including capped messages", () => {
  const ctx = nativeChat();
  const preview = { message_id: "m", content: "Head", total_chars: 10, truncated: true, content_revision: "v1" };
  const full = { ...preview, content: "Head tail" };
  const expanded = ctx.t3ExpandedMessage({ expanded: new Map([["m", full]]) },
    { ...preview, image_refs: ["/v1/integrations/t3/attachments/image"] });
  assert.equal(expanded.image_refs, undefined, "an expanded image is rendered only from the full content");
  for (const change of [{ total_chars: 11 }, { content: "Edit" }, { content_revision: undefined }, { content_revision: "" }]) {
    const chat = { expanded: new Map([["m", full]]) };
    const next = { ...preview, ...change };
    assert.equal(ctx.t3ExpandedMessage(chat, next), next);
    assert.equal(chat.expanded.size, 0);
  }
  const chat = { expanded: new Map([["m", full]]) };
  assert.match(ctx.t3ExpandedMessage(chat, preview).content, /^Head tail\n\n\[Message exceeds/);
});

test("a failed expand keeps the preview and lets the reader retry", async () => {
  let fail = true;
  const ctx = nativeChat(async url => url.includes("/messages/")
    ? { ok: !fail, json: async () => fail ? { error: "message_not_found" } : { content: "Head tail", total_chars: 9 } }
    : { ok: true, json: async () => ({ messages: [{ message_id: "m1", role: "assistant", content: "Head", truncated: true, total_chars: 9 }] }) });
  await ctx.loadThread("t3:work", null, { id: "work" });
  const button = ctx.orchStream.children[0].children.find(child => child.className === "fw-chat-expand-message");
  await button.listeners.click();
  assert.equal(button.disabled, false);
  assert.match(button.textContent, /Try again/);
  assert.equal(ctx.orchStream.children[0].dataset.rawMessage, "Head");
  fail = false;
  await button.listeners.click();
  assert.equal(ctx.orchStream.children[0].dataset.rawMessage, "Head tail");
  // A legacy daemon cannot prove that an unseen suffix is still current.
  await ctx.refreshNativeT3(ctx.window.__fwCurrentT3());
  assert.equal(ctx.orchStream.children[0].dataset.rawMessage, "Head");
});

test("late delegate reads cannot restore a finished card or overwrite another thread's tray", async () => {
  let nextRequest, threadChanged;
  const ctx = nativeChat(url => new Promise(resolve => nextRequest({ url, resolve })), {
    addEventListener(name, callback) { if (name === "fw:active-thread-changed") threadChanged = callback; },
  });
  vm.runInContext(section("function classifySubStatus(", "// Aliases bridge") +
    "function openInspector() {} activeThreadId = 'thr-1';", ctx);
  const tray = [];
  ctx.window.fwSubthreadsTray = { upsert: (_, tid, run) => tray.push([tid, run.id, run.state]) };
  async function start(id) {
    const pending = new Promise(resolve => { nextRequest = resolve; });
    const result = ctx.refreshNativeDelegateCard(id);
    const { url, resolve } = await Promise.race([pending, result]);
    assert.equal(url, "/v1/delegates/" + id);
    return state => {
      resolve({ ok: state !== null, json: async () => ({ delegate: { id, parent_thread_id: "thr-1", state } }) });
      return result;
    };
  }
  const old = await start("a");
  const other = await start("b");
  const latest = await start("a");
  assert.equal(await latest("completed"), true);
  assert.equal(await old("running"), false);
  assert.equal(ctx.orchStream.children.length, 0);
  assert.equal(await other("running"), true);
  const away = await start("b");
  ctx.setActiveChatThread("thr-2");
  assert.equal(await away("completed"), false);
  ctx.setActiveChatThread("thr-1");
  const beforeNavigation = await start("b");
  threadChanged(); // Leave the thread and come back before the response arrives.
  assert.equal(await beforeNavigation("completed"), false);
  const superseded = await start("a");
  const retry = await start("a");
  assert.equal(await superseded("running"), false);
  assert.equal(vm.runInContext("nativeDelegateRequests.size", ctx), 1);
  assert.equal(await retry(null), false);
  assert.deepEqual(tray, [["thr-1", "a", "completed"], ["thr-1", "b", "running"]]);
  assert.equal(vm.runInContext("nativeDelegateRequests.size", ctx), 0);
});

test("a delegate event adds the spawned run's card to its open parent chat and ignores other threads", async () => {
  const requests = [];
  const delegate = { id: "run-1", parent_thread_id: "thr-1", provider: "codex", model: "gpt-6.3-astra",
    state: "running", started_at: "2026-12-18T01:00:00Z", updated_at: "2026-12-18T01:00:00Z" };
  const ctx = nativeChat(async url => {
    requests.push(url);
    return { ok: true, json: async () => ({ delegate }) };
  });
  vm.runInContext(section("function classifySubStatus(", "// Aliases bridge") +
    "function openInspector() {} activeThreadId = 'thr-1';", ctx);
  let strip = 0;
  ctx.window.__fwRefreshOrchSubagentStrip = () => strip++;
  assert.equal(await ctx.refreshNativeDelegateCard("run-1"), true);
  assert.deepEqual(requests, ["/v1/delegates/run-1"]);
  const card = ctx.orchStream.children.at(-1);
  assert.equal(card.className, "fw-chat-subagent-card");
  assert.equal(card.dataset.subagentId, "run-1");
  assert.equal(card.children[2].textContent, "Running");
  assert.equal(card.children[2].className, "fw-chat-subagent-status is-accent");
  const clock = node => node.children[3].children.find(child => child.className === "fw-chat-subagent-elapsed");
  assert.ok(clock(card).dataset.startedMs, "a running card ticks");
  const inlineCards = () => ctx.orchStream.children.filter(child => child.className === "fw-chat-subagent-card");
  // Idle, queued and finished runs leave the stream and live only in the Subthreads tray.
  for (const state of ["idle", "queued", "waiting", "completed", "mystery"]) {
    delegate.state = state;
    assert.equal(await ctx.refreshNativeDelegateCard("run-1"), true, state);
    assert.equal(inlineCards().length, 0, state);
  }
  delegate.parent_thread_id = "thr-other";
  const before = ctx.orchStream.children.length;
  assert.equal(await ctx.refreshNativeDelegateCard("run-1"), false);
  assert.equal(ctx.orchStream.children.length, before);
  ctx.window.__fwOnDelegateEvents([{ task_id: "run-1", state: "completed" }]);
  assert.equal(strip, 1);
});
