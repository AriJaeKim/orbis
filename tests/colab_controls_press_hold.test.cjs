// Ad-hoc Colab start/stop controls and the shared press-and-hold recognizer in
// web/index.html: both blocks are sliced by their markers and run in a vm sandbox.
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");

function slice(begin, end) {
  const a = html.indexOf(begin);
  const b = html.indexOf(end, a);
  assert.ok(a >= 0 && b > a, `markers ${begin} .. ${end} present`);
  assert.equal(html.indexOf(begin, a + 1), -1, `${begin} is unique`);
  return html.slice(a, b + end.length);
}

const colabSource = slice("/* fw-colab-controls:begin */", "/* fw-colab-controls:end */");
const pressHoldSource = slice("/* fw-press-hold:begin */", "/* fw-press-hold:end */");

// ---------------------------------------------------------------- inline scripts parse

test("every inline classic <script> in web/index.html parses", () => {
  const re = /<script\b([^>]*)>([\s\S]*?)<\/script>/gi;
  let count = 0;
  for (let m; (m = re.exec(html));) {
    const attrs = m[1];
    if (/\bsrc\s*=/.test(attrs)) continue;
    const type = (/\btype\s*=\s*["']?([^"'\s>]+)/i.exec(attrs) || [])[1];
    if (type && !/^(text|application)\/(java|ecma)script$/i.test(type)) continue;
    const line = html.slice(0, m.index).split("\n").length;
    assert.doesNotThrow(() => new vm.Script(m[2], { filename: `index.html:${line}` }), `script at line ${line}`);
    count += 1;
  }
  assert.ok(count > 10, `parsed ${count} scripts`);
});

test("old ad-hoc hold timers are gone; all long-press sites use the shared recognizer", () => {
  assert.equal(/let holdTimer = null;/.test(html), false);
  assert.equal(/let pressTimer = null;/.test(html), false);
  assert.equal((html.match(/window\.__fwCreatePressHold\(\{/g) || []).length, 3);
  // The recognizer is defined before any page script can call it.
  assert.ok(html.indexOf("window.__fwCreatePressHold = fwCreatePressHold;") < html.indexOf("window.__fwCreatePressHold({"));
  assert.match(html, /\.fw-hold-pressing\s*\{[^}]*-webkit-touch-callout:\s*none/);
  assert.match(html, /prefers-reduced-motion: reduce\)\s*\{\s*\.fw-hold-pressing/);
});

// ---------------------------------------------------------------- Colab controls harness

function jsonResponse(status, body) {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => {
      if (body === undefined) throw new SyntaxError("no body");
      return body;
    },
  };
}

function colabHarness() {
  const toasts = [];
  const calls = [];
  const routes = { "/v1/colab/start": [], "/v1/colab/stop": [], "/v1/colab/status": [], "/v1/colab/clear-lock": [] };
  const timers = [];
  let clock = 1_000_000;
  const ctx = {
    console,
    Promise,
    Object,
    JSON,
    String,
    Number,
    Boolean,
    Math,
    Date: { now: () => clock },
    showToast: (m) => toasts.push(m),
    renderOverviewProviders: () => {},
    renderProviders: () => {},
    escapeHtml: (s) => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;"),
    async fetch(url, init) {
      calls.push({ url, method: (init && init.method) || "GET", body: init && init.body });
      const queue = routes[url];
      assert.ok(queue, `unexpected fetch ${url}`);
      const next = queue.length > 1 ? queue.shift() : queue[0];
      assert.ok(next, `no response queued for ${url}`);
      if (next instanceof Error) throw next;
      return typeof next === "function" ? next(init) : next;
    },
  };
  ctx.window = ctx;
  ctx.setTimeout = (fn, ms) => { timers.push({ fn, ms }); return timers.length; };
  ctx.clearTimeout = (id) => { if (timers[id - 1]) timers[id - 1].fn = null; };
  ctx.AbortController = AbortController;
  vm.createContext(ctx);
  vm.runInContext(colabSource, ctx);
  return {
    ctx,
    toasts,
    calls,
    routes,
    advance(ms) { clock += ms; },
    async runTimers() {
      const due = timers.splice(0).filter((t) => t.fn);
      for (const t of due) { clock += t.ms; await t.fn(); }
      return due.length;
    },
    rt: () => ctx.__fwColabRuntime,
    html: () => ctx.__fwRenderColabControlsHtml(),
    starts: () => calls.filter((c) => c.url === "/v1/colab/start").length,
  };
}

const flush = () => new Promise((r) => setImmediate(r));

test("Colab start rejected by fw-daemon: not stuck on Starting, exact message shown", async () => {
  const h = colabHarness();
  h.routes["/v1/colab/start"].push(jsonResponse(409, {
    schema_version: 1,
    error: { code: "cu_cap_reached", settled_cu: 30, cap_cu: 25, message: "Colab CU cap reached (30.00/25.00 CU); raise the Colab CU/day limit or wait for the daily reset" },
  }));
  h.routes["/v1/colab/status"].push(jsonResponse(200, { status: "stopped", gpu_tier: "t4", always_active: false }));
  await h.ctx.__fwColabStartAction("t4");
  assert.equal(h.rt().status, "stopped");
  assert.equal(h.rt().busy, false);
  assert.match(h.toasts.at(-1), /^Could not start Colab: Colab CU cap reached \(30\.00\/25\.00 CU\).*\[cu_cap_reached, HTTP 409\]$/);
  const out = h.html();
  assert.doesNotMatch(out, /Starting/);
  assert.doesNotMatch(out, /data-colab-action="start"[^>]*disabled/);
  // The refusal survives the follow-up status refresh, which carries no last_error.
  assert.match(out, /data-colab-last-error[^>]*>Start refused: Colab CU cap reached/);
  assert.match(out, /Start failed/);
  assert.match(out, /Retry Colab/);
  assert.equal(h.ctx.__fwColabActionBusy, false);
});

test("Colab start error with no body still names the status and never says running", async () => {
  const h = colabHarness();
  h.routes["/v1/colab/start"].push(jsonResponse(503, undefined));
  h.routes["/v1/colab/status"].push(jsonResponse(503, undefined));
  await h.ctx.__fwColabStartAction("l4");
  assert.equal(h.rt().status, "unknown");
  assert.match(h.toasts.at(-1), /fw-daemon returned no error details \[HTTP 503\]/);
  assert.doesNotMatch(h.toasts.join("\n"), /running/);
  assert.match(h.html(), /data-colab-status-error[^>]*>Colab status unavailable: .*HTTP 503/);
});

test("Colab start that cannot reach fw-daemon resets the button and says so", async () => {
  const h = colabHarness();
  h.routes["/v1/colab/start"].push(new TypeError("Failed to fetch"));
  h.routes["/v1/colab/status"].push(new TypeError("Failed to fetch"));
  await h.ctx.__fwColabStartAction("t4");
  assert.notEqual(h.rt().status, "starting");
  assert.equal(h.rt().busy, false);
  assert.equal(h.toasts.at(-1), "Could not reach /v1/colab/start; is fw-daemon running?");
  assert.match(h.html(), /Start failed: could not reach fw-daemon at \/v1\/colab\/start/);
  assert.doesNotMatch(h.html(), /disabled/);
});

test("Colab start 200 with an empty body never claims running and polls status", async () => {
  const h = colabHarness();
  h.routes["/v1/colab/start"].push(jsonResponse(200, {}));
  h.routes["/v1/colab/status"].push(
    jsonResponse(200, { status: "starting", gpu_tier: "t4" }),
    jsonResponse(200, {
      status: "stopped",
      gpu_tier: "t4",
      last_error: "colab start failed (exit 1): Verified idle Colab and 1 CU available balance required; see ~/.fleet-watch/qwen4-abliterated-colab-t4-warm/last-error.txt",
    }),
  );
  await h.ctx.__fwColabStartAction("t4");
  assert.equal(h.rt().status, "unknown");
  assert.doesNotMatch(h.toasts.join("\n"), /is running/);
  assert.match(h.toasts.at(-1), /returned no status/);
  await h.runTimers();
  await flush();
  assert.equal(h.rt().status, "starting");
  await h.runTimers();
  await flush();
  assert.match(h.toasts.at(-1), /^Colab \(T4\) did not start: colab start failed \(exit 1\): Verified idle Colab/);
  const out = h.html();
  assert.match(out, /Start failed/);
  assert.match(out, /data-colab-last-error[^>]*>colab start failed \(exit 1\)/);
  assert.equal(await h.runTimers(), 0, "watch stops after a last_error");
});

test("Colab start 200 starting -> running toasts running only once it is running", async () => {
  const h = colabHarness();
  h.routes["/v1/colab/start"].push(jsonResponse(200, { status: "starting", gpu_tier: "a100" }));
  h.routes["/v1/colab/status"].push(
    jsonResponse(200, { status: "starting", gpu_tier: "a100" }),
    jsonResponse(200, { status: "running", gpu_tier: "a100", model: "qwen" }),
  );
  await h.ctx.__fwColabStartAction("a100");
  assert.match(h.toasts.at(-1), /Colab \(A100\) is starting; warm-up can take a few minutes/);
  assert.match(h.html(), /Starting A100…/);
  assert.equal(h.toasts.filter((t) => / is running$/.test(t)).length, 0);
  await h.runTimers(); await flush();
  await h.runTimers(); await flush();
  assert.equal(h.toasts.at(-1), "Colab (A100) is running");
  assert.match(h.html(), /Running · A100/);
  assert.match(h.html(), /data-colab-action="stop"/);
});

test("Colab start that stays starting past the warm-up limit tells the user where to look", async () => {
  const h = colabHarness();
  h.ctx.__fwColabWatchMaxMs = 9000;
  h.routes["/v1/colab/start"].push(jsonResponse(200, { status: "starting", gpu_tier: "t4" }));
  h.routes["/v1/colab/status"].push(jsonResponse(200, { status: "starting", gpu_tier: "t4" }));
  await h.ctx.__fwColabStartAction("t4");
  for (let i = 0; i < 5 && (await h.runTimers()); i += 1) await flush();
  assert.match(h.toasts.at(-1), /still not running after .*last-error\.txt/);
  assert.match(h.html(), /data-colab-status-error/);
});

test("Colab start cannot double fire while a request is in flight", async () => {
  const h = colabHarness();
  let release;
  h.routes["/v1/colab/start"].push(() => new Promise((r) => { release = () => r(jsonResponse(200, { status: "running", gpu_tier: "t4" })); }));
  h.routes["/v1/colab/status"].push(jsonResponse(200, { status: "running", gpu_tier: "t4" }));
  const first = h.ctx.__fwColabStartAction("t4");
  assert.equal(await h.ctx.__fwColabStartAction("t4"), false);
  assert.equal(await h.ctx.__fwColabStopAction(), false);
  await flush();
  release();
  assert.equal(await first, true);
  assert.equal(h.starts(), 1);
  assert.equal(h.toasts.at(-1), "Colab (T4) is running");
});

test("Colab stop with an empty body does not fake stopped", async () => {
  const h = colabHarness();
  h.ctx.__fwColabRuntime = { status: "running", gpu_tier: "t4", busy: false };
  h.routes["/v1/colab/stop"].push(jsonResponse(200, {}));
  h.routes["/v1/colab/status"].push(jsonResponse(200, { status: "running", gpu_tier: "t4" }));
  await h.ctx.__fwColabStopAction();
  assert.ok(!h.toasts.includes("Colab stopped"));
  assert.match(h.toasts.join("\n"), /Colab stop sent, but fw-daemon returned no status/);
  assert.equal(h.rt().status, "running");
});

test("Colab stop refused keeps the runtime and shows why", async () => {
  const h = colabHarness();
  h.ctx.__fwColabRuntime = { status: "running", gpu_tier: "t4", busy: false };
  h.routes["/v1/colab/stop"].push(jsonResponse(409, { error: { code: "colab_state_conflict", message: "colab start already in progress" } }));
  h.routes["/v1/colab/status"].push(jsonResponse(200, { status: "running", gpu_tier: "t4" }));
  await h.ctx.__fwColabStopAction();
  assert.equal(h.toasts.at(-1), "Could not stop Colab: colab start already in progress [colab_state_conflict, HTTP 409]");
  assert.equal(h.rt().busy, false);
  assert.match(h.html(), /Stop refused: colab start already in progress/);
});

test("error formatter falls back to an actionable hint per code", () => {
  const h = colabHarness();
  const f = h.ctx.__fwFormatColabErr;
  assert.equal(f({ error: { code: "unauthorized" } }, 401), "fw-daemon rejected the Web UI session; reload the page and sign in again [unauthorized, HTTP 401]");
  const noController = {
    error: {
      code: "colab_controller_unavailable",
      message: "fw-daemon has no Colab controller attached; restart fw-daemon with its HTTP API enabled",
    },
  };
  assert.match(f(noController, 503), /restart fw-daemon .* \[colab_controller_unavailable, HTTP 503\]$/);
  assert.equal(f(null, 0), "no response from fw-daemon");
  assert.equal(f({ error: "boom" }, 500), "boom [HTTP 500]");
});

// ---------------------------------------------------------------- press-and-hold harness

function fakeElement(name, parent) {
  const classes = new Set();
  const el = {
    name,
    parent,
    props: {},
    classList: {
      add: (c) => classes.add(c),
      remove: (c) => classes.delete(c),
      contains: (c) => classes.has(c),
    },
    style: { setProperty(k, v) { el.props[k] = v; } },
    closest(sel) {
      for (let n = el; n; n = n.parent) if (n.matches && n.matches(sel)) return n;
      return null;
    },
    matches: (sel) => sel === name,
  };
  return el;
}

function fakeTarget() {
  const listeners = [];
  return {
    listeners,
    addEventListener(type, fn, options) { listeners.push({ type, fn, options }); },
    removeEventListener(type, fn) {
      const i = listeners.findIndex((l) => l.type === type && l.fn === fn);
      if (i >= 0) listeners.splice(i, 1);
    },
    dispatch(type, props) {
      const ev = Object.assign({
        type,
        defaultPrevented: false,
        stopped: false,
        preventDefault() { ev.defaultPrevented = true; },
        stopPropagation() { ev.stopped = true; },
        stopImmediatePropagation() { ev.stopped = true; },
      }, props);
      for (const l of listeners.slice()) {
        if (l.type !== type) continue;
        if (ev.stopped) break;
        l.fn(ev);
      }
      return ev;
    },
  };
}

function holdHarness(extra) {
  let clock = 0;
  let nextId = 1;
  const pending = new Map();
  const timers = {
    set(fn, ms) { const id = nextId++; pending.set(id, { fn, at: clock + ms }); return id; },
    clear(id) { pending.delete(id); },
  };
  const advance = (ms) => {
    const until = clock + ms;
    for (;;) {
      const due = [...pending.entries()].filter(([, t]) => t.at <= until).sort((a, b) => a[1].at - b[1].at)[0];
      if (!due) break;
      pending.delete(due[0]);
      clock = due[1].at;
      due[1].fn();
    }
    clock = until;
  };
  const win = fakeTarget();
  const doc = fakeTarget();
  doc.visibilityState = "visible";
  doc.defaultView = win;
  const root = fakeTarget();
  root.ownerDocument = doc;
  const card = fakeElement("card", null);
  const label = fakeElement("label", card);
  const outside = fakeElement("outside", null);
  const fired = [];
  let vibrations = 0;
  const ctx = { window: win, document: doc, Date, Set, Array, Boolean };
  vm.createContext(ctx);
  vm.runInContext(pressHoldSource, ctx);
  const recognizer = ctx.fwCreatePressHold(Object.assign({
    root,
    holdMs: 450,
    slopPx: 10,
    timers,
    now: () => clock,
    vibrate: () => { vibrations += 1; },
    find: (t) => t.closest("card"),
    onHold: (el, info) => fired.push({ el, source: info.source }),
  }, extra || {}));
  // A tap handler registered after the recognizer (target phase in the browser).
  const taps = [];
  root.addEventListener("click", (e) => taps.push(e.target));
  const down = (props) => root.dispatch("pointerdown", Object.assign({ pointerId: 1, pointerType: "touch", isPrimary: true, button: 0, clientX: 100, clientY: 100, target: label }, props));
  const move = (props) => root.dispatch("pointermove", Object.assign({ pointerId: 1, clientX: 100, clientY: 100 }, props));
  const up = (props) => root.dispatch("pointerup", Object.assign({ pointerId: 1, target: label }, props));
  const click = (props) => root.dispatch("click", Object.assign({ target: label, detail: 1 }, props));
  return { ctx, recognizer, root, doc, win, card, label, outside, fired, taps, advance, down, move, up, click, pending, vibrations: () => vibrations };
}

test("tap shorter than holdMs is a normal click, never a hold", () => {
  const h = holdHarness();
  h.down();
  assert.ok(h.card.classList.contains("fw-hold-pressing"));
  assert.equal(h.card.props["--fw-hold-ms"], "450ms");
  h.advance(200);
  h.up();
  h.click();
  h.advance(1000);
  assert.equal(h.fired.length, 0);
  assert.equal(h.taps.length, 1);
  assert.equal(h.card.classList.contains("fw-hold-pressing"), false);
  assert.equal(h.pending.size, 0);
});

test("hold fires once, flashes, vibrates, and swallows only the release click", () => {
  const h = holdHarness();
  h.down();
  h.advance(449);
  assert.equal(h.fired.length, 0);
  h.advance(1);
  assert.equal(h.fired.length, 1);
  assert.equal(h.fired[0].source, "pointer");
  assert.equal(h.vibrations(), 1);
  assert.equal(h.card.classList.contains("fw-hold-pressing"), false);
  assert.ok(h.card.classList.contains("fw-hold-fired"));
  // Finger stays down well past the fire: the release click is still swallowed.
  h.advance(2000);
  assert.equal(h.card.classList.contains("fw-hold-fired"), false);
  h.up();
  const released = h.click();
  assert.equal(released.defaultPrevented, true);
  assert.equal(h.taps.length, 0);
  // The next tap is a normal click again.
  h.down({ pointerId: 2 });
  h.up({ pointerId: 2 });
  h.click();
  assert.equal(h.taps.length, 1);
  assert.equal(h.fired.length, 1);
});

test("movement past the slop cancels; jitter inside it does not", () => {
  const h = holdHarness();
  h.down();
  h.move({ clientX: 106, clientY: 106 });
  h.advance(450);
  assert.equal(h.fired.length, 1, "8.5px of jitter keeps the hold");
  h.up();
  h.down({ pointerId: 3 });
  h.move({ pointerId: 3, clientX: 100, clientY: 111 });
  assert.equal(h.card.classList.contains("fw-hold-pressing"), false);
  h.advance(1000);
  assert.equal(h.fired.length, 1);
});

test("a second pointer, pointercancel, scroll, blur and hidden page all cancel", () => {
  for (const cancel of [
    (h) => h.down({ pointerId: 9, isPrimary: false }),
    (h) => h.root.dispatch("pointercancel", { pointerId: 1 }),
    (h) => h.doc.dispatch("scroll", {}),
    (h) => h.win.dispatch("blur", {}),
    (h) => { h.doc.visibilityState = "hidden"; h.doc.dispatch("visibilitychange", {}); },
    (h) => h.root.dispatch("keydown", { key: "Escape", target: h.label }),
  ]) {
    const h = holdHarness();
    h.down();
    cancel(h);
    h.advance(1000);
    assert.equal(h.fired.length, 0, String(cancel));
    assert.equal(h.pending.size, 0, "no timer left behind");
  }
});

test("pointerup of another pointer does not end the hold", () => {
  const h = holdHarness();
  h.down();
  h.up({ pointerId: 7 });
  h.advance(450);
  assert.equal(h.fired.length, 1);
});

test("contextmenu is suppressed while holding and right after a fire, not otherwise", () => {
  const h = holdHarness();
  assert.equal(h.root.dispatch("contextmenu", { target: h.label }).defaultPrevented, false);
  h.down();
  assert.equal(h.root.dispatch("contextmenu", { target: h.label }).defaultPrevented, true);
  h.advance(450);
  assert.equal(h.root.dispatch("contextmenu", { target: h.label }).defaultPrevented, true);
  h.up();
  h.advance(1000);
  assert.equal(h.root.dispatch("contextmenu", { target: h.label }).defaultPrevented, false);
});

test("mouse right/middle buttons and filtered pointer types never start a hold", () => {
  const h = holdHarness();
  h.down({ pointerType: "mouse", button: 2 });
  h.advance(1000);
  assert.equal(h.fired.length, 0);
  h.down({ pointerType: "mouse", button: 0 });
  h.advance(450);
  assert.equal(h.fired.length, 1, "left mouse button holds on desktop");

  const t = holdHarness({ pointerTypes: ["touch", "pen"] });
  t.down({ pointerType: "mouse" });
  t.advance(1000);
  assert.equal(t.fired.length, 0);
  t.down({ pointerType: "pen", pointerId: 4 });
  t.advance(450);
  assert.equal(t.fired.length, 1);
});

test("pointerdown outside a target does nothing", () => {
  const h = holdHarness();
  h.down({ target: h.outside });
  h.advance(1000);
  assert.equal(h.fired.length, 0);
  assert.equal(h.pending.size, 0);
});

test("keyboard fallback: ContextMenu key and Shift+F10 fire, other keys do not", () => {
  const h = holdHarness();
  const plain = h.root.dispatch("keydown", { key: "F10", shiftKey: false, target: h.label });
  assert.equal(plain.defaultPrevented, false);
  const menu = h.root.dispatch("keydown", { key: "ContextMenu", target: h.label });
  assert.equal(menu.defaultPrevented, true);
  h.root.dispatch("keydown", { key: "F10", shiftKey: true, target: h.label });
  assert.deepEqual(h.fired.map((f) => f.source), ["keyboard", "keyboard"]);
  // A keyboard fire never eats the next click.
  h.click();
  assert.equal(h.taps.length, 1);
});

test("destroy removes every listener and clears pending timers", () => {
  const h = holdHarness();
  h.down();
  h.advance(450);
  h.recognizer.destroy();
  assert.equal(h.pending.size, 0);
  assert.equal(h.root.listeners.filter((l) => l.type !== "click" || l.options !== undefined).length, 0);
  assert.equal(h.doc.listeners.length, 0);
  assert.equal(h.win.listeners.length, 0);
  h.down();
  h.advance(1000);
  assert.equal(h.fired.length, 1);
});

// ---------------------------------------------------------------- review hardening (P2 findings)

test("Start stays disabled and locked while the post-empty-start status poll runs", async () => {
  const h = colabHarness();
  h.routes["/v1/colab/start"].push(jsonResponse(200, {}));
  h.routes["/v1/colab/status"].push(jsonResponse(200, { status: "starting", gpu_tier: "t4" }), jsonResponse(200, { status: "running", gpu_tier: "t4" }));
  await h.ctx.__fwColabStartAction("t4");
  assert.equal(h.ctx.__fwColabActionBusy, "watch");
  assert.match(h.html(), /data-colab-action="start" disabled aria-busy="true"/);
  assert.equal(await h.ctx.__fwColabStartAction("t4"), false, "a second POST cannot fire before the first poll returns");
  assert.equal(await h.ctx.__fwColabStopAction(), false);
  assert.equal(h.starts(), 1);
  await h.runTimers(); await flush();
  assert.equal(h.ctx.__fwColabActionBusy, "watch", "still polling while the daemon reports starting");
  await h.runTimers(); await flush();
  assert.equal(h.ctx.__fwColabActionBusy, false);
  assert.equal(h.rt().busy, false);
  assert.match(h.html(), /Running · T4/);
});

test("a cancelled or superseded status poll is discarded before it commits runtime state", async () => {
  const h = colabHarness();
  let release;
  h.routes["/v1/colab/status"].push(() => new Promise((r) => { release = () => r(jsonResponse(200, { status: "running", gpu_tier: "t4" })); }));
  h.ctx.__fwColabRuntime = { status: "starting", gpu_tier: "t4", busy: "starting" };
  let live = true;
  const pending = h.ctx.__fwRefreshColabStatus(true, () => live);
  await flush();
  live = false; // the watch was cancelled (token bumped) while the fetch was in flight
  release();
  assert.equal(await pending, null);
  assert.equal(h.rt().status, "starting", "the stale response did not overwrite the runtime");

  // A newer forced refresh wins over an older response that lands late.
  let releaseOld;
  h.routes["/v1/colab/status"].length = 0;
  h.routes["/v1/colab/status"].push(
    () => new Promise((r) => { releaseOld = () => r(jsonResponse(200, { status: "stopped", gpu_tier: "t4" })); }),
    jsonResponse(200, { status: "running", gpu_tier: "t4" }),
  );
  const older = h.ctx.__fwRefreshColabStatus(true);
  await flush();
  await h.ctx.__fwRefreshColabStatus(true);
  releaseOld();
  await older;
  assert.equal(h.rt().status, "running");
});

test("a hung status fetch is aborted by the per-request timeout", async () => {
  const h = colabHarness();
  let aborted = false;
  h.routes["/v1/colab/status"].push((init) => new Promise((_, reject) => {
    init.signal.addEventListener("abort", () => { aborted = true; reject(new Error("aborted")); });
  }));
  const pending = h.ctx.__fwRefreshColabStatus(true);
  await flush();
  assert.equal(aborted, false);
  await h.runTimers(); // the 15 s abort timer
  assert.equal(await pending, null);
  assert.equal(aborted, true);
  assert.match(h.rt().status_error, /could not reach \/v1\/colab\/status/);
});

test("Colab Stop keeps Stopping until the daemon reports stopped", async () => {
  const h = colabHarness();
  h.ctx.__fwColabRuntime = { status: "running", gpu_tier: "t4", busy: false };
  h.routes["/v1/colab/stop"].push(jsonResponse(200, { status: "stopping", gpu_tier: "t4" }));
  h.routes["/v1/colab/status"].push(jsonResponse(200, { status: "stopping", gpu_tier: "t4" }), jsonResponse(200, { status: "stopped", gpu_tier: "t4" }));
  const done = h.ctx.__fwColabStopAction();
  for (let i = 0; i < 6; i += 1) { await flush(); await h.runTimers(); }
  await done;
  assert.ok(h.toasts.includes("Colab is stopping…"));
  assert.ok(!h.toasts.some((t) => /Colab stopped/.test(t) && t !== "Colab stopped"));
  assert.equal(h.rt().status, "stopped");
  assert.equal(h.ctx.__fwColabActionBusy, false);
  h.ctx.__fwColabRuntime = { status: "stopping", gpu_tier: "t4", busy: false };
  assert.match(h.html(), /Stopping…/);
  assert.doesNotMatch(h.html(), /data-colab-action="start"(?![^>]*disabled)/);
});

test("Clear Lock button appears for an admission/teardown lock error and clears it", async () => {
  const h = colabHarness();
  h.ctx.__fwColabRuntime = { status: "stopped", gpu_tier: "t4", busy: false, last_error: "colab start failed: admission lock held by a dead run" };
  assert.match(h.html(), /data-colab-action="clear-lock"[^>]*>Clear Lock</);
  h.ctx.__fwColabRuntime = { status: "stopped", gpu_tier: "t4", busy: false, last_error: "colab start failed (exit 1): quota" };
  assert.doesNotMatch(h.html(), /clear-lock/);
  h.ctx.__fwColabRuntime = { status: "stopped", gpu_tier: "t4", busy: false, last_error: "teardown unverified; admission lock present" };
  h.routes["/v1/colab/clear-lock"].push(jsonResponse(200, { status: "stopped", gpu_tier: "t4" }));
  h.routes["/v1/colab/status"].push(jsonResponse(200, { status: "stopped", gpu_tier: "t4" }));
  await h.ctx.__fwColabClearLockAction();
  const call = h.calls.find((c) => c.url === "/v1/colab/clear-lock");
  assert.equal(call.method, "POST");
  assert.equal(h.toasts.at(-1), "Colab lock cleared");
  assert.equal(h.rt().last_error, undefined);
  assert.doesNotMatch(h.html(), /clear-lock|data-colab-last-error/);
  assert.equal(h.ctx.__fwColabActionBusy, false);
});

test("Clear Lock refused with 409 keeps the lock error and shows why", async () => {
  const h = colabHarness();
  h.ctx.__fwColabRuntime = { status: "stopped", gpu_tier: "t4", busy: false, last_error: "admission lock held" };
  h.routes["/v1/colab/clear-lock"].push(jsonResponse(409, { error: { code: "colab_state_conflict", message: "a Colab runner is still active" } }));
  h.routes["/v1/colab/status"].push(jsonResponse(200, { status: "stopped", gpu_tier: "t4", last_error: "admission lock held" }));
  await h.ctx.__fwColabClearLockAction();
  assert.match(h.toasts.at(-1), /^Could not clear the Colab lock: a Colab runner is still active \[colab_state_conflict, HTTP 409\]$/);
  const out = h.html();
  assert.match(out, /data-colab-last-error[^>]*>admission lock held · Clear lock refused: a Colab runner is still active/);
  assert.match(out, /data-colab-action="clear-lock"/);
});

test("press-hold swallows only the pointer release click, never a keyboard click", () => {
  const h = holdHarness();
  h.down(); h.advance(450); h.up();
  const kbd = h.click({ detail: 0 });
  assert.equal(kbd.defaultPrevented, false, "keyboard click (detail 0) is not swallowed");
  assert.equal(h.taps.length, 1);
  const released = h.click({ detail: 1 });
  assert.equal(released.defaultPrevented, true, "the pointer release click still is");
  assert.equal(h.taps.length, 1);
});

test("a second pointer outside the root cancels the hold; the document listener is cleaned up", () => {
  const h = holdHarness();
  assert.equal(h.doc.listeners.filter((l) => l.type === "pointerdown").length, 0, "nothing attached while idle");
  h.down();
  assert.equal(h.doc.listeners.filter((l) => l.type === "pointerdown").length, 1);
  h.doc.dispatch("pointerdown", { pointerId: 9, isPrimary: false, target: h.outside });
  assert.equal(h.card.classList.contains("fw-hold-pressing"), false);
  h.advance(1000);
  assert.equal(h.fired.length, 0);
  assert.equal(h.pending.size, 0);
  assert.equal(h.doc.listeners.filter((l) => l.type === "pointerdown").length, 0, "cancelled: listener removed");
  // Normal fire and release also detach it; the same pointer on the document does not cancel.
  h.down({ pointerId: 2 });
  h.doc.dispatch("pointerdown", { pointerId: 2, target: h.label });
  h.advance(450);
  assert.equal(h.fired.length, 1);
  assert.equal(h.doc.listeners.filter((l) => l.type === "pointerdown").length, 0, "fired: listener removed");
  h.up({ pointerId: 2 });
  h.down({ pointerId: 3 }); h.up({ pointerId: 3 });
  assert.equal(h.doc.listeners.filter((l) => l.type === "pointerdown").length, 0, "released: listener removed");
});

test("managed workers render one targeted stop and preserve the standing lease", async () => {
  const h = colabHarness();
  const fleet = {max_concurrent_runtimes: 2, cu_per_hour: 3.32, committed_cu: 12,
    runtimes: [
      {tier: "t4", runtime_id: "standing", pinned: true, lease_id: "keep", status: "running"},
      {tier: "l4", runtime_id: "worker", lease_id: "current", job: "<build>", status: "running"}
    ]};
  h.ctx.__fwColabRuntime = {status: "running", fleet};
  const markup = h.html();
  assert.match(markup, /3.32 CU\/hr/);
  assert.match(markup, /&lt;build&gt;/);
  assert.match(markup, /data-colab-limit/);
  assert.match(markup, /data-worker="1"/);
  assert.doesNotMatch(markup, /data-worker="0"|data-colab-action="stop"|data-colab-action="start"/);
  h.routes["/v1/colab/stop"].push(jsonResponse(200, {status: "running", fleet}));
  h.routes["/v1/colab/status"].push(jsonResponse(200, {status: "running", fleet}));
  const target = {runtime_id: "worker", lease_id: "current"};
  await h.ctx.__fwColabStopAction(target);
  assert.deepEqual(JSON.parse(h.calls[0].body), target);
});
