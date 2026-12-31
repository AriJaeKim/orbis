const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { section, activeReceipt, mountComposer } = require("./steer_queue_fixture.cjs");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");

const settle = () => new Promise(resolve => setImmediate(resolve));

// Answers each steer with `reply(body)` and records the bubbles on the timeline.
function steerHarness(reply, settings) {
  const m = mountComposer({ savedMode: "queue", ...settings });
  const requests = [], bubbles = [];
  m.ctx.addEntry = (_kind, _label, text) => {
    const bubble = { text, steerStateEl: { textContent: "" }, row: { remove: () => { bubble.reverted = true; } } };
    bubbles.push(bubble);
    return bubble;
  };
  m.ctx.fetch = async (url, init) => {
    const body = JSON.parse(init.body);
    requests.push({ url, ...body });
    const { status = 200, data } = reply(body);
    return { ok: status === 200, status, json: async () => data };
  };
  return { ...m, requests, bubbles };
}
function press(m, extra = {}) {
  const ev = { type: "keydown", key: "Enter", ctrlKey: true, defaultPrevented: false, stopped: false,
    preventDefault() { this.defaultPrevented = true; }, stopImmediatePropagation() { this.stopped = true; }, ...extra };
  for (const l of m.draft.listeners.keydown || []) if (l.capture && !ev.stopped) l.fn(ev);
  return ev;
}

test("Steer stays available during a run and shows what the daemon reported", async () => {
  for (const [delivered_mode, label] of [["steered", /^Steered$/], ["queued", /^Queued/]]) {
    const m = steerHarness(body => ({ data: { ...activeReceipt(body), delivered_mode } }));
    assert.equal(m.draft.disabled, false);
    m.setDraft("Use the smaller fix");
    assert.ok(!m.altBtn.hidden);
    assert.match(m.altBtn.textContent, /Steer now/);
    m.altBtn.click();
    await settle();
    assert.equal(m.requests.length, 1);
    assert.equal(m.requests[0].url, "/v1/prompt/steer");
    assert.equal(m.requests[0].message, "Use the smaller fix");
    assert.match(m.bubbles[0].steerStateEl.textContent, label);
    assert.equal(m.bubbles[0].reverted, undefined);
    assert.equal(m.draft.value, "");
  }
});

test("a queued steer becomes Steered only when the running turn accepts it", async () => {
  const m = steerHarness(body => ({ data: { ...activeReceipt(body), delivered_mode: "queued" } }));
  m.setDraft("Check the logs");
  m.altBtn.click();
  await settle();
  const labels = [...m.win.__fwWorkingTurn.steerLabels.values()];
  assert.match(m.bubbles[0].steerStateEl.textContent, /^Queued/);
  labels[0]("Steered");
  assert.equal(m.bubbles[0].steerStateEl.textContent, "Steered");
});

test("Ctrl+Enter and Cmd+Enter steer in Queue mode, other keys keep their meaning", async () => {
  for (const keys of [{}, { ctrlKey: false, metaKey: true }]) {
    const m = steerHarness(body => ({ data: activeReceipt(body) }));
    m.setDraft("Steer this");
    assert.equal(press(m, keys).stopped, true);
    await settle();
    assert.equal(m.requests.length, 1);
  }
  const m = steerHarness(body => ({ data: activeReceipt(body) }));
  m.setDraft("Leave this");
  for (const keys of [{ ctrlKey: false }, { shiftKey: true }, { isComposing: true }, { key: "a" }]) {
    assert.equal(press(m, keys).stopped, false);
  }
  assert.equal(press(m, { repeat: true }).stopped, true);
  m.setAttachments([{ name: "photo.png" }]);
  assert.equal(press(m).stopped, false);
  assert.equal(m.requests.length, 0);
  const idle = steerHarness(() => assert.fail("Idle sends start a turn"), { running: false });
  idle.setDraft("Start");
  assert.equal(press(idle).stopped, false);
});

test("a refused steer reverts the bubble, keeps the words and says why", async () => {
  for (const [status, code, reason] of [
    [503, "estop_active", /emergency stop is on/i], [503, "estop_unavailable", /could not check the emergency stop/i],
    [409, "no_active_prompt", /kept in composer/i], [413, "too_large", /too large/i],
  ]) {
    const m = steerHarness(() => ({ status, data: { ok: false, error: { code } } }));
    m.setDraft("Keep me");
    m.altBtn.click();
    await settle();
    assert.equal(m.bubbles[0].reverted, true, code);
    assert.match(m.calls.toasts.at(-1), /^Steer failed/);
    assert.match(m.calls.toasts.at(-1), reason);
    assert.equal(m.draft.value, "Keep me");
    assert.equal(m.storedItems().length, 0);
  }
});

test("a lost steer response is reported as unknown, never as failed or steered", async () => {
  const m = steerHarness(() => ({ status: 502, data: null }));
  m.setDraft("Maybe sent");
  m.altBtn.click();
  await settle();
  assert.equal(m.bubbles[0].reverted, undefined);
  assert.match(m.bubbles[0].steerStateEl.textContent, /Delivery unknown/);
  assert.match(m.calls.toasts.at(-1), /Delivery unknown/);
});

test("a running T3 thread offers Steer and Queue without a native turn", () => {
  const m = mountComposer({ running: false });
  const sent = [];
  m.win.__fwCurrentT3 = () => ({ id: "one" });
  m.win.__fwT3RunningHere = () => true;
  m.win.__fwSendT3 = mode => sent.push(mode);
  m.setDraft("Look at the test");
  assert.equal(m.bar.hidden, false);
  assert.match(m.altBtn.textContent, /Steer now/);
  m.altBtn.click();
  assert.equal(press(m).stopped, true);
  assert.deepEqual(sent, ["steer", "steer"]);
  m.win.__fwT3RunningHere = () => false;
  m.win.__fwSteerQueue.render();
  assert.equal(m.bar.hidden, true);
  assert.equal(press(m).stopped, false);

  const steering = mountComposer({ running: false, savedMode: "steer" });
  steering.win.__fwT3RunningHere = () => true;
  steering.win.__fwSendT3 = mode => sent.push(mode);
  steering.setDraft("Later");
  assert.equal(steering.altBtn.textContent, "Queue instead");
  steering.altBtn.click();
  assert.equal(sent.at(-1), "queue");
});

// Runs the real T3 reply path and badge painter against a DOM.
function t3Harness(respond) {
  const { window } = new JSDOM("<main id='stream'></main>");
  const { document } = window;
  const stream = document.querySelector("#stream");
  const chat = { id: "one", path: "/t3/one", snapshot: "x", messages: [{ message_id: "m1", role: "user", content: "Same" }] };
  const posts = [], alerts = [], toasts = [];
  const user = (id, text) => {
    const row = document.createElement("article");
    row.className = "orch-entry";
    row.dataset.kind = "user";
    row.dataset.replyId = id;
    row.textContent = text;
    return row;
  };
  stream.append(user("m1", "Same"));
  Object.assign(window, { __fwCreateChatEntry: (_s, _k, _l, text) => user("", text),
    alert: text => alerts.push(text), showToast: text => toasts.push(text) });
  const ctx = vm.createContext({ window, document, chat, crypto: require("node:crypto").webcrypto, TextEncoder,
    AbortSignal, T3_SEND_TIMEOUT_MS: 1000, sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    currentT3: () => chat, srcTagEl: {}, refreshNativeT3() {}, activeChatStream: () => stream, normStatus: w => w.status,
    isRunningStatus: s => s === "running", t3Request: async (_url, body) => { posts.push(body); return respond(stream); } });
  vm.runInContext(readFileSync(join(__dirname, "../web/assets/t3_sent_badges.js"), "utf8"), ctx);
  vm.runInContext(section("window.__fwCurrentT3 = currentT3;", "const adhocViewKey ="), ctx);
  const badges = () => [...stream.querySelectorAll('[data-t3-sent="badge"]')].map(el => el.textContent);
  return { window, stream, chat, posts, alerts, toasts, user, badges };
}

test("T3 messages appear at once and take the badge T3 reported", async () => {
  for (const [delivered_mode, label] of [["steered", "Steered"], ["queued", "Queued"], ["started", "Started"]]) {
    let during;
    const h = t3Harness(stream => {
      during = stream.lastElementChild.textContent;
      return { accepted: true, source: "t3", thread_id: "one", delivery: delivered_mode, delivered_mode };
    });
    assert.equal(await h.window.__fwReplyT3(h.chat, "Same", [], "steer"), true);
    assert.equal(h.posts[0].mode, "steer");
    assert.equal(during, "SameSending…");
    assert.deepEqual(h.badges(), [label]);
    assert.equal(h.stream.children.length, 2);

    // History returns the message under its own id. The older identical row stays plain.
    h.chat.messages.push({ message_id: "m2", role: "user", content: "Same" });
    h.stream.append(h.user("m2", "Same"));
    h.window.fwT3Sent.paint(h.chat, h.stream);
    assert.deepEqual(h.badges(), [label]);
    assert.equal(h.stream.children.length, 2);
    assert.equal(h.stream.lastElementChild.dataset.replyId, "m2");
    assert.equal(h.stream.firstElementChild.textContent, "Same");
  }
});

test("an attachment-only T3 send never badges a message with text", async () => {
  const h = t3Harness(() => ({ accepted: true, source: "t3", thread_id: "one", delivery: "queued", delivered_mode: "queued" }));
  assert.equal(await h.window.__fwReplyT3(h.chat, "", [{ upload_id: "u1" }], "queue"), true);
  h.chat.messages.push({ message_id: "m2", role: "user", content: "Someone else" });
  h.stream.append(h.user("m2", "Someone else"));
  h.window.fwT3Sent.paint(h.chat, h.stream);
  assert.equal(h.stream.querySelector('[data-reply-id="m2"]').textContent, "Someone else");
  assert.equal(h.stream.lastElementChild.textContent, "AttachmentQueued");

  // Its own row returns with the image and no text.
  h.chat.messages.push({ message_id: "m3", role: "user", content: "", attachments: [{ url: "/a" }] });
  h.stream.append(h.user("m3", ""));
  h.window.fwT3Sent.paint(h.chat, h.stream);
  assert.deepEqual(h.badges(), ["Queued"]);
  assert.equal(h.stream.lastElementChild.dataset.replyId, "m3");
  assert.equal(h.stream.lastElementChild.textContent, "Queued");
});

test("a refused T3 send removes the bubble and explains the emergency stop", async () => {
  const h = t3Harness(() => { throw Object.assign(new Error("estop_active"), { status: 503 }); });
  assert.equal(await h.window.__fwReplyT3(h.chat, "Stop?", [], "steer"), false);
  assert.deepEqual(h.badges(), []);
  assert.equal(h.stream.children.length, 1);
  assert.match(h.alerts[0], /Emergency stop is on/);
  assert.deepEqual(h.toasts, []);
});

test("T3 running state follows the open thread's work", () => {
  const h = t3Harness(() => ({}));
  for (const [work, running] of [[undefined, false], [{ status: "idle" }, false], [{ openRun: true }, true], [{ status: "running" }, true]]) {
    h.chat.work = work;
    assert.equal(h.window.__fwT3RunningHere(), running);
  }
});

function t3Composer(savedMode = "steer", runtime_mode = "full-access") {
  const m = mountComposer({ running: false, savedMode });
  const chat = { id: "one", tail: { runtime_mode } };
  const posts = [];
  m.win.__fwCurrentT3 = () => chat;
  m.win.__fwT3RunningHere = () => true;
  m.win.__fwReplyT3 = async (_, message, files, mode) => {
    posts.push({ message, files, mode });
    return true;
  };
  vm.runInContext(section("async function sendT3Draft(", "window.__fwAttachmentsUploading ="), m.ctx);
  m.setDraft("Keep the draft");
  const banner = () => m.bar.children.find(el => "fwT3SteerFallback" in el.dataset);
  return { ...m, chat, posts, banner };
}

test("full-access hints and alternate action follow the selected mode and arriving history", async () => {
  for (const [mode, hint] of [
    ["steer", "Full-access T3 \u00b7 Steer unavailable (Queue works)"],
    ["auto", "Auto \u00b7 T3 queues on full-access"],
    ["queue", "Enter queues after this turn"]
  ]) {
    const m = t3Composer(mode, null);
    m.chat.tail.runtime_mode = "full-access";
    m.win.__fwSteerQueue.render();
    assert.equal(m.hint.textContent, hint);
    assert.equal(m.altBtn.hidden, mode === "queue");
    if (mode !== "queue") {
      assert.equal(m.altBtn.textContent, "Send as Queue");
      m.altBtn.click();
      await settle();
      assert.equal(m.posts[0].mode, "queue");
    }
  }
});

test("explicit Steer keeps text and attachments until Queue is confirmed", async () => {
  const m = t3Composer();
  const file = { upload_id: "upload" };
  m.setAttachments([file]);
  m.submit();
  await settle();
  assert.deepEqual(m.posts, []);
  const banner = m.banner();
  assert.equal(banner.hidden, false);
  assert.equal(banner.getAttribute("role"), "status");
  const [, queue, dismiss] = banner.children;
  dismiss.click();
  assert.equal(banner.hidden, true);
  assert.equal(press(m).stopped, true);
  assert.equal(banner.hidden, false);
  assert.deepEqual(m.posts, []);
  let confirm;
  m.win.__fwReplyT3 = (_, text, files, mode) => {
    m.posts.push({ text, files, mode });
    return new Promise(resolve => { confirm = resolve; });
  };
  queue.click();
  queue.click();
  assert.equal(queue.disabled, true);
  assert.equal(m.posts.length, 1);
  assert.equal(m.posts[0].mode, "queue");
  assert.equal(m.posts[0].files[0], file);
  confirm(false);
  await settle();
  assert.equal(queue.disabled, false);
  assert.equal(banner.hidden, false);
  assert.equal(m.draft.value, "Keep the draft");
  assert.equal(m.state.attachments[0], file);
  queue.click();
  confirm(true);
  await settle();
  assert.equal(banner.hidden, true);
  assert.equal(m.draft.value, "");
  assert.equal(m.state.attachments.length, 0);
});

test("Queue reads edited Chats text and restores the alternate button", async () => {
  const m = t3Composer();
  press(m);
  assert.equal(m.altBtn.hidden, true);
  m.setDraft("Edited");
  m.banner().children[1].click();
  await settle();
  assert.equal(m.posts[0].message, "Edited");
  assert.equal(m.altBtn.hidden, false);
});

test("clearing Chats dismisses the banner and a stale click sends nothing", () => {
  const m = t3Composer();
  press(m);
  const banner = m.banner();
  m.setDraft("  ");
  assert.equal(banner.hidden, true);
  assert.equal(m.altBtn.hidden, false);
  banner.children[1].click();
  assert.deepEqual(m.posts, []);
});

test("Queue excludes withdrawn uploads and dismisses on last attachment removal", async () => {
  const m = t3Composer();
  const keep = { upload_id: "keep" };
  m.setAttachments([{ upload_id: "withdrawn" }, keep]);
  press(m);
  m.setAttachments([keep]);
  m.banner().children[1].click();
  await settle();
  assert.deepEqual(Array.from(m.posts[0].files), [keep]);
  m.setAttachments([keep]);
  press(m);
  assert.equal(m.banner().hidden, false);
  m.setAttachments([]);
  assert.equal(m.banner().hidden, true);
});

function pendingChatsQueue(m) {
  m.setAttachments([{ upload_id: "delivered" }]);
  let finish;
  m.win.__fwReplyT3 = () => new Promise(resolve => { finish = resolve; });
  press(m);
  m.banner().children[1].click();
  return () => finish(true);
}

test("a late Queue receipt removes only the original thread's files", async () => {
  const m = t3Composer();
  const owner = { attachments: [] };
  m.win.__fwAttachmentDraft = () => owner;
  const finish = pendingChatsQueue(m);
  owner.attachments = m.state.attachments;
  m.win.__fwCurrentT3 = () => ({ id: "two", runtime_mode: "full-access" });
  m.win.__fwAttachmentDraft = () => m.state;
  m.setAttachments([{ upload_id: "other" }]);
  press(m);
  finish();
  await settle();
  assert.equal(owner.attachments.length, 0);
  assert.equal(m.state.attachments[0].upload_id, "other");
  assert.equal(m.banner().hidden, false);
  assert.equal(m.draft.value, "Keep the draft");
});

test("Orbit keeps its offer while Chats clears delivered text and files", async () => {
  const m = t3Composer();
  const finish = pendingChatsQueue(m);
  const orbit = { value: "Other draft" };
  const mount = m.ctx.document.createElement("div");
  m.ctx.$ = id => id === "orbitPrompterBar" ? mount : m.ctx.document.getElementById(id);
  await m.ctx.sendT3Draft(m.chat, orbit.value, [], [], "steer", orbit);
  assert.equal(m.altBtn.hidden, false);
  finish();
  await settle();
  assert.equal(m.draft.value, "");
  assert.equal(m.state.attachments.length, 0);
  assert.equal(mount.children[0].hidden, false);
  m.win.__fwReplyT3 = async () => true;
  await m.ctx.sendT3Draft(m.chat, "Chats", [], [m.draft], "queue");
  assert.equal(mount.children[0].hidden, false);
});

test("Queue confirms against the refreshed chat object", async () => {
  const m = t3Composer();
  press(m);
  const current = { ...m.chat };
  m.win.__fwCurrentT3 = () => current;
  let received;
  m.win.__fwReplyT3 = async chat => { received = chat; return true; };
  m.banner().children[1].click();
  await settle();
  assert.equal(received, current);
});

test("an earlier Queue receipt cannot dismiss a newer Steer on the same chat", async () => {
  const m = t3Composer();
  const finish = pendingChatsQueue(m);
  // Resubmitting identical text still creates a distinct banner.
  press(m);
  finish();
  await settle();
  assert.equal(m.state.attachments.length, 0);
  assert.equal(m.banner().hidden, false);
  assert.equal(m.banner().children[1].disabled, false);
  assert.equal(m.draft.value, "Keep the draft");
});

test("Orbit mounts by its input, reads live text and leaves Chats uploads alone", async () => {
  for (const retyped of [false, true]) {
    const m = t3Composer();
    const orbit = { value: "Original", fwRevision: 1 };
    const mount = m.ctx.document.createElement("div");
    const file = { upload_id: "chats-only" };
    m.setAttachments([file]);
    m.ctx.$ = id => id === "orbitPromptInput" ? orbit :
      id === "orbitPrompterBar" ? mount : m.ctx.document.getElementById(id);
    vm.runInContext(section("async function submitComposer(", 'if (!prompt) prompt = "Review the attached files."') + "}", m.ctx);
    assert.equal((await m.ctx.submitComposer(orbit.value)).ok, false);
    assert.equal(m.banner(), undefined);
    const banner = mount.children[0];
    assert.equal(banner.hidden, false);
    orbit.value = " Edited ";
    orbit.fwRevision++;
    let confirm;
    m.win.__fwReplyT3 = (chat, text, files, mode) => {
      m.posts.push({ id: chat.id, text, files: Array.from(files), mode });
      return new Promise(resolve => { confirm = resolve; });
    };
    banner.children[1].click();
    assert.deepEqual(m.posts, [{ id: "one", text: "Edited", files: [], mode: "queue" }]);
    if (retyped) orbit.fwRevision++;
    confirm(true);
    await settle();
    assert.equal(orbit.value, retyped ? " Edited " : "");
    assert.equal(m.draft.value, "Keep the draft");
    assert.deepEqual(m.state.attachments, [file]);
    assert.equal(banner.hidden, true);
    press(m);
    assert.equal(m.bar.id, "fwSteerQueueBar");
    assert.equal(m.banner(), banner);
    banner.children[2].click();
    assert.equal(m.altBtn.hidden, false);
  }
});

test("empty Steer skips the banner and attachment-only Steer accepts a refreshed chat ID", async () => {
  const m = t3Composer();
  m.setDraft("   ");
  m.submit();
  press(m);
  await settle();
  assert.equal(m.banner(), undefined);
  assert.deepEqual(m.posts, []);
  m.setAttachments([{ upload_id: "only" }]);
  press(m);
  assert.equal(m.banner().hidden, false);
  m.win.__fwSteerQueue.clearT3QueueFallback({ id: "two" });
  assert.equal(m.banner().hidden, false);
  m.win.__fwSteerQueue.clearT3QueueFallback({ id: "one" });
  assert.equal(m.banner().hidden, true);
});

test("a stale Queue action cannot send to a different thread", () => {
  for (const event of [true, false]) {
    const m = t3Composer("auto");
    press(m, { ctrlKey: false, metaKey: true });
    const banner = m.banner();
    m.win.__fwCurrentT3 = () => ({ id: "two" });
    if (event) m.win.dispatchEvent({ type: "fw:active-thread-changed" });
    banner.children[1].click();
    assert.equal(banner.hidden, true);
    assert.deepEqual(m.posts, []);
    assert.equal(m.draft.value, "Keep the draft");
  }
});

test("ordinary and legacy T3 threads still steer with Ctrl+Enter", async () => {
  for (const mode of ["auto", "approval-required", "auto-accept-edits", null]) {
    const m = t3Composer("queue", mode);
    assert.match(m.altBtn.textContent, /Steer now/);
    press(m);
    await settle();
    assert.equal(m.posts[0].mode, "steer");
    assert.equal(m.banner(), undefined);
  }
});
