const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const path = require("node:path");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
const MODE_KEY = "fw_send_mode_v1";
const QUEUE_KEY = "fw_followup_queue_v1";

function section(startMarker, endMarker) {
  const s = html.indexOf(startMarker);
  const e = html.indexOf(endMarker, s);
  assert.ok(s >= 0 && e > s, `missing section: ${startMarker}`);
  return html.slice(s, e);
}

function steerQueueSource() {
  return html.split('<script id="fwSteerQueueScript">')[1].split("</script>")[0];
}

function makeEl(tag = "div") {
  const listeners = {};
  const attrs = {};
  const classes = new Set();
  const el = {
    tag, children: [], dataset: {}, hidden: false, disabled: false,
    title: "", textContent: "", innerHTML: "", value: "", id: "", type: "",
    classList: {
      toggle(name, on) { if (on === undefined ? !classes.has(name) : on) classes.add(name); else classes.delete(name); },
      add(...names) { names.forEach((n) => classes.add(n)); },
      remove(...names) { names.forEach((n) => classes.delete(n)); },
      contains(name) { return classes.has(name); }
    },
    set className(v) { classes.clear(); String(v).split(/\s+/).filter(Boolean).forEach((c) => classes.add(c)); },
    get className() { return [...classes].join(" "); },
    setAttribute(k, v) { attrs[k] = String(v); },
    getAttribute(k) { return k in attrs ? attrs[k] : null; },
    append(...nodes) { el.children.push(...nodes); },
    appendChild(node) { el.children.push(node); return node; },
    replaceChildren(...nodes) { el.children = nodes; },
    insertBefore(node, ref) {
      const i = el.children.indexOf(ref);
      assert.ok(i >= 0, "insertBefore reference must be a direct child");
      el.children.splice(i, 0, node);
    },
    addEventListener(type, fn, capture) { (listeners[type] = listeners[type] || []).push({ fn, capture: Boolean(capture) }); },
    dispatchEvent(ev) { (listeners[ev.type] || []).forEach((l) => l.fn(ev)); return true; },
    click() { el.dispatchEvent({ type: "click" }); },
    querySelector(sel) { return sel === ".orch-compose-card" ? el.card || null : null; }
  };
  el.listeners = listeners;
  return el;
}

function mountComposer({ savedMode = "auto", initialQueue = null, running = true, thread = "t1" } = {}) {
  const local = new Map(savedMode ? [[MODE_KEY, savedMode]] : []);
  const session = new Map(initialQueue ? [[QUEUE_KEY, JSON.stringify(initialQueue)]] : []);
  const form = makeEl("form");
  const card = makeEl();
  form.card = card;
  form.children.push(card);
  const draft = makeEl("textarea");
  const send = makeEl("button");
  const stopInlineBtn = makeEl("button");
  stopInlineBtn.hidden = true;
  const byId = { orchCompose: form, orchDraft: draft, orchSend: send, orchStopInlineBtn: stopInlineBtn };

  const state = { attachments: [], attachmentUploads: 0 };
  const calls = { steer: [], toasts: [], dispatches: [], revoked: [], submitted: 0 };
  const timers = new Map();

  const win = {
    ...makeEl(),
    __fwActiveChatThreadId: thread,
    __fwOrchRunningThreadId: thread,
    __fwOrchIsRunning: () => ctx.running,
    __fwOrchIsRunningHere: () => ctx.running,
    __fwCurrentT3: () => null,
    __fwOrchSteer: (text) => { calls.steer.push(text); return true; },
    __fwOrchDispatchPrompt: async (text, opts) => {
      calls.dispatches.push({ text, opts });
      return { ok: true };
    },
    showToast: (msg) => calls.toasts.push(msg),
    clearTimeout(fn) { timers.delete(fn); },
    setTimeout(fn, ms) { timers.set(fn, ms); return fn; }
  };

  const syncButtonsSrc = section("function syncRunningComposerButtons()", "// `threadId` names the thread");
  const attachHelpersSrc = section(
    "window.__fwHasComposerAttachments =",
    "function renderAttachments()"
  ) + "\nfunction renderAttachments() { window.__fwSyncComposerButtons?.(); window.__fwSteerQueue?.render?.(); }\n";

  const ctx = vm.createContext({
    window: win,
    document: { getElementById: (id) => byId[id] || null, createElement: makeEl },
    localStorage: { getItem: (k) => (local.has(k) ? local.get(k) : null), setItem: (k, v) => local.set(k, String(v)) },
    sessionStorage: {
      getItem: (k) => (session.has(k) ? session.get(k) : null),
      setItem: (k, v) => session.set(k, String(v)),
      removeItem: (k) => session.delete(k)
    },
    URL: { revokeObjectURL: (u) => calls.revoked.push(u) },
    Event: function (type) { this.type = type; },
    fwVisibleInterval() {},
    fwOnReconnect() {},
    fwTimedRequest(ms, run) { return run(); },
    running,
    demoRunning: false,
    liveRunning: () => ctx.running,
    send,
    stopInlineBtn,
    draft,
    state
  });

  vm.runInContext(
    syncButtonsSrc + "\nwindow.__fwSyncComposerButtons = syncRunningComposerButtons;\n" + attachHelpersSrc,
    ctx
  );
  vm.runInContext(steerQueueSource(), ctx);
  draft.addEventListener("input", () => win.__fwSyncComposerButtons());
  win.__fwSyncComposerButtons();

  const bar = form.children[0];
  const qHead = bar.children[0];
  const qTitle = qHead.children[0];
  const qResume = qHead.children[1];
  const qList = bar.children[1];
  const row = bar.children[2];
  const hint = row.children[1];
  const altBtn = row.children[2];

  function setDraft(text) {
    draft.value = text;
    draft.dispatchEvent({ type: "input" });
  }
  function setAttachments(items) {
    state.attachments = items.slice();
    ctx.renderAttachments();
  }
  function setUploading(count) {
    state.attachmentUploads = count;
    win.__fwSyncComposerButtons();
  }
  function submit() {
    const ev = {
      type: "submit", defaultPrevented: false, stopped: false,
      preventDefault() { this.defaultPrevented = true; },
      stopImmediatePropagation() { this.stopped = true; }
    };
    for (const l of form.listeners.submit || []) {
      if (!ev.stopped) l.fn(ev);
    }
    if (!ev.stopped) calls.submitted += 1;
    return ev;
  }
  async function fireTimers() {
    for (const [fn] of [...timers]) {
      timers.delete(fn);
      await fn();
    }
  }
  const storedRaw = () => session.get(QUEUE_KEY) || "";
  const storedItems = () => {
    const parsed = JSON.parse(storedRaw() || "null");
    return parsed?.threads?.[thread]?.items || [];
  };

  return {
    ctx, win, state, calls, timers, send, stopInlineBtn, draft,
    bar, qHead, qTitle, qResume, qList, hint, altBtn,
    setDraft, setAttachments, setUploading, submit, fireTimers, storedRaw, storedItems
  };
}

test("unread Astra steer persists once, acknowledges and dispatches on its thread", async () => {
  const m = mountComposer({ running: false });
  const steers = [{ id: "steer_1", message: "Use Astra for the analysis" }];
  const acks = [];
  m.ctx.fetch = async (_, opts) => {
    if (opts.method === "POST") {
      assert.equal(m.storedItems().length, 1);
      acks.push(JSON.parse(opts.body));
    }
    return { ok: true, json: async () => ({ steers, ack_required: true }) };
  };
  await m.win.__fwSteerQueue.sweep("p1", "t1", steers, true);
  assert.deepEqual(acks, [{ id: "p1", ack_ids: ["steer_1"] }]);
  await m.fireTimers();
  assert.equal(m.calls.dispatches.length, 1);
  assert.equal(m.calls.dispatches[0].opts.targetThreadId, "t1");
  assert.equal(m.calls.dispatches[0].opts.steerModel, "gpt-6.3-astra");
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
  const livePromptSrc = section("if (opts?.overview) openPage(true);", "if (!createdProject && !opts?.skipEnsureThread)");
  assert.match(livePromptSrc, /detachedAttachments\s*=\s*attachments\.filter/);
  assert.match(livePromptSrc, /renderAttachments\(\)/);
});

test("failed async send preserves detached attachments with recovery buttons across thread-switch DOM rebuild and guards Ad-Hoc caption", async () => {
  const finishSrc = section("function finishAdhocDispatch(result, promptText, canRestoreDraft) {", "async function runLiveOrchPrompt(message, opts) {");
  const helperSrc = section("const sendThreadKey = String(window.__fwActiveChatThreadId || \"\");", "if (adhocSend) {");
  const adhocSrc = section("if (adhocSend) {", "if (opts?.overview) openPage(true);");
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
    finishSrc + "\n" + helperSrc + "\nasync function runAdhoc() {\n" + adhocSrc + "\n}\nthis.runAdhoc = runAdhoc;\nthis.restoreOrStashDetachedAttachments = restoreOrStashDetachedAttachments;",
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
