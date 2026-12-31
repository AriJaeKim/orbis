const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const SCRIPT_PATH = path.join(__dirname, "../web/assets/eight_item_polish.js");
const SCRIPT_SRC = fs.readFileSync(SCRIPT_PATH, "utf8");
const DISMISS_KEY = "fw_orb_chats_dismissed_v1";

function createClassList(initial = [], onWrite = () => {}, onRead = () => {}) {
  const set = new Set(initial);
  return {
    contains(name) {
      onRead(`classList.contains:${name}`);
      return set.has(name);
    },
    add(...names) {
      onWrite(`classList.add:${names.join(",")}`);
      for (const n of names) set.add(n);
    },
    remove(...names) {
      onWrite(`classList.remove:${names.join(",")}`);
      for (const n of names) set.delete(n);
    },
    toggle(name, force) {
      onWrite(`classList.toggle:${name}`);
      if (force === undefined) {
        if (set.has(name)) {
          set.delete(name);
          return false;
        }
        set.add(name);
        return true;
      }
      if (force) set.add(name);
      else set.delete(name);
      return Boolean(force);
    },
  };
}

function createHarness({
  innerWidth = 390,
  innerHeight = 844,
  initialStorage = {},
  navRect = { left: 260, right: 360, top: 760, height: 48, width: 100 },
  btnSize = { width: 112, height: 44 },
  withResizeObserver = true,
} = {}) {
  const store = new Map(Object.entries(initialStorage));
  const storageReads = [];
  const storageWrites = [];
  const localStorage = {
    getItem(key) {
      storageReads.push(key);
      return store.has(key) ? store.get(key) : null;
    },
    setItem(key, val) {
      storageWrites.push([key, String(val)]);
      store.set(key, String(val));
    },
    clear() {
      store.clear();
    },
  };

  let ops = [];
  let rectCalls = 0;
  let offsetCalls = 0;
  let getElementCalls = 0;
  let styleWrites = 0;
  let currentRect = { ...navRect };
  const listeners = new Map();
  const rafQueue = [];
  const resizeObservers = [];

  function addListener(map, type, fn) {
    if (!map.has(type)) map.set(type, []);
    map.get(type).push(fn);
  }
  function emit(map, type, event = {}) {
    for (const fn of map.get(type) || []) fn(event);
  }

  const navListeners = new Map();
  const nav = {
    classList: createClassList([], (op) => ops.push({ kind: "write", op })),
    getBoundingClientRect() {
      rectCalls += 1;
      ops.push({ kind: "read", op: "nav.getBoundingClientRect" });
      return { ...currentRect };
    },
    addEventListener(type, fn) {
      addListener(navListeners, type, fn);
    },
  };

  const tabOverview = {
    classList: createClassList([]),
  };

  let chatsBtn = null;
  const dismissListeners = new Map();
  const dismissBtn = {
    addEventListener(type, fn) {
      addListener(dismissListeners, type, fn);
    },
  };
  const openBtn = {
    addEventListener() {},
  };

  const elementsById = new Map([["tab-overview", tabOverview]]);
  const document = {
    body: {
      classList: createClassList([]),
      appendChild(el) {
        if (el.id) elementsById.set(el.id, el);
        return el;
      },
    },
    getElementById(id) {
      getElementCalls += 1;
      return elementsById.get(id) || null;
    },
    querySelector(sel) {
      if (sel === ".bottom-nav") return nav;
      return null;
    },
    createElement() {
      let leftVal = "";
      let topVal = "";
      const btnListeners = new Map();
      const el = {
        id: "",
        className: "",
        classList: createClassList(
          [],
          (op) => ops.push({ kind: "write", op }),
        ),
        style: {
          get left() {
            return leftVal;
          },
          set left(v) {
            styleWrites += 1;
            ops.push({ kind: "write", op: `style.left=${v}` });
            leftVal = v;
          },
          get top() {
            return topVal;
          },
          set top(v) {
            styleWrites += 1;
            ops.push({ kind: "write", op: `style.top=${v}` });
            topVal = v;
          },
        },
        get offsetWidth() {
          offsetCalls += 1;
          ops.push({ kind: "read", op: "chatsBtn.offsetWidth" });
          return el.classList.contains("is-hidden") ? 0 : btnSize.width;
        },
        get offsetHeight() {
          offsetCalls += 1;
          ops.push({ kind: "read", op: "chatsBtn.offsetHeight" });
          return el.classList.contains("is-hidden") ? 0 : btnSize.height;
        },
        setAttribute() {},
        querySelector(sel) {
          if (sel === ".fw-orb-chats-dismiss") return dismissBtn;
          if (sel === ".fw-orb-chats-open") return openBtn;
          return null;
        },
        addEventListener(type, fn) {
          addListener(btnListeners, type, fn);
        },
      };
      chatsBtn = el;
      return el;
    },
  };

  class FakeResizeObserver {
    constructor(cb) {
      this.cb = cb;
      this.targets = [];
      resizeObservers.push(this);
    }
    observe(target) {
      this.targets.push(target);
    }
  }

  let rafCount = 0;
  const windowObj = {
    innerWidth,
    innerHeight,
    localStorage,
    requestAnimationFrame(cb) {
      rafCount += 1;
      rafQueue.push(cb);
      return rafCount;
    },
    addEventListener(type, fn) {
      addListener(listeners, type, fn);
    },
    setTimeout(fn) {
      return fn;
    },
    clearTimeout() {},
  };
  if (withResizeObserver) {
    windowObj.ResizeObserver = FakeResizeObserver;
  }

  const context = {
    window: windowObj,
    document,
    localStorage,
    setTimeout: windowObj.setTimeout,
    clearTimeout: windowObj.clearTimeout,
  };
  vm.runInNewContext(SCRIPT_SRC, context, { filename: "eight_item_polish.js" });

  return {
    window: windowObj,
    nav,
    get chatsBtn() {
      return chatsBtn;
    },
    setNavRect(next) {
      currentRect = { ...next };
    },
    fireWindow(type, ev) {
      emit(listeners, type, ev);
    },
    clickDismiss() {
      emit(dismissListeners, "click", {
        preventDefault() {},
        stopPropagation() {},
      });
    },
    triggerResizeObserver(target, width, height) {
      for (const ro of resizeObservers) {
        if (ro.targets.includes(target)) {
          ro.cb([
            {
              target,
              borderBoxSize: [{ inlineSize: width, blockSize: height }],
              contentRect: { width, height },
            },
          ]);
        }
      }
    },
    flushRaf() {
      const pending = rafQueue.splice(0, rafQueue.length);
      for (const cb of pending) cb();
      return pending.length;
    },
    pendingRafCount() {
      return rafQueue.length;
    },
    resetMetrics() {
      ops = [];
      rectCalls = 0;
      offsetCalls = 0;
      getElementCalls = 0;
      styleWrites = 0;
      rafCount = 0;
      storageReads.length = 0;
    },
    metrics() {
      return {
        ops: [...ops],
        rectCalls,
        offsetCalls,
        getElementCalls,
        styleWrites,
        rafCount,
        dismissReads: storageReads.filter((k) => k === DISMISS_KEY).length,
        allStorageReads: [...storageReads],
        storageWrites: [...storageWrites],
      };
    },
  };
}

test("caches dismissed in memory with zero localStorage.getItem calls on pointermove and updates on storage events", () => {
  const h = createHarness({ innerWidth: 390 });
  assert.equal(h.metrics().dismissReads, 1, "should read dismissed flag exactly once at init");
  assert.equal(h.chatsBtn.classList.contains("is-hidden"), false);

  h.resetMetrics();
  for (let i = 0; i < 100; i += 1) {
    h.fireWindow("pointermove");
  }
  assert.equal(h.flushRaf(), 1);
  assert.equal(h.metrics().dismissReads, 0, "zero localStorage.getItem reads across 100 pointermove events");

  // Dismiss via button updates in-memory cache and skips pointermove completely.
  h.clickDismiss();
  assert.equal(h.chatsBtn.classList.contains("is-hidden"), true);
  h.resetMetrics();
  for (let i = 0; i < 20; i += 1) {
    h.fireWindow("pointermove");
  }
  assert.equal(h.metrics().dismissReads, 0);
  assert.equal(h.metrics().rafCount, 0, "dismissed bubble should not schedule rAF on pointermove");
  assert.equal(h.metrics().rectCalls, 0);

  // Unrelated storage key does not touch localStorage or schedule sync.
  h.fireWindow("storage", { key: "other.key", newValue: "0" });
  assert.equal(h.metrics().dismissReads, 0);
  assert.equal(h.metrics().rafCount, 0);

  // Cross-tab storage event restores visibility without calling localStorage.getItem.
  h.fireWindow("storage", { key: DISMISS_KEY, newValue: "0" });
  assert.equal(h.metrics().dismissReads, 0);
  assert.equal(h.flushRaf(), 1);
  assert.equal(h.chatsBtn.classList.contains("is-hidden"), false);

  // Cross-tab storage event dismisses again.
  h.fireWindow("storage", { key: DISMISS_KEY, newValue: "1" });
  assert.equal(h.flushRaf(), 1);
  assert.equal(h.chatsBtn.classList.contains("is-hidden"), true);

  // localStorage.clear() (key === null) re-reads once and restores.
  h.window.localStorage.clear();
  h.resetMetrics();
  h.fireWindow("storage", { key: null, newValue: null });
  assert.equal(h.metrics().dismissReads, 1);
  assert.equal(h.flushRaf(), 1);
  assert.equal(h.chatsBtn.classList.contains("is-hidden"), false);
});

test("coalesces bursts of pointermove events to at most one rAF layout pass per frame", () => {
  const h = createHarness({ innerWidth: 390 });
  h.resetMetrics();

  for (let i = 0; i < 60; i += 1) {
    h.fireWindow("pointermove");
  }
  assert.equal(h.metrics().rafCount, 1, "60 pointermove events coalesce to 1 requestAnimationFrame");
  assert.equal(h.metrics().rectCalls, 0, "no synchronous layout before rAF fires");

  assert.equal(h.flushRaf(), 1);
  assert.equal(h.metrics().rectCalls, 1, "at most 1 getBoundingClientRect per frame");

  // Second frame burst also coalesces to 1 pass.
  h.resetMetrics();
  for (let i = 0; i < 40; i += 1) {
    h.fireWindow("pointermove");
  }
  assert.equal(h.metrics().rafCount, 1);
  assert.equal(h.flushRaf(), 1);
  assert.equal(h.metrics().rectCalls, 1);
});

test("early-returns on desktop (> 1023px) without touching DOM, layout, rAF, or localStorage", () => {
  const h = createHarness({ innerWidth: 1280 });
  assert.equal(h.chatsBtn.classList.contains("is-hidden"), true);
  h.resetMetrics();

  for (let i = 0; i < 50; i += 1) {
    h.fireWindow("pointermove");
  }
  const m = h.metrics();
  assert.equal(m.rafCount, 0);
  assert.equal(m.rectCalls, 0);
  assert.equal(m.offsetCalls, 0);
  assert.equal(m.getElementCalls, 0);
  assert.equal(m.styleWrites, 0);
  assert.equal(m.dismissReads, 0);
  assert.deepEqual(m.ops, []);
});

test("separates all layout reads before any DOM write and reuses cached dimensions", () => {
  const h = createHarness({ innerWidth: 390, btnSize: { width: 112, height: 44 } });
  const initOps = h.metrics().ops;
  const initLastRead = initOps.map((o) => o.kind).lastIndexOf("read");
  const initFirstWrite = initOps.findIndex((o) => o.kind === "write");
  assert.ok(initLastRead >= 0 && initFirstWrite > initLastRead,
    `expected all reads before first write at init, got ${JSON.stringify(initOps)}`);

  // Subsequent frame with identical nav rect writes zero styles and does zero offset reads.
  h.resetMetrics();
  h.fireWindow("pointermove");
  h.flushRaf();
  let m = h.metrics();
  assert.equal(m.offsetCalls, 0, "cached button dimensions should skip offsetWidth/offsetHeight");
  assert.equal(m.styleWrites, 0, "unchanged coordinates should skip style writes");

  // Move nav to new position: read completes before write, style updates to new coordinates.
  h.setNavRect({ left: 20, right: 120, top: 700, height: 48, width: 100 });
  h.resetMetrics();
  h.fireWindow("pointermove");
  h.flushRaf();
  m = h.metrics();
  const lastRead = m.ops.map((o) => o.kind).lastIndexOf("read");
  const firstWrite = m.ops.findIndex((o) => o.kind === "write");
  assert.ok(lastRead >= 0 && firstWrite > lastRead,
    `expected all reads before first write on move, got ${JSON.stringify(m.ops)}`);
  assert.equal(m.offsetCalls, 0);
  assert.equal(h.chatsBtn.style.left, "128px");
  assert.equal(h.chatsBtn.style.top, "702px");

  // ResizeObserver updates cached dimensions cleanly and schedules a single rAF reposition.
  h.resetMetrics();
  h.triggerResizeObserver(h.chatsBtn, 120, 40);
  assert.equal(h.flushRaf(), 1);
  assert.equal(h.metrics().offsetCalls, 0);
  assert.equal(h.chatsBtn.style.top, "704px");
});

for (const pressureFirst of [true, false]) {
  test("one status slot prioritizes ESTOP and exposes every alert, pressure first = " + pressureFirst, async t => {
    const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
    const dom = new JSDOM('<div id="fwRightPaneInbox"></div><span id="demoBrandBadge">LIVE</span>' +
      '<div id="fwLoopsBanner"></div><div id="fwEngineLoopsStatusBanner"></div><div id="fleet-safety"></div>',
      { url: "https://localhost", pretendToBeVisual: true, runScripts: "outside-only" });
    const w = dom.window, doc = w.document;
    t.after(() => w.close());
    w.__fwEstopNoAutoInit = true;
    let poll, drawer, reading = { memory: { level: "critical" } };
    w.__fwOpenRightDrawer = tab => { drawer = tab; };
    w.setInterval = fn => { poll = fn; };
    const first = Promise.withResolvers();
    w.fetch = async () => ({ ok: true, json: async () => { first.resolve(); return reading; } });
    const load = name => {
      const filename = path.join(__dirname, "../web/assets", name + ".js");
      vm.runInContext(fs.readFileSync(filename, "utf8"), dom.getInternalVMContext(), {
        filename, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
      });
    };
    async function startPressure() {
      load("memory_pressure_banner");
      await first.promise;
      await new Promise(setImmediate);
      await poll();
    }
    if (pressureFirst) await startPressure();
    load("estop_banner");
    const { banner, render } = w.fwEstopBanner.mount({ document: doc, autoRefresh: false });
    if (!pressureFirst) await startPressure();
    w.dispatchEvent(new w.Event("offline"));
    render({ active: true, canControl: true, reason: "<script>pause</script>" });
    assert.equal(doc.querySelectorAll(".fw-status-slot").length, 1);
    assert.equal(banner.style.height, "36px");
    assert.equal(banner.style.display, "flex");
    assert.match(w.fwEstopBannerText.textContent, /^ESTOP/);
    assert.equal(w.fwEstopBannerResumeBtn.hidden, false);
    assert.equal(w.fwStatusMore.textContent, "+2 alerts");
    w.fwStatusMore.click();
    assert.equal(drawer, "inbox");
    assert.equal(w.fwActiveAlerts.children.length, 3);
    assert.equal(w.fwActiveAlerts.querySelector("script"), null);
    render({ active: false });
    assert.match(w.fwEstopBannerText.textContent, /memory is critically low/);
    assert.equal(w.fwEstopBannerResumeBtn.hidden, true);
    assert.ok(banner.classList.contains("is-bad"));
    reading = { disk: { level: "warning" }, memory: { level: "critical" } };
    await poll();
    await poll();
    w.fwStatusAction.click();
    assert.match(w.fwEstopBannerText.textContent, /offline/);
    w.dispatchEvent(new w.Event("online"));
    assert.match(w.fwEstopBannerText.textContent, /disk space is running low/);
    assert.ok(banner.classList.contains("is-warn"));
    w.dispatchEvent(new w.Event("fw:live-disconnected"));
    assert.match(w.fwEstopBannerText.textContent, /disconnected/);
    w.dispatchEvent(new w.Event("fw:live-connected"));
    w.fwStatusAction.click();
    for (const node of [w.fwLoopsBanner, w.fwEngineLoopsStatusBanner]) {
      node.textContent = "Loop paused";
      node.className = "is-warn";
    }
    await Promise.resolve();
    assert.equal(w.fwActiveAlerts.children.length, 1);
    assert.equal(w.fwEstopBannerText.textContent, "Loop paused");
    w.fwLoopsBanner.className = w.fwEngineLoopsStatusBanner.className = "is-ok";
    await Promise.resolve();
    assert.equal(banner.style.display, "none");
    assert.equal(banner.hidden, true);
    assert.equal(w.fwActiveAlerts.hidden, true);
  });
}
