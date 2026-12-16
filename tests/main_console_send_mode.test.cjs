const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const path = require("node:path");

const raw = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
const MODE_KEY = "fw_send_mode_v1";
const QUEUE_KEY = "fw_followup_queue_v1";
const LONG = "x".repeat(161);

test("mobile composer options use the menu layer above transparent themes", () => {
  const filename = "assets/styles/options-sheet-opacity.css";
  const css = fs.readFileSync(path.join(__dirname, "../web", filename), "utf8");
  assert.ok(raw.indexOf(filename) > raw.indexOf("theme-surface-parity-20261211-b.css"));
  assert.match(css, /@layer menu-surfaces/);
  assert.match(css, /@media \(max-width: 820px\), \(pointer: coarse\)/);
  for (const id of ["orchToolsMenu", "composerToolsMenu"]) {
    assert.ok(css.includes("#" + id));
  }
  assert.ok(raw.includes('id="orchToolsMenu"'));
  const overview = fs.readFileSync(path.join(__dirname, "../web/assets/project_overview.js"), "utf8");
  assert.ok(overview.includes('ovToolsMenu.id = "composerToolsMenu"'));
  assert.match(css, /var\(--sheet-paper\) 99%, transparent/);
  assert.match(css, /--sheet-blur: blur\(32px\)/);
  assert.match(css, /-webkit-backdrop-filter: var\(--sheet-blur\) !important/);
  assert.match(css, /\sbackdrop-filter: var\(--sheet-blur\) !important/);
});

test("Main Console settings fit above the composer as the header and viewport move", () => {
  const source = fs.readFileSync(path.join(__dirname, "../web/assets/project_create.js"), "utf8");
  const button = makeEl(), menu = makeEl(), viewport = makeEl(), win = makeEl();
  const header = { getBoundingClientRect: () => ({ bottom: 72 }) };
  let bottom = 400, resize;
  Object.assign(menu, {
    hidden: true, parentElement: makeEl(), closest: () => ({ querySelector: () => header }),
    getClientRects: () => [{}], getBoundingClientRect: () => ({ bottom }),
    style: { setProperty(key, value) { this[key] = value; } }
  });
  const document = Object.assign(makeEl(), {
    getElementById: id => ({ orchToolsPillBtn: button, orchToolsMenu: menu })[id]
  });
  win.visualViewport = viewport;
  vm.runInNewContext(source.slice(source.indexOf("const toolsPillBtn ="), source.indexOf("  mountProjectOverview(")), {
    document, window: win, setTimeout() {}, ResizeObserver: class {
      constructor(callback) { resize = callback; }
      observe() {}
    }
  });
  const toggle = () => button.dispatchEvent({ type: "click", stopPropagation() {} });
  toggle();
  assert.equal(menu.style["--orch-tools-max-height"], "320px");
  viewport.offsetTop = 120;
  viewport.dispatchEvent({ type: "scroll" });
  assert.equal(menu.style["--orch-tools-max-height"], "272px");
  bottom = 305;
  resize();
  assert.equal(menu.style["--orch-tools-max-height"], "177px");
  toggle();
  bottom = 200;
  win.dispatchEvent({ type: "resize" });
  assert.equal(menu.style["--orch-tools-max-height"], "177px");
  toggle();
  assert.equal(menu.style["--orch-tools-max-height"], "72px");
  assert.match(raw, /max-height: var\(--orch-tools-max-height, 60vh\);\s*overflow-y: auto;/);
  assert.match(raw, /#orchToolsMenu\.orch-t3-quick-bar > \* \{ flex-shrink: 0;/);
});

function scriptSource() {
  return raw.split('<script id="fwSteerQueueScript">')[1].split("</script>")[0];
}

// Minimal DOM: enough for fwSteerQueueScript to mount, render and handle submit/click.
function makeEl(tag = "div") {
  const listeners = {};
  const attrs = {};
  const classes = new Set();
  const el = {
    tag, children: [], dataset: {}, hidden: false, disabled: false, title: "", textContent: "", value: "", id: "", type: "",
    classList: {
      toggle(name, on) { if (on === undefined ? !classes.has(name) : on) classes.add(name); else classes.delete(name); },
      add(name) { classes.add(name); },
      remove(name) { classes.delete(name); },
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

function walk(node, fn) {
  fn(node);
  (node.children || []).forEach((c) => walk(c, fn));
}
function modeButtons(root) {
  const out = [];
  walk(root, (n) => { if (n.dataset && n.dataset.fwSendMode) out.push(n); });
  return out;
}

function mount({ saved = null, formId = "orchForm", running = true, thread = "t1", runningThread = "t1", steer = true, tools = true } = {}) {
  const local = new Map(saved ? [[MODE_KEY, saved]] : []);
  const session = new Map();
  const form = makeEl("form");
  const card = makeEl();
  form.card = card;
  form.children.push(card);
  const draft = makeEl("textarea");
  const menu = tools ? makeEl() : null;
  const byId = { [formId]: form, orchDraft: draft };
  if (menu) byId.orchToolsMenu = menu;
  const calls = { steer: [], toasts: [], submitted: 0 };
  const timers = new Map();
  const win = {
    ...makeEl(),
    __fwActiveChatThreadId: thread,
    __fwOrchRunningThreadId: runningThread,
    __fwOrchIsRunning: () => ctx.running,
    showToast: (m) => calls.toasts.push(m),
    clearTimeout(fn) { timers.delete(fn); },
    setTimeout(fn, ms) { timers.set(fn, ms); return fn; }
  };
  if (steer) win.__fwOrchSteer = (text) => calls.steer.push(text);
  const ctx = vm.createContext({
    window: win,
    document: { getElementById: (id) => byId[id] || null, createElement: makeEl },
    localStorage: { getItem: (k) => (local.has(k) ? local.get(k) : null), setItem: (k, v) => local.set(k, String(v)) },
    sessionStorage: {
      getItem: (k) => (session.has(k) ? session.get(k) : null),
      setItem: (k, v) => session.set(k, String(v)),
      removeItem: (k) => session.delete(k)
    },
    fwVisibleInterval() {},
    fwOnReconnect(fn) { win.addEventListener("online", fn); },
    fwTimedRequest(ms, run) { return run(); },
    Event: function (type) { this.type = type; },
    running
  });
  vm.runInContext(scriptSource(), ctx);
  function type(text) {
    draft.value = text;
    draft.dispatchEvent({ type: "input" });
  }
  // Mirrors the browser: capture-phase listeners first, the composer's own handler only if not stopped.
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
  const bar = form.children[0];
  const queued = () => {
    const stored = JSON.parse(session.get(QUEUE_KEY) || "null");
    return stored && stored.threads && stored.threads[thread] ? stored.threads[thread].items.map((i) => i.text) : [];
  };
  return { ctx, win, timers, form, draft, menu, bar, local, calls, type, submit, queued, barButtons: () => modeButtons(bar), menuButtons: () => modeButtons(menu) };
}

test("sweep persists before ack, deduplicates inline claims and retries previously seen IDs", async () => {
  const m = mount();
  const steer = { id: "steer_one", message: "keep this" };
  const posts = [];
  m.ctx.fetch = async (url, opts) => {
    if (opts.method !== "POST") return { ok: true, json: async () => ({ ack_required: true, steers: [steer] }) };
    posts.push({ url, body: JSON.parse(opts.body), saved: m.queued() });
    if (posts.length === 1) throw Error("lost ack");
    return { ok: true };
  };
  const sweep = m.win.__fwSteerQueue.sweep;
  const save = m.ctx.sessionStorage.setItem;
  m.ctx.sessionStorage.setItem = () => { throw Error("quota"); };
  await sweep("pid", "t1");
  assert.deepEqual(posts, []);
  m.ctx.sessionStorage.setItem = save;
  await sweep("pid", "t1", [steer], true);
  await sweep("pid", "t1");
  const expected = { url: "/v1/prompt/steer", body: { id: "pid", ack_ids: [steer.id] }, saved: [steer.message] };
  assert.deepEqual(posts, [expected, expected]);
  assert.deepEqual(m.queued(), [steer.message]);
});

test("failed turn-end drain retries on reconnect for the original thread", async () => {
  const m = mount();
  let reads = 0;
  const posts = [];
  m.ctx.fetch = async (url, opts) => {
    if (opts.method === "POST") {
      posts.push(JSON.parse(opts.body));
      return { ok: true };
    }
    reads++;
    if (reads === 1) return { ok: false };
    return { ok: true, json: async () => ({ ack_required: true, steers: [{ id: "steer_late", message: "later" }] }) };
  };
  m.win.dispatchEvent({ type: "fw:orch-turn-ended", detail: { promptId: "pid", threadKey: "t1" } });
  await new Promise(setImmediate);
  assert.equal(reads, 1);
  m.win.__fwActiveChatThreadId = "other";
  m.win.dispatchEvent({ type: "online" });
  await new Promise(setImmediate);
  assert.deepEqual(m.queued(), ["later"]);
  assert.deepEqual(posts, [{ id: "pid", ack_ids: ["steer_late"] }]);
  m.win.dispatchEvent({ type: "online" });
  await new Promise(setImmediate);
  assert.equal(reads, 2);
  assert.ok([...m.timers.values()].every(ms => ms < 1000));
});

test("storage failure retains inline claims and retries with capped backoff until saved", async () => {
  const m = mount();
  const save = m.ctx.sessionStorage.setItem;
  m.ctx.sessionStorage.setItem = () => { throw Error("quota"); };
  const posts = [];
  m.ctx.fetch = async (url, opts) => {
    if (opts.method !== "POST") return { ok: true, json: async () => ({ steers: [] }) };
    posts.push({ body: JSON.parse(opts.body), saved: m.queued() });
    return { ok: true };
  };
  await m.win.__fwSteerQueue.sweep("pid", "t1", [{ id: "steer_inline", message: "keep me" }], true);
  const delays = [1000, 2000, 4000, 8000, 16000, 30000, 30000];
  for (const [attempt, ms] of delays.entries()) {
    assert.deepEqual(posts, []);
    const retries = [...m.timers].filter(([, delay]) => delay >= 1000);
    assert.equal(retries.length, 1);
    const [[retry, delay]] = retries;
    assert.equal(delay, ms);
    m.timers.delete(retry);
    if (attempt === delays.length - 1) m.ctx.sessionStorage.setItem = save;
    await retry();
  }
  assert.deepEqual(posts, [{ body: { id: "pid", ack_ids: ["steer_inline"] }, saved: ["keep me"] }]);
  assert.deepEqual(m.queued(), ["keep me"]);
  assert.ok([...m.timers.values()].every(ms => ms < 1000));
});

test("a failed 350ms drain cannot release a late steer before recovery persists it", async () => {
  const m = mount({ running: false });
  const queue = m.win.__fwSteerQueue;
  const steer = { id: "steer_late", message: "keep me" };
  const posts = [], attempts = [];
  const fire = async ms => {
    const timer = [...m.timers].find(([, delay]) => delay === ms)?.[0];
    assert.ok(timer, "expected timer at " + ms);
    m.timers.delete(timer);
    await timer();
  };
  m.form.requestSubmit = () => { attempts.push(m.draft.value); throw Error("rejected"); };
  m.win.dispatchEvent({ type: "fw:orch-turn-ended", detail: { threadKey: "t1" } });
  await new Promise(setImmediate);
  const save = m.ctx.sessionStorage.setItem;
  m.ctx.sessionStorage.setItem = () => { throw Error("quota"); };
  let reads = 0;
  m.ctx.fetch = async (url, opts) => {
    if (opts.method !== "POST") {
      const steers = ++reads === 1 ? [steer] : [];
      return { ok: true, json: async () => ({ steers, ack_required: true }) };
    }
    posts.push({ body: JSON.parse(opts.body), saved: m.queued() });
    return { ok: true };
  };
  await queue.addLateSteer("pid", "t1", steer.message, steer.id);
  await fire(350);
  await fire(1000);
  assert.deepEqual(posts, []);
  assert.deepEqual(attempts, []);
  m.ctx.sessionStorage.setItem = save;
  await fire(2000);
  assert.deepEqual(posts, [{ body: { id: "pid", ack_ids: [steer.id] }, saved: [steer.message] }]);
  assert.deepEqual(m.queued(), [steer.message]);
});

test("a late steer during recovery gets a second drain without overlapping requests", async () => {
  const m = mount();
  let release;
  let reads = 0;
  const first = new Promise(resolve => { release = resolve; });
  m.ctx.fetch = async () => {
    reads++;
    if (reads === 1) await first;
    const steers = reads === 1 ? [] : [{ id: "steer_late", message: "second" }];
    return { ok: true, json: async () => ({ steers }) };
  };
  const pending = m.win.__fwSteerQueue.sweep("pid", "t1");
  await m.win.__fwSteerQueue.sweep("pid", "t1", [{ id: "steer_inline", message: "first" }]);
  assert.equal(reads, 1);
  release();
  await pending;
  assert.equal(reads, 2);
  assert.deepEqual(m.queued(), ["first", "second"]);
});

test("large steer recoveries acknowledge at most one queue per request", async () => {
  const m = mount();
  const steers = Array.from({ length: 256 }, (_, i) => ({ id: "steer_" + String(i).padStart(32, "0"), message: String(i) }));
  const batches = [];
  m.ctx.fetch = async (url, opts) => {
    if (opts.method !== "POST") return { ok: true, json: async () => ({ steers, ack_required: true }) };
    batches.push(JSON.parse(opts.body).ack_ids);
    return { ok: true };
  };
  await m.win.__fwSteerQueue.sweep("pid", "t1");
  assert.deepEqual(batches.flat(), steers.map(s => s.id));
  assert.ok(batches.every(ids => ids.length <= 16));
});

const order = (buttons) => buttons.map((b) => b.dataset.fwSendMode);
const pressed = (buttons) => buttons.filter((b) => b.getAttribute("aria-pressed") === "true").map((b) => b.dataset.fwSendMode);

test("send mode is a 3-way Steer | Queue | Auto control in the live bar and the composer tools popover", () => {
  const m = mount();
  assert.deepEqual(order(m.barButtons()), ["steer", "queue", "auto"]);
  assert.deepEqual(order(m.menuButtons()), ["steer", "queue", "auto"]);
  assert.deepEqual(m.barButtons().map((b) => b.textContent), ["Steer", "Queue", "Auto"]);
  assert.match(JSON.stringify(m.menu.children.map((c) => c.id)), /fwMainConsoleSendMode/);
  assert.equal(m.menu.children[0].children[0].textContent, "Main Console Send Mode");
});

test("preference defaults to auto, keeps saved steer/queue and rejects junk", () => {
  assert.equal(mount().win.__fwSteerQueuePref(), "auto");
  assert.equal(mount({ saved: "steer" }).win.__fwSteerQueuePref(), "steer");
  assert.equal(mount({ saved: "queue" }).win.__fwSteerQueuePref(), "queue");
  assert.equal(mount({ saved: "bogus" }).win.__fwSteerQueuePref(), "auto");
});

test("all three modes persist and stay in sync between the bar and the settings popover", () => {
  const m = mount();
  assert.deepEqual(pressed(m.barButtons()), ["auto"]);
  for (const mode of ["steer", "queue", "auto"]) {
    m.barButtons().find((b) => b.dataset.fwSendMode === mode).click();
    assert.equal(m.local.get(MODE_KEY), mode);
    assert.equal(m.win.__fwSteerQueuePref(), mode);
    assert.deepEqual(pressed(m.barButtons()), [mode]);
    assert.deepEqual(pressed(m.menuButtons()), [mode]);
  }
  for (const mode of ["queue", "steer", "auto"]) {
    m.menuButtons().find((b) => b.dataset.fwSendMode === mode).click();
    assert.equal(m.local.get(MODE_KEY), mode);
    assert.deepEqual(pressed(m.barButtons()), [mode]);
    assert.deepEqual(pressed(m.menuButtons()), [mode]);
  }
  // A fresh page load restores the persisted choice.
  assert.equal(mount({ saved: m.local.get(MODE_KEY) }).win.__fwSteerQueuePref(), "auto");
});

test("settings popover works before any turn is running", () => {
  const m = mount({ running: false });
  assert.equal(m.bar.hidden, true);
  m.menuButtons().find((b) => b.dataset.fwSendMode === "steer").click();
  assert.equal(m.win.__fwSteerQueuePref(), "steer");
  assert.equal(m.local.get(MODE_KEY), "steer");
  assert.equal(m.win.__fwSteerQueueMode(), "queue", "no running turn here: effective mode stays queue");
});

test("steer mode steers (falls through to the composer) and never queues", () => {
  const m = mount({ saved: "steer" });
  m.type("tweak it");
  assert.equal(m.win.__fwSteerQueueMode(), "steer");
  const ev = m.submit();
  assert.equal(ev.defaultPrevented, false);
  assert.equal(m.calls.submitted, 1);
  assert.deepEqual(m.queued(), []);
  m.type(LONG + "\nmore");
  assert.equal(m.submit().defaultPrevented, false, "steer mode steers even long multi-line text");
});

test("the queue takes the caption and attached files together instead of steering", () => {
  const m = mount({ saved: "queue" });
  const attached = [{ name: "photo.jpg", size: 1024, data_url: "data:image/jpeg;base64,AAA" }];
  m.win.__fwHasComposerAttachments = () => attached.length > 0;
  m.win.__fwTakeComposerAttachments = () => attached.splice(0);
  m.type("Describe this photo");
  const ev = m.submit();
  assert.equal(ev.defaultPrevented, true);
  assert.deepEqual(m.queued(), ["Describe this photo"]);
  assert.equal(m.draft.value, "");
  assert.equal(attached.length, 0);
  assert.equal(m.calls.submitted, 0);
  assert.deepEqual(m.calls.steer, []);
});

test("queue mode always queues and only steers via the explicit Steer now button", () => {
  const m = mount({ saved: "queue" });
  m.type("short");
  assert.equal(m.win.__fwSteerQueueMode(), "queue");
  const ev = m.submit();
  assert.equal(ev.defaultPrevented, true);
  assert.equal(m.calls.submitted, 0);
  assert.deepEqual(m.queued(), ["short"]);
  assert.equal(m.draft.value, "");
  assert.deepEqual(m.calls.steer, []);
  const alt = m.bar.children[2].children[2];
  m.type("now please");
  assert.equal(alt.textContent, "Steer now ↪");
  alt.click();
  assert.deepEqual(m.calls.steer, ["now please"]);
  assert.deepEqual(m.queued(), ["short"]);
});

test("auto steers short single-line follow-ups and queues longer or multi-line prompts", () => {
  const m = mount({ saved: "auto" });
  m.type("short follow-up");
  assert.equal(m.win.__fwSteerQueueMode(), "steer");
  assert.equal(m.submit().defaultPrevented, false);
  assert.deepEqual(m.queued(), []);

  m.type("x".repeat(160));
  assert.equal(m.submit().defaultPrevented, false, "160 chars is still a short follow-up");

  m.type(LONG);
  assert.equal(m.win.__fwSteerQueueMode(), "queue");
  assert.equal(m.submit().defaultPrevented, true);
  m.type("line one\nline two");
  assert.equal(m.win.__fwSteerQueueMode(), "queue");
  assert.equal(m.submit().defaultPrevented, true);
  assert.deepEqual(m.queued(), [LONG, "line one\nline two"]);
  assert.equal(m.win.__fwSteerQueuePref(), "auto");
});

test("auto queues when another thread is running or steering is unavailable", () => {
  const other = mount({ saved: "auto", thread: "t1", runningThread: "t2" });
  other.type("short");
  assert.equal(other.win.__fwSteerQueueMode(), "queue");
  assert.equal(other.submit().defaultPrevented, true);
  assert.deepEqual(other.queued(), ["short"]);

  const noSteer = mount({ saved: "auto", steer: false });
  noSteer.type("short");
  assert.equal(noSteer.win.__fwSteerQueueMode(), "queue");
  assert.equal(noSteer.submit().defaultPrevented, true);
  assert.deepEqual(noSteer.queued(), ["short"]);
});

test("auto hint documents the heuristic and the alt button offers the other action", () => {
  const m = mount({ saved: "auto" });
  const hint = m.bar.children[2].children[1];
  const alt = m.bar.children[2].children[2];
  m.type("short");
  assert.equal(hint.textContent, "Auto · steers short follow-ups, queues longer tasks");
  assert.equal(alt.textContent, "Queue instead");
  m.type(LONG);
  assert.equal(alt.textContent, "Steer now ↪");
  alt.click();
  assert.deepEqual(m.calls.steer, [LONG]);
  assert.deepEqual(m.queued(), []);
});

test("mounts on the real #orchCompose form (there is no #orchForm in the page)", () => {
  assert.equal(raw.includes('id="orchForm"'), false);
  assert.equal(raw.includes('id="orchCompose"'), true);
  const m = mount({ formId: "orchCompose" });
  assert.equal(m.form.children.length, 2);
  assert.equal(m.form.children[0], m.bar);
  assert.equal(m.bar.id, "fwSteerQueueBar");
});

test("without the tools popover the bar still works (SideChat harness shape)", () => {
  const m = mount({ tools: false });
  assert.deepEqual(order(m.barButtons()), ["steer", "queue", "auto"]);
});

test("narrow screens wrap the bar row and CRLF line endings are preserved", () => {
  // The bar styles live in the extracted stylesheet; the page must still load it.
  assert.match(raw, /<link id="fwSteerQueueCss" rel="stylesheet" href="assets\/styles\/steer-queue\.css">/);
  const css = fs.readFileSync(path.join(__dirname, "../web/assets/styles/steer-queue.css"), "utf8");
  assert.match(css, /@media \(max-width: 480px\) \{\r?\n  \.fw-sq-hint \{ flex-basis: 100%; order: 3; \}/);
  assert.match(css, /\.fw-sq-row \{ flex-wrap: wrap; \}/);
  const script = '<script id="fwSteerQueueScript">' + scriptSource();
  const bareLf = script.split("\n").filter((line, i, all) => i < all.length - 1 && !line.endsWith("\r"));
  assert.deepEqual(bareLf, []);
});
