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

function activeReceipt({ prompt_id, requestId }) {
  return { ok: true, delivery: "active_turn", steer: { id: "s_" + requestId, target_id: prompt_id, requestId } };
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
    __fwWorkingTurn: running ? { threadId: thread, promptId: "p1" } : null,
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
    form, inline: makeEl("textarea"), demo: false,
    isAdhocRoutingActive: () => false,
    updateGoalClarity() {},
    addEntry: () => ({ steerStateEl: {} }),
    fetch: async (_url, opts) => {
      const body = JSON.parse(opts.body);
      calls.steer.push(body.message);
      return { ok: true, json: async () => activeReceipt(body) };
    },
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
  form.requestSubmit = submit;
  vm.runInContext(
    section('    draft.addEventListener("input", (event) => {', "// Stop only ever ends the turn") +
    section("const _fwTurnKey =", "async function dispatchLiveOrchPrompt(") +
    section("const STEER_STATE_WAITING =", "      if (!message && (demo || !state.attachments.length)) return;") + "    });",
    ctx
  );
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

function nativeQueue(settings = {}) {
  const m = mountComposer({ savedMode: "queue", ...settings });
  const fields = { composerFamily: "Codex", composerModel: "manual-model", composerEffort: "high", composerEnv: "local" };
  Object.assign(m.state, { mode: "engineer", clarify: false, delegation: { mode: "full", enabled: true, agentCount: "2" } });
  m.ctx.$ = id => ({ value: fields[id] });
  m.ctx.document.documentElement = { getAttribute: () => m.state.mode };
  m.ctx.getAskClarify = () => m.state.clarify;
  vm.runInContext(section("function composerIntent()", "const DELEGATION_MODES") +
    section("window.__fwComposerSnapshot =", "window.__fwHasComposerAttachments ="), m.ctx);
  return { ...m, fields, queue: m.win.__fwSteerQueue };
}

module.exports = { html, section, makeEl, activeReceipt, mountComposer, nativeQueue };
