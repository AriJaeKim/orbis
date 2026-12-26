"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();
const tick = () => new Promise(resolve => setImmediate(resolve));

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return html.slice(i, j);
}

function setup({ holdRead = false, holdDecode = false } = {}) {
  const posts = [], readers = [], images = [], released = [], notices = [];
  const state = { attachments: [], attachmentUploads: 0 };
  const send = { classList: { remove() {} }, setAttribute() {} };
  const window = { __fwActiveChatThreadId: "A", V1_ROUTES: { postAttachments: "/v1/attachments" },
    addEventListener(_, fn) { this.switchThread = fn; } };
  const ctx = vm.createContext({
    state, window, AbortController, send, draft: { value: "send text" }, stopInlineBtn: null,
    liveRunning: () => false, demoRunning: false, isTextLikeFile: () => false,
    showToast: msg => notices.push(msg), renderAttachments: () => ctx.syncRunningComposerButtons(),
    URL: { createObjectURL: f => "blob:" + f.name, revokeObjectURL: url => released.push(url) },
    FileReader: class {
      readAsDataURL() {
        readers.push(this);
        this.result = "data:image/jpeg;base64,QQ==";
        if (!holdRead) this.onload();
      }
    },
    Image: class { set src(_) { images.push(this); } },
    document: { createElement() {} },
    fetch: (url, init) => new Promise(resolve => {
      const { name } = JSON.parse(init.body);
      // Deliberately ignore abort. The worker must not need a response to move on.
      posts.push({ name, signal: init.signal, finish: () => resolve({
        ok: true, json: async () => ({ upload_id: "id-" + name })
      }) });
    })
  });
  vm.runInContext(section("function syncRunningComposerButtons()", "// `threadId` names the thread") +
    section("const attachmentDrafts =", "function renderAttachments(") +
    section("async function ingestAttachedFiles(", "// Composer Ask Clarifying Questions"), ctx);
  window.__fwSyncComposerButtons = ctx.syncRunningComposerButtons;
  const pick = (...names) => window.fwAttachFiles(names.map(name => ({
    name, type: "image/jpeg", size: holdDecode ? 1024 * 1024 : 32
  })));
  return { state, send, window, pick, remove: ctx.removeAttachments, posts, readers, images, released, notices };
}

for (const stage of ["read", "decode"]) {
  test("cancel during " + stage + " unlocks Send immediately and skips POST on late completion", async () => {
    const h = setup({ holdRead: stage === "read", holdDecode: stage === "decode" });
    const upload = h.pick("a.jpg");
    await tick();
    const [item] = h.state.attachments;
    assert.equal(item.previewUrl, "blob:a.jpg");
    assert.equal(h.send.disabled, true);
    const delayed = (stage === "read" ? h.readers : h.images)[0];
    assert.ok(delayed);
    h.remove([item]);
    assert.equal(h.send.disabled, false);
    assert.equal(h.state.attachmentUploads, 0);
    assert.equal(h.state.attachmentUploadProgress, null);
    assert.equal(await upload, 0);
    delayed.onload?.();
    await tick();
    assert.equal(h.posts.length, 0);
    assert.equal(h.state.attachments.length, 0);
    assert.deepEqual(h.notices, []);
    assert.deepEqual(h.released, ["blob:a.jpg"]);
  });
}

test("abort frees a worker, skips a removed queued photo and keeps selection order", async () => {
  const h = setup();
  const first = h.pick("a", "b", "c", "d");
  const second = h.pick("e", "f");
  assert.equal(h.state.attachmentUploads, 2);
  assert.deepEqual(h.state.attachments.map(i => i.name), ["a", "b", "c", "d", "e", "f"]);
  await tick();
  assert.deepEqual(h.posts.map(p => p.name), ["a", "b", "c"]);
  const [a, , , d] = h.state.attachments;
  h.remove([a, d]);
  assert.equal(h.posts[0].signal.aborted, true);
  await tick();
  assert.deepEqual(h.posts.map(p => p.name), ["a", "b", "c", "e"]);
  assert.equal(h.state.attachmentUploadProgress.total, 4);
  h.posts[3].finish();
  await tick();
  assert.equal(h.posts[4].name, "f");
  h.posts[4].finish();
  assert.equal(await second, 2);
  assert.equal(h.state.attachmentUploads, 1);
  assert.equal(h.send.disabled, true);
  h.posts[2].finish();
  h.posts[1].finish();
  assert.equal(await first, 2);
  assert.deepEqual(h.state.attachments.map(i => i.upload_id), ["id-b", "id-c", "id-e", "id-f"]);
  assert.equal(h.send.disabled, false);
  assert.equal(h.state.attachmentUploadProgress, null);
  h.window.__fwReleaseAttachments([a, d]);
  assert.deepEqual(h.released, ["blob:a", "blob:d"]);
});

test("a released draft cannot restore a late upload or clear another thread's gate", async () => {
  const h = setup();
  const uploadA = h.pick("a");
  await tick();
  const taken = h.window.__fwTakeComposerAttachments();
  const owner = h.window.__fwAttachmentDraft();
  h.window.__fwActiveChatThreadId = "B";
  h.window.switchThread();
  const uploadB = h.pick("b");
  await tick();
  h.window.__fwReleaseAttachments(taken);
  h.window.__fwReleaseAttachments(taken);
  assert.equal(h.posts[0].signal.aborted, true);
  assert.equal(await uploadA, 0);
  h.posts[0].finish();
  await tick();
  assert.equal(owner.attachmentUploads, 0);
  assert.equal(owner.attachments.length, 0);
  assert.equal(owner.attachmentUploadProgress, null);
  assert.equal(h.state.attachmentUploads, 1);
  assert.equal(h.send.disabled, true);
  assert.equal(h.state.attachments[0].name, "b");
  assert.deepEqual(h.released, ["blob:a"]);
  assert.deepEqual(h.notices, []);
  h.posts[1].finish();
  assert.equal(await uploadB, 1);
  assert.equal(h.send.disabled, false);
});

test("releasing the last detached preview refreshes Send without waiting for fetch", async () => {
  const h = setup();
  const upload = h.pick("a");
  await tick();
  const taken = h.window.__fwTakeComposerAttachments();
  assert.equal(h.send.disabled, true);
  h.window.__fwReleaseAttachments(taken);
  assert.equal(h.send.disabled, false);
  assert.equal(h.posts[0].signal.aborted, true);
  assert.equal(await upload, 0);
  assert.deepEqual(h.released, ["blob:a"]);
});

test("cancelling the last pending photo keeps completed items and ignores a late response", async () => {
  const h = setup();
  const upload = h.pick("done", "stuck");
  await tick();
  h.posts[0].finish();
  await tick();
  assert.equal(h.state.attachmentUploadProgress.completed, 1);
  assert.equal(h.send.disabled, true);
  h.remove([h.state.attachments[1]]);
  assert.equal(h.send.disabled, false);
  assert.equal(h.posts[1].signal.aborted, true);
  assert.equal(await upload, 1);
  const next = h.pick("new");
  await tick();
  h.posts[1].finish();
  await tick();
  assert.equal(h.send.disabled, true);
  assert.equal(h.state.attachmentUploadProgress.completed, 0);
  assert.equal(h.state.attachmentUploadProgress.total, 1);
  assert.deepEqual(h.state.attachments.map(i => i.name), ["done", "new"]);
  h.posts[2].finish();
  assert.equal(await next, 1);
  assert.deepEqual(h.released, ["blob:stuck"]);
});

test("releasing a queued pick settles only that pick and leaves no pending chips", async () => {
  const h = setup();
  const running = h.pick("a", "b", "c");
  const waiting = h.pick("d", "e");
  await tick();
  h.window.__fwReleaseAttachments(h.state.attachments.slice(3));
  assert.equal(await waiting, 0);
  assert.deepEqual(h.state.attachments.map(i => i.name), ["a", "b", "c"]);
  assert.equal(h.state.attachmentUploads, 1);
  assert.equal(h.state.attachmentUploadProgress.total, 3);
  assert.equal(h.send.disabled, true);
  h.posts.forEach(post => post.finish());
  assert.equal(await running, 3);
  assert.equal(h.posts.length, 3);
  assert.deepEqual(h.released, ["blob:d", "blob:e"]);
});
