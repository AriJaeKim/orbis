const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { html, section, makeEl, activeReceipt, mountComposer, nativeQueue } = require("./steer_queue_fixture.cjs");

test("native follow-ups keep each enqueue route and pause FIFO until the original controls are restored", async () => {
  const m = nativeQueue();
  m.setDraft("first");
  m.submit();
  const route = m.win.__fwComposerSnapshot(true).route;
  m.state.clarify = true;
  m.setDraft("second");
  m.submit();
  const [first, second] = m.storedItems();
  assert.equal(first.intent.route, route);
  assert.notEqual(first.intent.route, second.intent.route);
  assert.equal(m.qList.children[1].children[1].children[0].disabled, true);
  m.ctx.running = false;
  await m.queue.tryDrain();
  assert.equal(m.qResume.hidden, false);
  m.state.clarify = false;
  for (const [owner, key] of [[m.fields, "composerFamily"], [m.fields, "composerModel"],
    [m.fields, "composerEffort"], [m.state.delegation, "agentCount"], [m.state.delegation, "mode"]]) {
    const original = owner[key];
    owner[key] = "changed";
    m.qResume.click();
    await m.fireTimers();
    assert.equal(m.calls.dispatches.length, 0, key);
    owner[key] = original;
  }
  m.qResume.click();
  await m.fireTimers();
  assert.deepEqual(m.calls.dispatches.map(d => d.text), ["first"]);
  assert.equal(m.calls.dispatches[0].opts.targetThreadId, "t1");
  assert.equal(m.calls.dispatches[0].opts.route, route);
  await m.fireTimers();
  await m.queue.tryDrain();
  assert.deepEqual(m.storedItems().map(i => i.id), [second.id]);
  m.state.clarify = true;
  m.qResume.click();
  await m.fireTimers();
  await m.queue.tryDrain();
  assert.deepEqual(m.calls.dispatches.map(d => d.text), ["first", "second"]);
});

test("30 thread queues drain independently and preserve FIFO across navigation and rerenders", async () => {
  const m = nativeQueue({ running: false });
  const keys = Array.from({ length: 30 }, (_, i) => "t" + i);
  const pending = new Map();
  const sent = [];
  m.win.__fwOrchDispatchPrompt = (text, { targetThreadId, promptId }) => {
    sent.push([targetThreadId, text]);
    const receipt = { ok: true, thread_id: targetThreadId, prompt_id: promptId };
    if (text === "second") return receipt;
    const gate = Promise.withResolvers();
    pending.set(targetThreadId, () => gate.resolve(receipt));
    return gate.promise;
  };
  for (const key of keys) {
    m.win.__fwActiveChatThreadId = key;
    m.queue.addFollowUp(key, "first");
    m.queue.addFollowUp(key, "second");
    m.queue.onStateChange();
  }
  for (const key of keys) {
    m.win.__fwActiveChatThreadId = key;
    m.queue.render();
    m.queue.onStateChange();
  }
  assert.deepEqual(sent, keys.map(key => [key, "first"]));
  for (const key of keys.toReversed()) {
    const before = sent.length;
    pending.get(key)();
    await new Promise(setImmediate);
    m.win.__fwActiveChatThreadId = key;
    await m.queue.tryDrain();
    assert.equal(sent.length, before, "wait for this thread's settle timer");
    await m.fireTimers();
    await m.queue.tryDrain();
    assert.equal(sent.length, before + 1);
  }
  assert.deepEqual(sent.slice(keys.length), keys.toReversed().map(key => [key, "second"]));
  assert.equal(m.storedRaw(), "");
});

test("a pending Ad-Hoc status check survives rerender and releases after navigation", async () => {
  const m = nativeQueue({ running: false, thread: "adhoc_1" });
  const status = Promise.withResolvers();
  let probes = 0;
  m.ctx.fetch = () => { probes++; return status.promise; };
  m.queue.addFollowUp("adhoc_1", "note", { sideId: "note1" });
  const first = m.queue.tryDrain();
  m.queue.onStateChange();
  assert.equal(probes, 1);
  m.win.__fwActiveChatThreadId = "t2";
  status.resolve({ ok: true, json: async () => ({ ok: true, thread: { id: "adhoc_1", status: "completed" } }) });
  await first;
  assert.equal(m.calls.dispatches.length, 0);
  await m.fireTimers();
  m.win.__fwActiveChatThreadId = "adhoc_1";
  await m.queue.tryDrain();
  assert.equal(probes, 2);
  assert.deepEqual(m.calls.dispatches.map(d => d.text), ["note"]);
});

test("late native steer keeps the originating intent across a switch and reports queued, never sent", async () => {
  const m = nativeQueue({ savedMode: "steer" });
  const route = m.win.__fwComposerSnapshot(true).route;
  const label = {};
  m.ctx.addEntry = () => ({ steerStateEl: label });
  const response = Promise.withResolvers();
  m.ctx.fetch = async (_, opts) => opts.method ? response.promise : { ok: true, json: async () => ({ steers: [] }) };
  const pending = m.win.__fwOrchSteer("message", "request");
  m.win.__fwActiveChatThreadId = "t2";
  m.state.clarify = true;
  response.resolve({ ok: true, json: async () => ({ ok: true, delivery: "next_turn", steer: { id: "late", target_id: "p1", requestId: "request" } }) });
  await pending;
  assert.match(label.textContent, /queued/i);
  assert.doesNotMatch(label.textContent, /sent|steered/i);
  assert.deepEqual(m.storedItems()[0].intent, { thread: "t1", route });
  m.ctx.running = false;
  await m.queue.tryDrain();
  m.win.__fwActiveChatThreadId = "t1";
  await m.queue.tryDrain();
  assert.equal(m.calls.dispatches.length, 0);
});

test("native admission waits for acceptance and sweep recovers the original request settings", async () => {
  const m = nativeQueue();
  const label = {};
  const route = m.win.__fwComposerSnapshot(true).route;
  m.ctx.addEntry = (_, __, ___, opts) => ({ steerStateEl: Object.assign(label, { textContent: opts.steerState }) });
  const steer = { message: "hello", id: "s", target_id: "p1", requestId: "request" };
  m.ctx.fetch = async (_, opts) => ({ ok: true, json: async () => opts.method
    ? { ok: true, delivery: "active_turn", steer } : { steers: [steer] } });
  await m.win.__fwOrchSteer("hello", "request");
  assert.match(label.textContent, /waiting/i);
  m.state.delegation.enabled = false;
  await m.queue.sweep("p1", "t1");
  assert.equal(m.storedItems()[0].intent.route, route);
  m.ctx.running = false;
  await m.queue.tryDrain();
  assert.equal(m.calls.dispatches.length, 0);
});

test("unconfirmed native delivery blocks later messages through unrelated turn ends and reload", async () => {
  for (const result of [null, { ok: true, thread_id: "t2" }, { ok: true, prompt_id: "wrong" }, { ok: true, detached: true }]) {
    const m = nativeQueue();
    m.queue.addFollowUp("t1", "once");
    m.queue.addFollowUp("t1", "later");
    let attempts = 0;
    m.win.__fwOrchDispatchPrompt = async () => {
      attempts++;
      if (!result) throw Error("response lost");
      return result;
    };
    m.ctx.running = false;
    await m.queue.tryDrain();
    const ended = { type: "fw:orch-turn-ended", detail: { threadKey: "t1" } };
    m.win.dispatchEvent(ended);
    await m.fireTimers();
    await m.queue.tryDrain();
    assert.equal(attempts, 1);
    assert.deepEqual(m.storedItems().map(i => i.text), ["once", "later"]);
    const restored = nativeQueue({ running: false, initialQueue: JSON.parse(m.storedRaw()) });
    restored.win.dispatchEvent(ended);
    await restored.queue.tryDrain();
    assert.equal(restored.calls.dispatches.length, 0);
  }
});

test("late steers append in FIFO order and a converted head keeps its slot exactly once", async () => {
  const m = nativeQueue();
  m.queue.addFollowUp("t1", "first");
  m.queue.addFollowUp("t1", "second");
  const [head] = m.storedItems();
  m.ctx.fetch = async (_, opts) => ({ ok: true, json: async () => opts.method
    ? { ok: true, delivery: "next_turn", steer: { id: "converted", target_id: "p1", requestId: head.id } }
    : { steers: [] } });
  m.qList.children[0].children[1].children[0].click();
  await new Promise(setImmediate);
  await m.queue.sweep("p1", "t1", [
    { id: "converted", message: "first", requestId: head.id },
    { id: "another", message: "third", requestId: "other" }
  ]);
  assert.deepEqual(m.storedItems().map(i => i.text), ["first", "second", "third"]);
  assert.equal(m.storedItems()[0].steerId, "converted");
  assert.deepEqual(m.storedItems()[0].intent, head.intent);
});

test("a confirmed active steer removes only the matching head", async () => {
  const m = nativeQueue();
  m.queue.addFollowUp("t1", "first");
  m.queue.addFollowUp("t1", "second");
  const [, second] = m.storedItems();
  m.qList.children[0].children[1].children[0].click();
  await new Promise(setImmediate);
  assert.deepEqual(m.calls.steer, ["first"]);
  assert.deepEqual(m.storedItems(), [second]);
});

test("unconfirmed steer receipts pause the original head and never advance FIFO", async () => {
  for (const delivery of ["active_turn", "next_turn", undefined, "unknown"]) {
    const invalidFields = !delivery || delivery === "unknown" ? [{}] : [
      { target_id: undefined }, { target_id: "t1" }, { requestId: undefined },
      { requestId: "" }, { requestId: "another" }, { id: " " }, { id: 1 }
    ];
    for (const invalid of invalidFields) {
      const m = nativeQueue();
      m.queue.addFollowUp("t1", "first");
      m.queue.addFollowUp("t1", "second");
      const ids = m.storedItems().map(i => i.id);
      const label = {};
      m.ctx.addEntry = () => ({ steerStateEl: label });
      m.ctx.fetch = async (_, opts) => ({ ok: true, json: async () => ({
        ok: true, delivery, steer: { ...activeReceipt(JSON.parse(opts.body)).steer, ...invalid }
      }) });
      m.qList.children[0].children[1].children[0].click();
      await new Promise(setImmediate);
      assert.match(label.textContent, /unknown/i);
      assert.deepEqual(m.storedItems().map(i => i.id), ids);
      assert.equal(m.storedItems()[0].failed, true);
      assert.equal(JSON.parse(m.storedRaw()).threads.t1.paused, true);
      m.ctx.running = false;
      await m.queue.tryDrain();
      assert.equal(m.calls.dispatches.length, 0);
    }
  }
});

test("composer input callbacks cannot redirect a follow-up being enqueued", async () => {
  const m = nativeQueue();
  m.setDraft("stay on t1");
  m.draft.addEventListener("input", () => { m.win.__fwActiveChatThreadId = "t2"; });
  m.submit();
  assert.equal(m.storedItems()[0].intent.thread, "t1");
  m.ctx.running = false;
  await m.queue.tryDrain();
  assert.equal(m.calls.dispatches.length, 0);
});

test("preparing a second thread queues here without taking the global prompt", () => {
  const m = mountComposer({ savedMode: "steer" });
  m.win.__fwActivePromptId = "other-prompt";
  m.win.__fwWorkingTurn = null;
  m.win.__fwOrchIsPreparingHere = () => true;
  m.setDraft("stay here");
  assert.equal(m.submit().stopped, true);
  assert.deepEqual(m.storedItems().map(i => i.text), ["stay here"]);
  assert.deepEqual(m.calls.steer, []);
});

test("two submits share one steer until the draft or target changes", async () => {
  const m = mountComposer();
  const requests = [];
  m.ctx.fetch = (_, opts) => new Promise(resolve => {
    const body = JSON.parse(opts.body);
    requests.push({ body, finish: () => resolve({ ok: true, json: async () => activeReceipt(body) }) });
  });
  m.setDraft("same");
  const enter = () => m.draft.dispatchEvent({ type: "keydown", key: "Enter", preventDefault() {} });
  enter();
  enter();
  assert.equal(requests.length, 1);
  m.setDraft("new");
  m.submit();
  assert.equal(requests.length, 2);
  assert.notEqual(requests[0].body.requestId, requests[1].body.requestId);
  requests[0].finish();
  await new Promise(setImmediate);
  assert.equal(m.draft.value, "new");
  m.win.__fwActiveChatThreadId = "t2";
  m.win.__fwWorkingTurn = { threadId: "t2", promptId: "p2" };
  m.submit();
  assert.equal(requests[2].body.prompt_id, "p2");
  requests[1].finish();
  await new Promise(setImmediate);
  assert.equal(m.draft.value, "new");
  requests[2].finish();
  await new Promise(setImmediate);
  assert.equal(m.draft.value, "");
});

test("a later edit back to the submitted text is a new intent", async () => {
  const m = mountComposer();
  m.setDraft("first");
  m.submit();
  m.setDraft("edited");
  m.setDraft("first");
  await new Promise(setImmediate);
  assert.equal(m.draft.value, "first");
  m.submit();
  assert.deepEqual(m.calls.steer, ["first", "first"]);
});

test("a rolled-back 503 retains the draft, allows retry, and leaves uploads untouched", async () => {
  const m = mountComposer();
  const sent = [];
  m.ctx.fetch = async (_, opts) => {
    sent.push(JSON.parse(opts.body));
    return { ok: false, status: 503, json: async () => ({ error: { code: "steer_store_unavailable" } }) };
  };
  m.setDraft("do not lose");
  m.submit();
  await new Promise(setImmediate);
  assert.equal(m.draft.value, "do not lose");
  assert.deepEqual(m.storedItems(), []);
  m.setUploading(1);
  m.submit();
  m.altBtn.click();
  assert.equal(sent.length, 1);
  assert.equal(m.state.attachmentUploads, 1);
  m.setUploading(0);
  m.setAttachments([{ name: "shot.png" }]);
  m.altBtn.click();
  await new Promise(setImmediate);
  assert.equal(sent.length, 2);
  assert.equal(m.draft.value, "do not lose");
  assert.equal(m.state.attachments.length, 1);
  assert.deepEqual(m.storedItems(), []);
});

test("a lost queued steer response reconciles by prompt and request, before or after drain", async () => {
  for (const drainFirst of [false, true]) {
    const m = mountComposer({ savedMode: "queue" });
    for (let i = 0; i < 2; i++) {
      m.setDraft("identical");
      m.submit();
    }
    const [source, other] = m.storedItems();
    let loseResponse;
    const ackSnapshots = [];
    const claim = { id: "server-id", message: "identical", requestId: source.id };
    m.ctx.fetch = async (_, opts) => {
      if (!opts.method) return { ok: true, json: async () => ({ steers: [claim], ack_required: true }) };
      const body = JSON.parse(opts.body);
      if (body.ack_ids) {
        ackSnapshots.push(m.storedItems().map(i => i.steerId || i.id));
        return { ok: true };
      }
      assert.equal(body.requestId, source.id);
      return new Promise((_, reject) => { loseResponse = () => reject(Error("lost")); });
    };
    m.qList.children[0].children[1].children[0].click();
    if (!drainFirst) {
      loseResponse();
      await new Promise(setImmediate);
    }
    const save = m.ctx.sessionStorage.setItem;
    m.ctx.sessionStorage.setItem = () => { throw Error("quota"); };
    await m.win.__fwSteerQueue.sweep("p1", "t1", [claim], true);
    assert.deepEqual(ackSnapshots, []);
    assert.deepEqual(m.storedItems().map(i => i.id), [source.id, other.id]);
    m.ctx.sessionStorage.setItem = save;
    await m.win.__fwSteerQueue.sweep("p1", "t1");
    if (drainFirst) {
      loseResponse();
      await new Promise(setImmediate);
    }
    assert.deepEqual(ackSnapshots, [["server-id", other.id]]);
    assert.deepEqual(m.storedItems().map(i => i.steerId || i.id), ["server-id", other.id]);
  }
});

test("running turn + empty composer keeps Stop button and hides inline Stop", () => {
  const m = mountComposer({ running: true });
  assert.equal(m.send.innerHTML, "■");
  assert.equal(m.send.type, "button");
  assert.equal(m.send.disabled, false);
  assert.equal(m.send.classList.contains("is-stop"), true);
  assert.equal(m.stopInlineBtn.hidden, true);
});

test("running turn + image attachment only switches to Queue (+), queues cleanly, and drains into next turn", async () => {
  const m = mountComposer({ savedMode: "steer", running: true });
  const photo = {
    name: "1000206466.jpg",
    size: 204800,
    mime: "image/jpeg",
    data_url: "data:image/jpeg;base64,QUFBQQ==",
    previewUrl: "blob:photo-1"
  };

  // While uploading: Queue button is visible but disabled, inline Stop is shown.
  m.setUploading(1);
  assert.equal(m.send.innerHTML, "+");
  assert.equal(m.send.type, "submit");
  assert.equal(m.send.disabled, true);
  assert.equal(m.stopInlineBtn.hidden, false);
  assert.equal(m.hint.textContent, "Uploading attachments…");

  // Upload finishes: Queue (+) is enabled, altBtn hidden (no text), hint explains attachments queue.
  m.setUploading(0);
  m.setAttachments([photo]);
  assert.equal(m.win.__fwSteerQueueMode(), "queue");
  assert.equal(m.send.innerHTML, "+");
  assert.equal(m.send.disabled, false);
  assert.equal(m.send.getAttribute("aria-label"), "Queue follow-up");
  assert.equal(m.stopInlineBtn.hidden, false);
  assert.equal(m.hint.textContent, "Attachments queue for the next turn");
  assert.equal(m.altBtn.hidden, true);

  // Submit queues attachment-only follow-up, clears composer without revoking previewUrl yet.
  const ev = m.submit();
  assert.equal(ev.defaultPrevented, true);
  assert.equal(m.calls.submitted, 0);
  assert.equal(m.state.attachments.length, 0);
  assert.deepEqual(m.calls.revoked, []);
  assert.equal(m.send.innerHTML, "■");
  assert.equal(m.stopInlineBtn.hidden, true);

  // Queue UI displays filename and sessionStorage omits base64 data_url.
  assert.equal(m.qList.children.length, 1);
  assert.equal(m.qList.children[0].children[0].textContent, "1. 📎 1000206466.jpg");
  assert.equal(m.storedRaw().includes("data:image/jpeg"), false);
  assert.deepEqual(m.storedItems()[0].attachmentMeta, [{ name: "1000206466.jpg", size: 204800 }]);

  // Turn ends -> drains queued item with its attachment into __fwOrchDispatchPrompt and revokes previewUrl.
  m.ctx.running = false;
  m.win.dispatchEvent({ type: "fw:orch-turn-ended", detail: { threadKey: "t1" } });
  await new Promise(setImmediate);
  await m.fireTimers();
  assert.equal(m.calls.dispatches.length, 1);
  assert.equal(m.calls.dispatches[0].text, "");
  assert.deepEqual(m.calls.dispatches[0].opts.attachments, [photo]);
  assert.deepEqual(m.calls.revoked, ["blob:photo-1"]);
  assert.equal(m.storedItems().length, 0);
});

test("running turn + text + attachments offers 'Steer text only ↪' and queues both on primary submit", async () => {
  const m = mountComposer({ savedMode: "auto", running: true });
  const files = [
    { name: "shot1.png", size: 1200, previewUrl: "blob:s1", data_url: "data:image/png;base64,AA==" },
    { name: "shot2.png", size: 3400, previewUrl: "blob:s2", data_url: "data:image/png;base64,BB==" }
  ];
  m.setAttachments(files);
  m.setDraft("Check these two");

  assert.equal(m.win.__fwSteerQueueMode(), "queue");
  assert.equal(m.send.innerHTML, "+");
  assert.equal(m.send.disabled, false);
  assert.equal(m.stopInlineBtn.hidden, false);
  assert.equal(m.altBtn.hidden, false);
  assert.equal(m.altBtn.disabled, false);
  assert.equal(m.altBtn.textContent, "Steer text only ↪");

  // Alt button steers only text and leaves attachments in the composer.
  m.altBtn.click();
  await new Promise(setImmediate);
  assert.deepEqual(m.calls.steer, ["Check these two"]);
  assert.equal(m.draft.value, "");
  assert.equal(m.state.attachments.length, 2);
  assert.equal(m.altBtn.hidden, true);

  // Typing again and submitting queues both text + 2 files together.
  m.setDraft("Analyze both");
  const ev = m.submit();
  assert.equal(ev.defaultPrevented, true);
  assert.equal(m.draft.value, "");
  assert.equal(m.state.attachments.length, 0);
  assert.equal(m.qList.children[0].children[0].textContent, "1. Analyze both · 📎 2 files");

  // Removing the queued item releases/revokes both previewUrls.
  const rmBtn = m.qList.children[0].children[1].children[1];
  rmBtn.click();
  assert.deepEqual(m.calls.revoked, ["blob:s1", "blob:s2"]);
  assert.equal(m.storedItems().length, 0);
});

test("reloaded queue with persisted attachmentMeta pauses safely instead of sending an empty prompt", async () => {
  const persisted = {
    threads: {
      t1: {
        items: [{ id: "fq_reload_1", text: "", steerId: "", attachmentMeta: [{ name: "lost.jpg", size: 5120 }] }],
        paused: false
      }
    }
  };
  const m = mountComposer({ initialQueue: persisted, running: false });
  assert.equal(m.qHead.hidden, false);
  assert.match(m.qTitle.textContent, /re-attach file before resuming/i);
  assert.equal(m.qList.children[0].children[0].textContent, "1. 📎 lost.jpg · (re-attach file)");
  const sendNowBtn = m.qList.children[0].children[1].children[0];
  assert.equal(sendNowBtn.disabled, true);

  // Clicking Resume without replacement files keeps it paused and explains recovery.
  m.qResume.click();
  await m.fireTimers();
  assert.equal(m.calls.dispatches.length, 0);
  assert.ok(m.calls.toasts.some((t) => /Attach replacement file\(s\) in the composer or remove the item to resume/.test(t)));

  // Even a direct tryDrain() when unpaused pauses safely and never dispatches.
  await m.win.__fwSteerQueue.tryDrain();
  assert.equal(m.calls.dispatches.length, 0);

  // Attaching a replacement file in the composer and clicking Resume rebinds and drains it.
  const replacement = { name: "fixed.jpg", size: 4096, previewUrl: "blob:fixed-1", data_url: "data:image/jpeg;base64,QUFB" };
  m.setAttachments([replacement]);
  m.qResume.click();
  assert.equal(m.state.attachments.length, 0);
  await m.fireTimers();
  assert.equal(m.calls.dispatches.length, 1);
  assert.deepEqual(m.calls.dispatches[0].opts.attachments, [replacement]);
  assert.deepEqual(m.calls.revoked, ["blob:fixed-1"]);
  assert.equal(m.storedItems().length, 0);
});

test("removing a broken reloaded attachment item clears pauseReason for remaining plain-text items", async () => {
  const persisted = {
    threads: {
      t1: {
        items: [
          { id: "fq_broken", text: "", steerId: "", attachmentMeta: [{ name: "lost.jpg", size: 1024 }] },
          { id: "fq_plain", text: "Follow up text", steerId: "" }
        ],
        paused: true,
        pauseReason: "reattach"
      }
    }
  };
  const m = mountComposer({ initialQueue: persisted, running: false });
  assert.match(m.qTitle.textContent, /re-attach file before resuming/i);

  // Remove the first (broken) item -> pauseReason must clear and persist cleanly.
  const rmFirst = m.qList.children[0].children[1].children[1];
  rmFirst.click();
  assert.equal(m.qList.children.length, 1);
  assert.equal(/re-attach file/i.test(m.qTitle.textContent), false);
  const stored = JSON.parse(m.storedRaw());
  assert.equal(stored.threads.t1.pauseReason, "");

  // Clicking Resume now drains the remaining plain-text item.
  m.qResume.click();
  await m.fireTimers();
  assert.equal(m.calls.dispatches.length, 1);
  assert.equal(m.calls.dispatches[0].text, "Follow up text");
  assert.equal(m.calls.dispatches[0].opts.attachments.length, 0);
});

test("reloaded queue with text first and missing attachment second rebinds replacement on Resume and drains both", async () => {
  const persisted = {
    threads: {
      t1: {
        items: [
          { id: "fq_text_first", text: "First text", steerId: "" },
          { id: "fq_attach_second", text: "With file", steerId: "", attachmentMeta: [{ name: "lost2.png", size: 2048 }] }
        ],
        paused: true,
        pauseReason: "reattach"
      }
    }
  };
  const m = mountComposer({ initialQueue: persisted, running: false });
  const replacement = { name: "rebound.png", size: 2048, previewUrl: "blob:rebound-2", data_url: "data:image/png;base64,AA==" };
  m.setAttachments([replacement]);
  m.qResume.click();
  assert.equal(m.state.attachments.length, 0);
  await m.fireTimers();
  assert.equal(m.calls.dispatches.length, 1);
  assert.equal(m.calls.dispatches[0].text, "First text");
  assert.equal(m.calls.dispatches[0].opts.attachments.length, 0);

  // First item finishes -> clear draining cooldown, signal turn ended, and drain the second item with rebound attachment.
  await m.fireTimers();
  m.win.dispatchEvent({ type: "fw:orch-turn-ended", detail: { threadKey: "t1" } });
  await new Promise(setImmediate);
  await m.fireTimers();
  assert.equal(m.calls.dispatches.length, 2);
  assert.equal(m.calls.dispatches[1].text, "With file");
  assert.deepEqual(m.calls.dispatches[1].opts.attachments, [replacement]);
  assert.deepEqual(m.calls.revoked, ["blob:rebound-2"]);
  assert.equal(m.storedItems().length, 0);
});

test("reloaded queue with text first and missing attachment second stays paused while replacement is uploading", async () => {
  const persisted = {
    threads: {
      t1: {
        items: [
          { id: "fq_text_first", text: "First text", steerId: "" },
          { id: "fq_attach_second", text: "With file", steerId: "", attachmentMeta: [{ name: "lost2.png", size: 2048 }] }
        ],
        paused: true,
        pauseReason: "reattach"
      }
    }
  };
  const m = mountComposer({ initialQueue: persisted, running: false });
  m.setUploading(1);
  m.qResume.click();
  await m.fireTimers();
  assert.equal(m.calls.dispatches.length, 0);
  assert.match(m.calls.toasts.at(-1), /finish uploading/i);
  assert.equal(JSON.parse(m.storedRaw()).threads.t1.paused, true);
});

test("Enter key during a running turn submits attachment-only drafts when not uploading", () => {
  const keydownSrc = section('draft.addEventListener("keydown", (event) => {', "// Stop only ever ends the turn");
  const draft = makeEl("textarea");
  const state = { attachments: [{ name: "img.png", size: 500 }], attachmentUploads: 0 };
  let submitted = 0;
  const form = { requestSubmit() { submitted += 1; } };
  const ctx = vm.createContext({
    window: { __fwCurrentT3: () => null },
    draft,
    form,
    send: { disabled: false },
    state,
    liveRunning: () => true,
    demoRunning: false
  });
  vm.runInContext(keydownSrc, ctx);

  let prevented = false;
  draft.dispatchEvent({ type: "keydown", key: "Enter", shiftKey: false, isComposing: false, keyCode: 13, preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(submitted, 1);

  // While uploading, Enter does not submit.
  state.attachmentUploads = 1;
  draft.dispatchEvent({ type: "keydown", key: "Enter", shiftKey: false, isComposing: false, keyCode: 13, preventDefault() {} });
  assert.equal(submitted, 1);
});

test("runLiveOrchPrompt detaches composer attachments before async thread creation", () => {
  const livePromptSrc = section("const backgroundProject =", "if (!createdProject && !opts?.skipEnsureThread)");
  assert.match(livePromptSrc, /detachedAttachments\s*=\s*attachments\.filter/);
  assert.match(livePromptSrc, /renderAttachments\(\)/);
});

test("failed async send preserves detached attachments with recovery buttons across thread-switch DOM rebuild and guards Ad-Hoc caption", async () => {
  const finishSrc = section("function finishAdhocDispatch(result, promptText, canRestoreDraft) {", "async function runLiveOrchPrompt(message, opts) {");
  const helperSrc = section("const sendThreadKey = String(createdProject?.mainThreadId || initialThread);", "if (adhocSend) {");
  const adhocSrc = section("if (adhocSend) {", "const backgroundProject =");
  const released = [];
  const toasts = [];
  const entries = [];
  const docListeners = [];
  let rendered = 0;
  let clarity = 0;
  const draft = { value: "Old caption" };
  const inline = { value: "Old caption" };
  const oldImg = { name: "old.png", previewUrl: "blob:old" };
  const oldImg2 = { name: "old2.png", previewUrl: "blob:old2" };
  const state = { attachments: [oldImg], attachmentUploads: 0 };
  let rejectSubmit;
  const wireDelegatedRow = (row) => {
    row.querySelectorAll = (sel) => {
      const m = /data-fw-failed-attach-id="([^"]+)"/.exec(sel);
      if (!m) return [];
      return row.children.filter((c) => c && typeof c.getAttribute === "function" && c.getAttribute("data-fw-failed-attach-id") === m[1]);
    };
    return row;
  };
  const simulateThreadSwitchClone = (row) => {
    const rebuilt = wireDelegatedRow(makeEl("div"));
    for (const child of row.children) {
      if (child && typeof child.getAttribute === "function") {
        const clone = makeEl("button");
        clone.textContent = child.textContent;
        clone.setAttribute("data-fw-failed-attach-id", child.getAttribute("data-fw-failed-attach-id"));
        clone.setAttribute("data-fw-failed-attach-action", child.getAttribute("data-fw-failed-attach-action"));
        clone.parentElement = rebuilt;
        clone.closest = (sel) => (sel === "[data-fw-failed-attach-action]" ? clone : rebuilt);
        rebuilt.append(clone);
      }
    }
    return rebuilt;
  };
  const clickDoc = (el) => {
    for (const fn of docListeners) fn({ target: el });
  };
  const ctx = vm.createContext({
    draft,
    inline,
    state,
    adhocSend: true,
    opts: {},
    promptId: "p_test",
    promptText: "Old caption",
    attachments: [oldImg],
    detachedAttachments: [],
    document: {
      createElement: (tag) => makeEl(tag),
      addEventListener: (type, fn) => { if (type === "click") docListeners.push(fn); }
    },
    addEntry: (role, label, text) => {
      const entry = { role, label, text, row: wireDelegatedRow(makeEl("div")) };
      entries.push(entry);
      return entry;
    },
    renderAttachments: () => { rendered += 1; },
    // Mirror real updateGoalClarity() -> syncOrchInlineDraft() syncing draft.value from inline.value.
    updateGoalClarity: () => {
      if (draft.value !== inline.value) draft.value = inline.value;
      clarity += 1;
    },
    submitComposer: (_ev, submitOpts) => new Promise((resolve) => {
      assert.equal(submitOpts.livePrompt, "Old caption");
      rejectSubmit = () => resolve({ ok: false, error: "network down" });
    }),
    window: {
      __fwActiveChatThreadId: "thread-a",
      __fwReleaseAttachments: (items) => released.push(...items),
      showToast: (msg) => toasts.push(msg)
    }
  });
  vm.runInContext(
    [finishSrc, "const initialThread = window.__fwActiveChatThreadId, createdProject = null;", helperSrc,
      "async function runAdhoc() {", adhocSrc, "}", "this.runAdhoc = runAdhoc;",
      "this.restoreOrStashDetachedAttachments = restoreOrStashDetachedAttachments;"].join("\n"),
    ctx
  );

  // Start Ad-Hoc send; inline + draft both clear even after real updateGoalClarity sync.
  const pending = ctx.runAdhoc();
  assert.equal(inline.value, "");
  assert.equal(draft.value, "");
  assert.deepEqual(state.attachments, []);
  state.attachmentUploads = 1;
  rejectSubmit();
  const res = await pending;
  assert.equal(res.ok, false);
  // Old caption and old attachment must NOT be injected into the active upload draft.
  assert.equal(inline.value, "");
  assert.equal(draft.value, "");
  assert.deepEqual(state.attachments, []);
  assert.equal(released.length, 0);
  assert.match(toasts.at(-1), /kept separate/i);

  // Second failure creates its own recovery entry without overwriting or revoking the first.
  assert.equal(ctx.restoreOrStashDetachedAttachments([oldImg2], "Second caption"), false);
  assert.equal(released.length, 0);
  const recoveryEntries = entries.filter((e) => e.label === "Attachments");
  assert.equal(recoveryEntries.length, 2);

  // Simulate thread-switch HTML serialization/reconstruction (brand-new buttons, no per-element listeners).
  const rebuilt1 = simulateThreadSwitchClone(recoveryEntries[0].row);
  const rebuilt2 = simulateThreadSwitchClone(recoveryEntries[1].row);
  const [restore1, discard1] = rebuilt1.children;
  const [, discard2] = rebuilt2.children;

  // Clicking Restore while uploading is blocked; exceeding 8-file cap is also blocked.
  clickDoc(restore1);
  assert.deepEqual(state.attachments, []);
  assert.match(toasts.at(-1), /Wait for current uploads/i);
  state.attachmentUploads = 0;
  state.attachments = Array.from({ length: 8 }, (_, i) => ({ name: "f" + i + ".png" }));
  clickDoc(restore1);
  assert.equal(state.attachments.length, 8);
  assert.match(toasts.at(-1), /max 8 files/i);
  assert.equal(restore1.disabled, false);

  // Once composer has room, Restore recovers oldImg + caption into BOTH inline and draft (survives updateGoalClarity).
  state.attachments = [];
  clickDoc(restore1);
  assert.deepEqual(state.attachments, [oldImg]);
  assert.equal(inline.value, "Old caption");
  assert.equal(draft.value, "Old caption");
  assert.equal(restore1.disabled, true);
  assert.equal(discard1.disabled, true);

  // Clicking Discard on the second reconstructed entry releases oldImg2 without touching state.attachments.
  clickDoc(discard2);
  assert.deepEqual(released, [oldImg2]);
  assert.deepEqual(state.attachments, [oldImg]);
  assert.equal(ctx.window.__fwFailedAttachmentRecoveries.size, 0);

  // Switching to another thread with an empty composer must NOT auto-restore the original thread's files.
  state.attachments = [];
  inline.value = "";
  draft.value = "";
  ctx.window.__fwActiveChatThreadId = "thread-b";
  const oldImg3 = { name: "old3.png", previewUrl: "blob:old3" };
  assert.equal(ctx.restoreOrStashDetachedAttachments([oldImg3], "Thread A caption"), false);
  assert.deepEqual(state.attachments, []);
  assert.equal(draft.value, "");
  assert.equal(inline.value, "");

  // Ninth failed attachment recovery evicts the oldest entry, releases its files, and disables/marks its controls Expired immediately.
  assert.match(html, /const MAX_FAILED_ATTACHMENT_RECOVERIES = 8;/);
  ctx.window.__fwFailedAttachmentRecoveries.clear();
  released.length = 0;
  entries.length = 0;
  const stashedRows = [];
  for (let i = 1; i <= 9; i++) {
    const img = { name: "batch-" + i + ".png", previewUrl: "blob:b" + i };
    assert.equal(ctx.restoreOrStashDetachedAttachments([img], "Prompt " + i), false);
    stashedRows.push(entries.at(-1).row);
  }
  assert.equal(ctx.window.__fwFailedAttachmentRecoveries.size, 8);
  assert.equal(released.length, 1);
  assert.equal(released[0].name, "batch-1.png");
  const [firstRestore, firstDiscard] = stashedRows[0].children.filter((c) => c && typeof c === "object");
  assert.equal(firstRestore.disabled, true, "evicted 1st entry Restore button disabled immediately");
  assert.equal(firstRestore.textContent, "Expired");
  assert.equal(firstDiscard.disabled, true, "evicted 1st entry Discard button disabled immediately");
  const [ninthRestore] = stashedRows[8].children.filter((c) => c && typeof c === "object");
  assert.equal(ninthRestore.disabled, false, "newest entry remains active");
});

test("extracted runFollowUp remains compatible without queuedAttachments in scope", async () => {
  const bucket = { items: [{ id: "op", text: "A" }] };
  const calls = [];
  const ctx = {
    bucket: () => bucket,
    currentKey: () => "a",
    delivering: new Set(),
    persist() {},
    refresh() {},
    toast() {},
    takeItem() { bucket.items.pop(); },
    window: {
      __fwActiveChatThreadId: "a",
      __fwOrchDispatchPrompt: async (text, opts) => {
        calls.push({ text, opts });
        return { ok: true };
      }
    }
  };
  vm.runInNewContext(section("async function runFollowUp(key, item)", "// Detached turns run outside"), ctx);
  await ctx.runFollowUp("a", bucket.items[0]);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].text, "A");
  assert.equal(calls[0].opts.attachments.length, 0);
});

test("standard dispatch defers attachment release until submit settles and stashes on detached-row failure", async () => {
  const dispatchTail = section('setStatus("Running", "running"', 'window.__fwOrchAddEntry = addEntry;');

  const runCase = async ({ submitResult, rejectWith, rowConnected, queued }) => {
    const released = [];
    const stashed = [];
    const failed = [];
    const item = { name: "shot.png", previewUrl: "blob:shot" };
    const state = { attachments: queued ? [] : [item] };
    const ctx = vm.createContext({
      $: () => ({ value: "Auto" }),
      state,
      attachments: [item],
      detachedAttachments: queued ? [] : [item],
      opts: { queued: !!queued },
      promptId: "p-1",
      promptText: "Check this screenshot",
      originThreadId: "thread-a",
      stayTargetId: "",
      startClearMarker: "",
      createdProject: null,
      afterSendPaint: (fn) => fn?.(),
      receipt: { textContent: "" },
      userEntry: { row: { isConnected: !!rowConnected } },
      liveTurn: null,
      chatPromptId: "",
      fwResolvedRoute: null,
      turnOutcome: null,
      onOrigin: () => true,
      setStatus() {},
      renderAttachments() {},
      addEntry() {},
      setOrchSendRunning() {},
      fail(reason) { failed.push(reason); },
      restoreOrStashDetachedAttachments(items, text) { stashed.push({ items, text }); return false; },
      submitComposer: () => rejectWith ? Promise.reject(rejectWith) : Promise.resolve(submitResult),
      CustomEvent: class CustomEvent { constructor(type, init) { this.type = type; this.detail = init?.detail; } },
      window: {
        __fwActivePromptId: "p-1",
        __fwOrchRunningThreadId: "thread-a",
        __fwReleaseAttachments: (items) => released.push(...items),
        dispatchEvent() {},
      },
    });
    vm.runInContext(
      "function runDispatch() {\n" + dispatchTail + "\nthis.runDispatch = runDispatch;",
      ctx
    );
    await ctx.runDispatch();
    return { released, stashed, failed, stateAttachments: state.attachments };
  };

  // 1. Success releases attachments (non-queued).
  const okRes = await runCase({ submitResult: { ok: true, reply: "Done" }, rowConnected: true, queued: false });
  assert.equal(okRes.released.length, 1);
  assert.equal(okRes.stashed.length, 0);
  assert.equal(okRes.stateAttachments.length, 0);

  // 2. Abort releases attachments (non-queued).
  const abortRes = await runCase({ submitResult: { ok: false, aborted: true }, rowConnected: true, queued: false });
  assert.equal(abortRes.released.length, 1);
  assert.equal(abortRes.stashed.length, 0);

  // 3. Failure with connected row keeps attachments unreleased for Retry button.
  const retryRes = await runCase({ submitResult: { ok: false, error: "500" }, rowConnected: true, queued: false });
  assert.equal(retryRes.released.length, 0);
  assert.equal(retryRes.stashed.length, 0);
  assert.equal(retryRes.failed.length, 1);

  // 4. Failure with detached row stashes attachments instead of releasing or dropping them.
  const detachedRes = await runCase({ submitResult: { ok: false, error: "500" }, rowConnected: false, queued: false });
  assert.equal(detachedRes.released.length, 0);
  assert.equal(detachedRes.stashed.length, 1);
  assert.equal(detachedRes.stashed[0].text, "Check this screenshot");

  // 5. Rejected submit with detached row also stashes without releasing.
  const catchRes = await runCase({ rejectWith: new Error("boom"), rowConnected: false, queued: false });
  assert.equal(catchRes.released.length, 0);
  assert.equal(catchRes.stashed.length, 1);

  // 6. Queued dispatch never releases or stashes (follow-up queue owns lifecycle).
  const queuedFail = await runCase({ submitResult: { ok: false, error: "offline" }, rowConnected: false, queued: true });
  assert.equal(queuedFail.released.length, 0);
  assert.equal(queuedFail.stashed.length, 0);
});
