const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const read = path => readFileSync(require.resolve("../web/" + path), "utf8");
const html = require("./support/web_page.cjs").dashboardPage();
function section(from, to) {
  const i = html.indexOf(from), j = html.indexOf(to, i);
  assert.ok(i >= 0 && j > i, from);
  return html.slice(i, j);
}
const tick = () => new Promise(setImmediate);
const reply = (value, status = 200) => ({ ok: status === 200, status, json: async () => value });
const main = (messages, older_cursor) => reply({ thread: { id: "main-console", messages }, older_cursor, has_more: !!older_cursor });
const image = "![result](/v1/media/local?path=out%2Fplot%201.png)";
const msg = (id, content = id) => ({ id, role: "assistant", content });

async function client(t, serve) {
  const dom = new JSDOM("<main></main>", { runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const ctx = dom.getInternalVMContext(), stream = ctx.document.querySelector("main");
  const calls = [], media = [];
  Object.assign(ctx, {
    fetch(url, init) { calls.push({ url, init }); return serve(url, init); },
    fwPrivateFetch: Object.assign(async url => {
      media.push(url);
      return { ok: true, headers: { get: () => "image/png" }, blob: async () => new ctx.Blob() };
    }, { hasBearer: () => true }),
    routeModule: await import("data:text/javascript;base64," + Buffer.from(read("assets/generated/v1-routes.js")).toString("base64")),
    isDockedOrch: true, streamEl: stream, orchStream: stream, srcTagEl: {}, titleEl: {}, orchTitleEl: {},
    MAIN_CONSOLE_TITLE: "Main Console", MAIN_CONSOLE_ID: "main-console", activeThreadId: null,
    allThreads: [], localThreadsCache: new Map(), setDrawerOpen() {}, renderThreadList() {},
    createReplyActivityDetails() {}, isRunningStatus: () => false, normStatus: () => "",
    renderGeminiEmptyState() {}, renderMainConsoleLiveFeed() {}, isMainConsoleThread: t => t.id === "main-console"
  });
  ctx.URL.createObjectURL = () => "blob:image-" + media.length;
  ctx.URL.revokeObjectURL = () => {};
  Object.defineProperties(stream, {
    scrollHeight: { get: () => stream.children.length * 50 }, clientHeight: { value: 75 }
  });
  ctx.HTMLElement.prototype.getBoundingClientRect = function () {
    const top = this === stream ? 0 : [...stream.children].indexOf(this) * 50 - stream.scrollTop;
    return { top, bottom: top + 50 };
  };
  vm.runInContext(
    read("assets/thread_media.js").replace('import("./generated/v1-routes.js")', "window.routeModule") +
    section("async function fwTimedRequest(", "const HTTP_UNAUTHORIZED") +
    section("function isSafeMediaUrl(", "function isValidThreadLinkId(") +
    section("function appendInlineRich(", "// 1. Compact Auto pill") +
    section('<script id="fwT3MarkdownRendererScript">', "</script>").replace(/^[^>]+>/, "") +
    require("./chat_thread_rows.cjs")(html) + require("./chat_thread_selection.cjs")(html) +
    section("function fwThreadMessageKind(role)", "// Server state wins.") +
    section("const T3_ROOT =", "function t3List(") +
    section("function saveMainConsoleSnapshot()", "// Card time in") +
    section("function restoreMainConsoleView(", "window.__fwLoadChatThread ="), ctx);
  const older = () => stream.querySelector(".fw-thread-older-btn");
  const ids = () => [...stream.querySelectorAll(".orch-entry")].map(el => el.dataset.replyId);
  return { ctx, stream, calls, media, older, ids, open: () => ctx.loadThread("main-console"),
    t3: () => ctx.loadThread("t3:a/b", null, { id: "a/b" }) };
}

test("Main reads bounded daemon history on cold open, reconciles late live nodes and prepends by opaque cursor", async t => {
  const pending = Promise.withResolvers();
  const { ctx, stream, calls, media, older, ids, open } = await client(t, url => url.includes("cursor=")
    ? main([msg("old"), msg("a", image)]) : pending.promise);
  const request = open();
  const live = ctx.__fwCreateChatEntry(stream, "assistant", "Model", "just in", { message_id: "b" });
  const feed = ctx.document.createElement("aside"), work = ctx.document.createElement("aside");
  feed.id = "fwMainConsoleLiveFeed";
  work.id = "fwOrchWorkingBubble";
  stream.append(live, work, feed);
  pending.resolve(main([msg("a", image), msg("b", "just in")], "older+?&"));
  await request;
  await tick();
  assert.match(calls[0].url, /^\/v1\/threads\/main-console\?max_bytes=\d+$/);
  assert.equal(calls[0].init.credentials, "same-origin");
  assert.deepEqual(ids(), ["a", "b"]);
  assert.deepEqual([...stream.children].slice(-3), [live, work, feed]);
  const thumb = stream.querySelector(".fw-media-thumb img");
  assert.match(thumb.src, /^blob:/);
  assert.deepEqual(media, ["/v1/media/local?path=out%2Fplot%201.png"]);
  stream.scrollTop = 25;
  const y = live.getBoundingClientRect().top;
  older().click();
  await tick();
  assert.match(calls[1].url, /&cursor=older%2B%3F%26$/);
  assert.deepEqual(ids(), ["old", "a", "b"]);
  assert.equal(older(), null);
  assert.equal(live.getBoundingClientRect().top, y);
  assert.equal(stream.querySelector("img"), thumb);
  assert.equal(media.length, 1);
});

test("Main ignores an abandoned body after returning to the same thread, retries failures and refreshes expired cursors", async t => {
  const body = Promise.withResolvers();
  const responses = [{ ok: true, json: () => body.promise }, reply({}, 503), main([msg("new")], "expired"),
    reply({}, 409), main([msg("fresh")])];
  const { ctx, calls, open, ids, older } = await client(t, () => responses.shift());
  const stale = open();
  await tick();
  ctx.clearThreadLoad();
  ctx.setActiveChatThread(null);
  await open();
  assert.equal(calls[0].init.signal.aborted, true);
  assert.match(older().textContent, /Retry/);
  older().click();
  await tick();
  body.resolve({ messages: [msg("stale")] });
  await stale;
  assert.deepEqual(ids(), ["new"]);
  older().click();
  await tick();
  assert.deepEqual(ids(), ["fresh"]);
  assert.equal(older(), null);
});

test("T3 earlier images and expansions survive a moving ten-message poll and later refreshes", async t => {
  const earlier = Promise.withResolvers();
  const page = n => ({ messages: Array.from({ length: 10 }, (_, i) =>
    ({ message_id: "id/" + (n + i), role: "assistant", content: i + n === 4 ? image : String(n + i) })),
    next_before_id: "id/" + n });
  let first = 3;
  const preview = { message_id: "id/2", role: "assistant", content: "head", truncated: true, total_chars: 9, content_revision: "r" };
  const { ctx, stream, t3, older, calls, ids, media } = await client(t, url =>
    url.includes("before_id=") ? earlier.promise : url.includes("/messages/") ?
      reply({ ...preview, content: "head tail", truncated: false }) : reply(page(first)));
  await t3();
  await tick();
  const chat = ctx.currentT3();
  const thumb = stream.querySelector("img");
  stream.scrollTop = 80;
  older().click();
  assert.match(calls[1].url, /max_chars=32768&before_id=id%2F3$/);
  first++;
  await ctx.refreshNativeT3(chat);
  const anchor = stream.querySelector('[data-reply-id="id/4"]');
  const top = anchor.getBoundingClientRect().top;
  earlier.resolve(reply({ messages: [{ message_id: "id/1", role: "assistant", content: "",
    attachments: [{ id: "first", type: "image", url: "https://invalid.example/image" }] }, preview] }));
  await tick();
  assert.equal(anchor.getBoundingClientRect().top, top);
  assert.equal(older(), null);
  assert.deepEqual(ids(), Array.from({ length: 13 }, (_, i) => "id/" + (i + 1)));
  assert.ok(media.includes("/v1/integrations/t3/attachments/first"));
  const firstImage = stream.querySelector("img");
  stream.querySelector(".fw-chat-expand-message").click();
  await tick();
  first++;
  await ctx.refreshNativeT3(chat);
  await tick();
  assert.equal(stream.querySelector('[data-reply-id="id/2"]').dataset.rawMessage, "head tail");
  assert.equal(stream.querySelector("img"), firstImage);
  assert.equal(anchor.querySelector("img"), thumb);
  assert.equal(ids().at(-1), "id/14");
  assert.equal(media.length, 2);
});

test("both Markdown renderers use authenticated media and never emit a rejected raw local image", async t => {
  const { ctx, stream, media } = await client(t, () => { throw Error("unexpected history request"); });
  const bad = "![bad](/v1/media/local?path=x.png&other=1)";
  const markup = ctx.renderFwMarkdown(image + " " + bad);
  assert.doesNotMatch(markup, /<img/i);
  stream.innerHTML = markup;
  const body = ctx.document.createElement("div");
  stream.append(body);
  ctx.fwRenderRichText(body, bad);
  await tick();
  assert.equal(stream.querySelectorAll("img").length, 1);
  assert.match(stream.querySelector("img").src, /^blob:/);
  assert.deepEqual(media, ["/v1/media/local?path=out%2Fplot%201.png"]);
});

test("reopening a T3 thread validates its cached tail and preserves the mounted image on a 304", async t => {
  const etag = '"tail-a"';
  const pending = Promise.withResolvers();
  let reads = 0;
  const { ctx, stream, media, ids, calls, t3, open } = await client(t, url => {
    if (url.includes("main-console")) return main([]);
    if (++reads === 1) return {
      ...reply({ id: "a/b", messages: [{message_id: "m", content: image}], snapshot_status: "degraded" }),
      headers: { get: () => etag }
    };
    return pending.promise;
  });
  await t3();
  await tick();
  assert.match(ctx.srcTagEl.textContent, /saved copy.*out of date/i);
  await open();
  const reopened = t3();
  await tick();
  assert.deepEqual(ids(), ["m"]);
  const thumbnail = stream.querySelector("img");
  assert.ok(thumbnail);
  const readsBefore = media.length;
  assert.equal(calls.at(-1).init.headers?.["If-None-Match"], etag);
  pending.resolve({ status: 304, json: () => assert.fail("unexpected 304 parse") });
  await reopened;
  assert.equal(stream.querySelector("img"), thumbnail);
  assert.equal(media.length, readsBefore);
  assert.match(ctx.srcTagEl.textContent, /saved copy.*out of date/i);
});

test("a failed T3 refresh keeps the last good tail, but deletion drops it and ignores old page completions", async t => {
  const page = Promise.withResolvers(), reopen = Promise.withResolvers();
  let next = { ...reply({ messages: [{message_id: "live", content: "saved reply"}], next_before_id: "live" }),
    headers: { get: () => '"latest"' } };
  const { ctx, stream, calls, ids, older, open, t3 } = await client(t, url => {
    if (url.includes("main-console")) return main([]);
    return url.endsWith("before_id=live") ? page.promise : next;
  });
  await t3();
  next = reply({error: {code: "t3_offline"}}, 503);
  await ctx.refreshNativeT3(ctx.currentT3());
  assert.deepEqual(ids(), ["live"]);
  assert.match(ctx.srcTagEl.textContent, /Refresh failed/);
  older().click();
  await tick();
  next = reply({error: {code: "thread_deleted"}}, 404);
  await ctx.refreshNativeT3(ctx.currentT3());
  assert.doesNotMatch(stream.textContent, /saved reply/);
  assert.match(stream.textContent, /deleted/i);
  page.resolve(reply({messages: [{message_id: "old", content: "old reply"}]}));
  await tick();
  assert.deepEqual(ids(), []);
  await open();
  next = reopen.promise;
  const again = t3();
  assert.doesNotMatch(stream.textContent, /saved reply|old reply/);
  assert.equal(calls.at(-1).init.headers?.["If-None-Match"], undefined);
  reopen.resolve(reply({messages: [{message_id: "new", content: "reopened"}]}));
  await again;
  assert.deepEqual(ids(), ["new"]);
});

test("T3 bridges a gap after more than ten new messages, then expires the old cursor without losing the poll", async t => {
  const range = (a, b) => ({ next_before_id: String(a),
    messages: Array.from({ length: b - a + 1 }, (_, i) => ({ message_id: String(a + i), content: String(a + i) })) });
  let latest = range(13, 22);
  const { ctx, stream, older, ids, t3 } = await client(t, url => {
    if (url.endsWith("before_id=13")) return reply(range(3, 12));
    if (url.endsWith("before_id=27")) return reply(range(17, 26));
    if (url.endsWith("before_id=3")) return reply({ error: "cursor_expired" }, 409);
    return reply(latest);
  });
  await t3();
  older().click();
  await tick();
  latest = range(27, 36);
  await ctx.refreshNativeT3(ctx.currentT3());
  assert.equal(older().parentNode.nextSibling.dataset.replyId, "27");
  older().click();
  await tick();
  assert.deepEqual(ids(), range(3, 36).messages.map(m => m.message_id));
  latest = { messages: [{ message_id: "reset", content: "new" }] };
  older().click();
  await tick();
  assert.deepEqual(ids(), ["reset"]);
  assert.equal(stream.querySelector(".fw-thread-older-bar"), null);
});

test("deadline covers a stalled T3 body, retry is abortable and cannot paint over Main", async t => {
  const body = Promise.withResolvers();
  const { ctx, t3, calls, older, ids, open } = await client(t, url => url.includes("before_id=")
    ? { ok: true, json: () => body.promise } : url.includes("main-console")
      ? main([msg("main")]) : reply({ messages: [{ message_id: "latest", content: "here" }], next_before_id: "latest" }));
  await t3();
  let timeout;
  const setTimer = ctx.setTimeout;
  ctx.setTimeout = callback => { timeout = callback; return 1; };
  older().click();
  await tick();
  timeout();
  await tick();
  ctx.setTimeout = setTimer;
  assert.equal(calls[1].init.signal.aborted, true);
  assert.match(older().textContent, /Retry/);
  assert.deepEqual(ids(), ["latest"]);
  older().click();
  await tick();
  await open();
  assert.equal(calls[2].init.signal.aborted, true);
  body.resolve({ messages: [{ message_id: "stale" }] });
  await tick();
  assert.deepEqual(ids(), ["main"]);
});

test("Main reuses a saved thumbnail on return and discards it after a daemon clear", async t => {
  let saved = main([msg("a", image)]);
  const { ctx, stream, media, open, t3, ids } = await client(t, url => url.includes("main-console")
    ? saved : reply({ messages: [{ message_id: "t", content: "T3" }] }));
  await open();
  await tick();
  const thumb = stream.querySelector("img");
  thumb.dispatchEvent(new ctx.Event("load"));
  await t3();
  saved = main([msg("a", image), msg("b")]);
  await open();
  await tick();
  assert.deepEqual(ids(), ["a", "b"]);
  assert.equal(stream.querySelector("img"), thumb);
  assert.equal(media.length, 1);
  await t3();
  saved = reply({ thread: { id: "main-console", messages: [], clear_events: [{ handoff_message_id: "clear" }] } });
  await open();
  assert.deepEqual(ids(), []);
  assert.equal(ctx.__fwThreadClearEpoch.get("main-console"), "clear");
});

test("both bearer setters advance an opaque media identity before refreshing private panels", () => {
  const seen = [];
  const ctx = vm.createContext({ window: { fwPrivateFetch() {}, fwOpsPanels: {
    refreshPrivate() { seen.push(ctx.window.fwPrivateFetch.mediaAuthEpoch); }
  }, fwMcpServers: { setup: options => ({ ...options, refresh() {} }) } }, harnessHeaders() {}, add: {}, form: {}, render() {}, request() {} });
  vm.runInContext('let harnessBearer = ""; const connect = {}, $ = id => id === "harnessConnect" ? connect : { value: "synthetic" };' +
    section('    $("harnessConnect").onclick =', '    add.onclick = () => edit(null);') +
    section("  const mcpPanelController = window.fwMcpServers", "  setupAutomation();") +
    'connect.onclick(); mcpPanelController.setBearer("synthetic");', ctx);
  assert.equal(seen.length, 2);
  assert.notEqual(seen[0], seen[1]);
  for (const epoch of seen) assert.deepEqual(Object.keys(epoch), []);
});
