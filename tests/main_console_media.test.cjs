const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const read = file => readFileSync(require.resolve("../web/" + file), "utf8");
const html = require("./support/web_page.cjs").dashboardPage();
const tick = () => new Promise(setImmediate);
function section(from, to) {
  const start = html.indexOf(from), end = html.indexOf(to, start);
  assert.ok(start >= 0 && end > start, from);
  return html.slice(start, end);
}

async function consoleView(t) {
  const dom = new JSDOM('<button id="orchToggleAll"></button><main id="orchStream"></main>', { runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const ctx = dom.getInternalVMContext();
  const stream = ctx.document.querySelector("main");
  const requests = [], revoked = [], opened = [];
  ctx.URL.createObjectURL = () => "blob:preview-" + requests.length;
  ctx.URL.revokeObjectURL = url => revoked.push(url);
  ctx.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  ctx.HTMLDialogElement.prototype.close = function () { this.open = false; this.dispatchEvent(new ctx.Event("close")); };
  Object.assign(ctx, {
    isDockedOrch: false, streamEl: stream, orchStream: stream, titleEl: null, orchTitleEl: null, srcTagEl: null,
    MAIN_CONSOLE_ID: "main", activeThreadId: "main", renderGeminiEmptyState() {},
    optimisticSideChats: new Map(), t3Snapshot: [], t3Console: { checked: true }, allThreads: [], allSchedules: [], allDelegates: [],
    collectRunningItems: () => [], isRunningStatus: status => status === "running",
    loadThread: id => opened.push(id), parseScheduledTimestampMs: ts => Number(ts) || 0,
    fwPrivateFetch: Object.assign(async url => {
      requests.push(url);
      return { ok: true, headers: { get: () => "image/png" }, blob: async () => new ctx.Blob() };
    }, { hasBearer: () => true }),
    routeModule: await import("data:text/javascript;base64," + Buffer.from(read("assets/generated/v1-routes.js")).toString("base64"))
  });
  vm.runInContext(read("assets/thread_documents.js") + "\n" +
    read("assets/thread_media.js").replace('import("./generated/v1-routes.js")', "window.routeModule") +
    section("function isSafeMediaUrl(", "function isValidThreadLinkId(") +
    section("function appendInlineRich(", "// 1. Compact Auto pill") +
    section("function t3Outputs()", "let t3Pending;") +
    section("function saveMainConsoleSnapshot()", "let nativeT3 = null;") +
    section('<script id="orchReplyDisclosure">', "</script>").replace(/^[^>]+>/, ""), ctx);
  return { ctx, stream, requests, revoked, opened, render: ctx.renderMainConsoleLiveFeed };
}

test("visible T3 reads preempt detached Main bodies, and returning resumes shared reads once", async t => {
  const { ctx, stream, revoked } = await consoleView(t);
  const calls = [], blobs = [], timers = [];
  let peak = 0;
  ctx.setTimeout = (_, delay) => timers.push(delay);
  ctx.URL.createObjectURL = data => {
    const url = "blob:" + data + "-" + blobs.length;
    blobs.push(url);
    return url;
  };
  ctx.fwPrivateFetch = Object.assign(async (url, { signal }) => {
    const body = Promise.withResolvers();
    calls.push({ url, signal, body });
    peak = Math.max(peak, calls.filter(c => !c.signal.aborted && !c.finished).length);
    return { ok: true, headers: { get: () => "image/png" }, blob: () => body.promise };
  }, { hasBearer: () => true });
  const main = ctx.document.createElement("article");
  main.className = "orch-entry";
  stream.append(main);
  for (const name of ["one", "one", "two", "three", "queued"]) {
    ctx.fwThreadMedia.append(main, "output/" + name + ".png", name);
  }
  await tick();
  const images = [...main.querySelectorAll("img")];
  assert.equal(calls.length, 3);
  ctx.saveMainConsoleSnapshot();
  const other = ctx.document.createElement("article");
  stream.replaceChildren(other);
  await ctx.fwThreadMedia.t3Attachments(other, ["a", "b", "c", "d"].map(id => ({ type: "image", id })));
  await tick();
  assert.equal(calls.length, 6);
  assert.ok(calls.slice(0, 3).every(c => c.signal.aborted));
  calls[3].finished = true;
  calls[3].body.resolve("visible");
  await tick();
  assert.equal(calls.length, 7);
  assert.match(other.querySelector("img").src, /^blob:visible/);
  ctx.restoreMainConsoleView();
  await tick();
  assert.ok(calls.slice(4, 7).every(c => c.signal.aborted));
  assert.deepEqual(revoked, blobs);
  assert.equal(calls.length, 10);
  assert.deepEqual(calls.slice(7).map(c => c.url), calls.slice(0, 3).map(c => c.url));
  for (const c of calls.slice(0, 7)) c.body.resolve("stale");
  await tick();
  assert.equal(blobs.length, 1);
  assert.equal(calls.length, 10);
  for (let i = 7; i < 11; i++) {
    calls[i].finished = true;
    calls[i].body.resolve("fresh");
    await tick();
  }
  assert.equal(calls.length, 11);
  assert.equal(peak, 3);
  assert.deepEqual([...stream.querySelectorAll("img")], images);
  for (const image of images) {
    assert.match(image.src, /^blob:fresh/);
    image.dispatchEvent(new ctx.Event("load"));
  }
  assert.deepEqual(revoked, blobs.slice(0, 1));
  ctx.__fwSavedMainConsoleHtml = "";
  stream.replaceChildren();
  await tick();
  assert.deepEqual(revoked, blobs);
  assert.deepEqual(timers, []);
});

test("same-origin images yield only the slots needed by another thread", async t => {
  const { ctx, stream, requests } = await consoleView(t);
  ctx.fwPrivateFetch.hasBearer = () => false;
  const errors = [];
  ctx.addEventListener("error", e => errors.push(e.message));
  const main = ctx.document.createElement("article");
  main.className = "orch-entry";
  stream.append(main);
  for (const path of ["a.png", "b.png", "c.png"]) ctx.fwThreadMedia.append(main, path, path);
  const discarded = ctx.document.createElement("article");
  stream.append(discarded);
  ctx.fwThreadMedia.append(discarded, "queued.png", "queued");
  discarded.remove();
  await tick();
  assert.deepEqual(errors, []);
  assert.equal(discarded.querySelectorAll("img[src]").length, 0);
  ctx.saveMainConsoleSnapshot();
  const other = ctx.document.createElement("article");
  stream.replaceChildren(other);
  ctx.fwThreadMedia.append(other, "view.png", "view");
  await tick();
  assert.match(other.querySelector("img").src, /view\.png$/);
  assert.equal(main.querySelectorAll("img[src]").length, 2);
  ctx.restoreMainConsoleView();
  await tick();
  assert.equal(main.querySelectorAll("img[src]").length, 3);
  assert.equal(other.querySelectorAll("img[src]").length, 0);
  assert.equal(discarded.querySelectorAll("img[src]").length, 0);
  assert.deepEqual(requests, []);
});

test("an already queued image starts when Main detaches, even before old headers arrive", async t => {
  const { ctx, stream, requests, revoked } = await consoleView(t);
  const headers = Promise.withResolvers(), signals = [];
  const send = ctx.fwPrivateFetch;
  ctx.fwPrivateFetch = Object.assign((url, options) => {
    signals.push(options.signal);
    return signals.length <= 3 ? headers.promise : send(url, options);
  }, { hasBearer: () => true });
  const main = ctx.document.createElement("article");
  main.className = "orch-entry";
  stream.append(main);
  for (const path of ["a.png", "b.png", "c.png"]) ctx.fwThreadMedia.append(main, path, path);
  ctx.saveMainConsoleSnapshot();
  const other = ctx.document.createElement("article");
  stream.append(other);
  await ctx.fwThreadMedia.t3Attachments(other, [{ type: "image", id: "pic_1" }]);
  await tick();
  assert.equal(signals.length, 3);
  main.remove();
  await tick();
  assert.equal(signals.length, 4);
  assert.equal(signals.filter(signal => signal.aborted).length, 1);
  assert.equal(requests.length, 1);
  let bodies = 0;
  headers.resolve({ ok: true, headers: { get: () => "image/png" }, blob: () => ++bodies });
  await tick();
  assert.equal(bodies, 2);
  ctx.__fwSavedMainConsoleHtml = "";
  stream.replaceChildren();
  await tick();
  assert.equal(revoked.length, 3);
});

test("return to Main keeps a decoded private image, its zoom handler and the original reply controls", async t => {
  const { ctx, stream, requests, revoked } = await consoleView(t);
  const row = ctx.document.createElement("article");
  row.className = "orch-entry is-assistant";
  const body = ctx.document.createElement("div");
  body.className = "fw-md";
  row.append(body);
  stream.append(row);
  ctx.fwRenderRichText(body, "![chart](C:/out/chart.png)");
  await tick();
  const thumb = row.querySelector(".fw-media-thumb"), image = thumb.querySelector("img");
  image.dispatchEvent(new ctx.Event("load"));
  assert.deepEqual(revoked, []);
  const toggle = row.querySelector(".reply-toggle");
  for (const id of ["fwMainConsoleLiveFeed", "fwOrchWorkingBubble"]) {
    const transient = ctx.document.createElement("div");
    transient.id = id;
    stream.append(transient);
  }
  ctx.saveMainConsoleSnapshot();
  stream.textContent = "Other thread";
  await tick();
  ctx.restoreMainConsoleView();
  await tick();
  assert.deepEqual([...stream.children], [row]);
  assert.equal(stream.querySelector("img"), image);
  assert.equal(stream.querySelector(".reply-toggle"), toggle);
  assert.equal(stream.querySelectorAll(".reply-toggle").length, 1);
  toggle.click();
  assert.equal(body.hidden, true);
  toggle.click();
  thumb.click();
  const dialog = ctx.document.querySelector("dialog[open]");
  assert.equal(dialog.querySelector("img"), image);
  dialog.close();
  assert.equal(thumb.querySelector("img"), image);
  assert.equal(requests.length, 1);
});

test("T3 and native previews follow disclosure, retain zoom on text polls and keep thread actions separate", async t => {
  const { ctx, stream, requests, opened, render } = await consoleView(t);
  const reply = { id: "o", text: "First ![scene](C:/out/one.png)", attachments: [{ type: "image", id: "pic_1" }] };
  ctx.t3Snapshot.push({ id: "a", recent_outputs: [reply] });
  const native = { role: "assistant", id: "m", content: "See [render](/tmp/shot.webp)" };
  ctx.allThreads.push({ id: "b", messages: [native] });
  render();
  await tick();
  const [t3, local] = stream.querySelectorAll(".orch-feed-output");
  const images = [...stream.querySelectorAll("img")];
  assert.equal(images.length, 3);
  assert.equal(stream.querySelector("button button"), null);
  assert.equal(t3.querySelector(".orch-feed-body").textContent, "First");
  assert.equal(local.querySelector(".orch-feed-body").textContent, "See");
  assert.ok(requests.includes("/v1/media/local?path=C%3A%2Fout%2Fone.png"));
  assert.ok(requests.includes("/v1/media/local?path=%2Ftmp%2Fshot.webp"));
  images.forEach(image => image.dispatchEvent(new ctx.Event("load")));
  reply.text += " changed";
  native.content = "Updated [render](/tmp/shot.webp)";
  render();
  await tick();
  assert.equal(requests.length, 3);
  assert.deepEqual([...stream.querySelectorAll("img")], images);
  assert.match(local.querySelector(".orch-feed-body").textContent, /Updated/);
  for (const row of [t3, local]) {
    const toggle = row.querySelector(".reply-toggle");
    toggle.click();
    assert.equal(toggle.getAttribute("aria-expanded"), "false");
    for (const el of row.querySelectorAll(".fw-media-thumb, .fw-media-download, .orch-feed-body")) {
      assert.equal(el.closest("[hidden]").id, toggle.getAttribute("aria-controls"));
    }
    assert.equal(row.firstElementChild.closest("[hidden]"), null);
    toggle.click();
    const thumb = row.querySelector(".fw-media-thumb");
    assert.equal(thumb.closest("[hidden]"), null);
    thumb.click();
    ctx.document.querySelector("dialog[open]").close();
  }
  assert.deepEqual(opened, []);
  t3.firstElementChild.click();
  local.querySelector(".orch-feed-body").click();
  assert.deepEqual(opened, ["t3:a", "b"]);
  reply.text = "New ![image](output/two.png)";
  render();
  await tick();
  assert.equal(requests.length, 4);
  assert.equal(requests.at(-1), "/v1/media/local?path=output%2Ftwo.png");
  assert.equal(t3.querySelectorAll("img")[1], images[1]);
});

test("finished native output uses the same local validation and leaves remote, traversal and fenced examples inert", async t => {
  const { ctx, stream, requests } = await consoleView(t);
  ctx.__fwRecordFinishedThread({ threadId: "done", reply: [
    "Output directory: C:/renders", "![chart](chart.png)", "- Attached file: view.webp", "![remote](https://example.com/image.png)",
    "![escape](../escape.png)", "```", "![example](/tmp/example.png)", "```"
  ].join("\n") });
  await tick();
  assert.deepEqual(requests, ["/v1/media/local?path=C%3A%2Frenders%2Fchart.png", "/v1/media/local?path=C%3A%2Frenders%2Fview.webp"]);
  const row = stream.querySelector(".orch-feed-finished");
  assert.equal(row.querySelectorAll("img").length, 2);
  assert.equal(row.querySelector("button button"), null);
  assert.match(row.textContent, /example\.png/);
});

test("adding and removing a Markdown image keeps the original disclosure and neighboring attachment", async t => {
  const { ctx, stream, requests, render } = await consoleView(t);
  const native = { role: "assistant", id: "m", content: "Still preparing" };
  ctx.allThreads.push({ id: "b", messages: [native] });
  ctx.t3Snapshot.push({ id: "a", recent_outputs: [{ id: "o", attachments: [{ type: "image", id: "pic_1" }] }] });
  render();
  await tick();
  const [t3, local] = stream.querySelectorAll(".orch-feed-output");
  const image = t3.querySelector("img"), toggle = local.querySelector(".reply-toggle");
  toggle.click();
  native.content = "Ready ![result](output/result.png)";
  render();
  await tick();
  assert.equal(stream.querySelectorAll(".orch-feed-output")[1], local);
  assert.equal(local.querySelector(".reply-toggle"), toggle);
  assert.equal(local.querySelector("img").closest("[hidden]").id, toggle.getAttribute("aria-controls"));
  toggle.click();
  assert.equal(local.querySelector("img").closest("[hidden]"), null);
  native.content = "Done";
  render();
  await tick();
  assert.equal(local.querySelector("img"), null);
  assert.equal(local.querySelector(".orch-feed-body").textContent, "Done");
  assert.equal(stream.querySelector("img"), image);
  assert.equal(requests.length, 2);
});

test("a clipped daemon response mounts hidden image references without fetching history", async t => {
  const { ctx, stream, requests, render } = await consoleView(t);
  const t3 = "/v1/integrations/t3/attachments/";
  const managed = "/v1/media/local?path=" + encodeURIComponent("media/report.png");
  const reply = { id: "short", text: "x".repeat(1200), image_refs: [
    t3 + "image_1", managed, t3 + "image_1", "https://example.org/path.png",
    "/v1/media/local?path=C%3A%2Fprivate.png", t3 + "bad?id", "C:/not-shown.png",
  ] };
  ctx.t3Snapshot.push({ id: "thread", recent_outputs: [reply] });
  render();
  await tick();
  assert.deepEqual(requests.slice().sort(), [t3 + "image_1", managed].sort());
  assert.equal(stream.querySelectorAll("img").length, 2);
  const first = stream.querySelector("img");
  render();
  await tick();
  assert.equal(stream.querySelector("img"), first);
  assert.equal(requests.length, 2);
  reply.image_refs = [t3 + "image_2"];
  reply.text = "";
  render();
  await tick();
  assert.equal(stream.querySelectorAll("img").length, 1);
  assert.equal(requests.at(-1), t3 + "image_2");
});

test("extensionless private T3 Markdown appears once and fenced examples stay text", async t => {
  const { ctx, stream, requests, render } = await consoleView(t);
  const prefix = "/v1/integrations/t3/attachments/";
  const text = "![chart](" + prefix + "ok)\n```\n![example](" + prefix + "example)\n```";
  ctx.t3Snapshot.push({ id: "thread", recent_outputs: [{ id: "m", text }] });
  render();
  await tick();
  assert.equal(stream.querySelectorAll("img").length, 1);
  assert.deepEqual(requests, [prefix + "ok"]);
});

test("feed discovers images across and past the excerpt without a history read", async t => {
  const { ctx, stream, requests, render } = await consoleView(t);
  const prefix = "x".repeat(1190);
  const reply = { id: "o", text: prefix + " ![chart](output/chart.png)\n" + "hidden ".repeat(30) +
    "\nOutput directory: C:/renders\n- Attached file: later.webp\n```\n/tmp/example.png\n```" };
  ctx.t3Snapshot.push({ id: "a", recent_outputs: [reply] });
  const native = { role: "assistant", id: "m", content: "n".repeat(1300) + "\n/tmp/native.png" };
  ctx.allThreads.push({ id: "b", messages: [native] });
  ctx.__fwRecordFinishedThread({ threadId: "done", reply: "f".repeat(500) + "\n/tmp/finished.png" });
  render();
  await tick();
  const [remote, local] = stream.querySelectorAll(".orch-feed-output");
  const finished = stream.querySelector(".orch-feed-finished");
  for (const [row, selector, limit, count] of [
    [remote, ".orch-feed-body", 1200, 2], [local, ".orch-feed-body", 1200, 1],
    [finished, ".orch-feed-fin-body", 400, 1]
  ]) {
    const text = row.querySelector(selector).textContent;
    assert.ok(text.length <= limit && text.endsWith("\u2026"));
    assert.ok(!row.textContent.includes("hidden"));
    assert.equal(row.querySelectorAll("img").length, count);
  }
  assert.deepEqual(requests.sort(), ["C:/renders/later.webp", "output/chart.png", "/tmp/native.png", "/tmp/finished.png"]
    .map(path => "/v1/media/local?path=" + encodeURIComponent(path)).sort());
  const chart = remote.querySelector("img");
  reply.text = reply.text.replace("later.webp", "new.webp");
  native.content = "n".repeat(1300);
  render();
  await tick();
  assert.equal(requests.length, 5);
  assert.equal(requests.at(-1), "/v1/media/local?path=C%3A%2Frenders%2Fnew.webp");
  assert.equal(remote.querySelector("img"), chart);
  assert.equal(local.querySelector("img"), null);
});

test("structural feed changes retain matching images and isolate identical output IDs across threads", async t => {
  const { ctx, stream, requests, opened, render } = await consoleView(t);
  const reply = { id: "m", streaming: true, text: "![plot](/tmp/plot.png)", attachments: [{ type: "image", id: "pic_1" }] };
  const thread = { id: "a", recent_outputs: [reply] };
  ctx.t3Snapshot.push(thread);
  render();
  await tick();
  const images = [...stream.querySelectorAll("img")];
  assert.equal(images.length, 2);
  images.forEach(image => image.dispatchEvent(new ctx.Event("load")));
  reply.streaming = false;
  ctx.t3Snapshot.unshift({ id: "b", recent_outputs: [{ id: "m", text: "New" }] });
  render();
  await tick();
  const rows = () => stream.querySelectorAll(".orch-feed-output");
  assert.equal(rows()[0].querySelector("img"), null);
  assert.equal(rows()[1].querySelectorAll("img").length, 2);
  images.forEach((image, i) => assert.equal(rows()[1].querySelectorAll("img")[i], image));
  assert.equal(requests.length, 2);
  assert.equal(rows()[1].querySelector(".reply-toggle").disabled, false);
  reply.attachments.push({ type: "image", id: "pic_2" });
  render();
  await tick();
  assert.equal(rows()[1].querySelectorAll("img").length, 3);
  images.forEach((image, i) => assert.equal(rows()[1].querySelectorAll("img")[i], image));
  assert.equal(requests.length, 3);
  ctx.t3Snapshot.splice(0, 2, { ...thread, id: "c" });
  render();
  await tick();
  assert.ok([...stream.querySelectorAll("img")].every(image => !images.includes(image)));
  rows()[0].firstElementChild.click();
  assert.deepEqual(opened, ["t3:c"]);
});

test("a delayed attachment cannot cross threads with colliding composite output IDs", async t => {
  const { ctx, stream, requests, opened, render } = await consoleView(t);
  const send = ctx.fwPrivateFetch;
  const delayed = Promise.withResolvers();
  let signal;
  ctx.fwPrivateFetch = Object.assign((url, options) => {
    if (signal) return send(url, options);
    signal = options.signal;
    return delayed.promise;
  }, { hasBearer: send.hasBearer });
  const attachments = [{ type: "image", id: "shared" }];
  ctx.t3Snapshot = [{ id: "a:b", title: "Reply", recent_outputs: [{ id: "c", attachments }] }];
  render();
  await tick();
  const old = stream.querySelector(".orch-feed-output");
  assert.equal(requests.length, 0);
  assert.equal(signal.aborted, false);
  ctx.t3Snapshot = [{ id: "a", title: "Reply", recent_outputs: [{ id: "b:c", attachments }] }];
  render();
  await tick();
  const image = stream.querySelector("img");
  assert.equal(image.src, "blob:preview-1");
  assert.equal(signal.aborted, true);
  assert.equal(old.isConnected, false);
  stream.querySelector(".orch-feed-output button").click();
  assert.deepEqual(opened, ["t3:a"]);
  let reads = 0;
  delayed.resolve({ ok: true, headers: { get: () => "image/png" }, blob: () => ++reads });
  await tick();
  assert.equal(stream.querySelectorAll("img").length, 1);
  assert.equal(stream.querySelector("img"), image);
  assert.equal(requests.length, 1);
  assert.equal(reads, 0);
});

test("feed previewToken keeps retrying or failed images mounted instead of collapsing to raw markdown", async t => {
  const { ctx, stream, render } = await consoleView(t);
  ctx.fwPrivateFetch = Object.assign(async () => ({ ok: false, status: 403 }), { hasBearer: () => true });
  ctx.allThreads.push({ id: "b", messages: [{ role: "assistant", id: "m", content: "See ![shot](output/fail.png)" }] });
  render();
  await tick();
  const row = stream.querySelector(".orch-feed-output");
  assert.ok(row.querySelector(".fw-media-retry"));
  assert.doesNotMatch(row.textContent, /!\[shot\]/);
  // Re-rendering with updated text must keep the mounted retry button rather than collapsing to markdown.
  ctx.allThreads[0].messages[0].content = "Updated ![shot](output/fail.png)";
  render();
  await tick();
  assert.ok(row.querySelector(".fw-media-retry"));
  assert.doesNotMatch(row.textContent, /!\[shot\]/);
});
