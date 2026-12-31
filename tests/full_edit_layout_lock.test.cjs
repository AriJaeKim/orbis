const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const read = (file) => readFileSync(join(__dirname, "..", file), "utf8").replace(/\r\n/g, "\n");
const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");
const resizeCss = read("web/assets/styles/desktop-resize-universal.css");

function slice(start, end, source = html) {
  const a = source.indexOf(start);
  const b = source.indexOf(end, a);
  assert.ok(a >= 0 && b > a, `missing slice markers: ${start} .. ${end}`);
  return source.slice(a, b);
}

function makeEl(tag = "div", id = "") {
  const classes = new Set();
  const attrs = new Map();
  const listeners = new Map();
  const el = {
    tagName: tag.toUpperCase(),
    id,
    nodeType: 1,
    children: [],
    parentElement: null,
    dataset: {},
    draggable: false,
    offsetWidth: 400,
    offsetHeight: 120,
    offsetParent: {},
    clientWidth: 900,
    isConnected: true,
    innerHTML: "",
    textContent: "",
    title: "",
    type: "",
    _captured: new Set(),
    classList: {
      add(...names) { names.forEach((n) => classes.add(n)); },
      remove(...names) { names.forEach((n) => classes.delete(n)); },
      contains: (name) => classes.has(name),
      toggle(name, on) {
        const next = on === undefined ? !classes.has(name) : !!on;
        if (next) classes.add(name);
        else classes.delete(name);
        return next;
      },
    },
    get className() { return [...classes].join(" "); },
    set className(val) {
      classes.clear();
      String(val || "").split(/\s+/).filter(Boolean).forEach((n) => classes.add(n));
    },
    style: {
      _map: new Map(),
      setProperty(k, v) { this._map.set(k, String(v)); this[k] = String(v); },
      getPropertyValue(k) { return this._map.get(k) || ""; },
      removeProperty(k) { this._map.delete(k); delete this[k]; },
    },
    setAttribute(k, v) { attrs.set(k, String(v)); },
    getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
    removeAttribute(k) { attrs.delete(k); },
    hasAttribute(k) {
      if (k === "data-size-card") return el.dataset.sizeCard !== undefined;
      if (k === "data-fw-collapsed") return attrs.has(k);
      return attrs.has(k);
    },
    toggleAttribute(k, on) {
      const next = on === undefined ? !attrs.has(k) : !!on;
      if (next) attrs.set(k, ""); else attrs.delete(k);
      return next;
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      const list = listeners.get(type);
      if (!list) return;
      const idx = list.indexOf(fn);
      if (idx >= 0) list.splice(idx, 1);
    },
    dispatch(type, props = {}) {
      const ev = Object.assign({
        type,
        target: el,
        defaultPrevented: false,
        stopped: false,
        preventDefault() { ev.defaultPrevented = true; },
        stopPropagation() { ev.stopped = true; },
      }, props);
      if (type === "pointerdown" && typeof el.onpointerdown === "function") el.onpointerdown(ev);
      if (type === "pointermove" && typeof el.onpointermove === "function") el.onpointermove(ev);
      if (type === "pointerup" && typeof el.onpointerup === "function") el.onpointerup(ev);
      if (type === "pointercancel" && typeof el.onpointercancel === "function") el.onpointercancel(ev);
      for (const fn of (listeners.get(type) || []).slice()) fn(ev);
      return ev;
    },
    setPointerCapture(pid) { el._captured.add(pid); },
    hasPointerCapture(pid) { return el._captured.has(pid); },
    releasePointerCapture(pid) { el._captured.delete(pid); },
    append(...items) {
      for (const item of items) {
        if (item.parentElement) item.remove();
        item.parentElement = el;
        el.children.push(item);
      }
    },
    appendChild(item) { el.append(item); return item; },
    insertBefore(item, ref) {
      if (item.parentElement) item.remove();
      item.parentElement = el;
      const idx = ref ? el.children.indexOf(ref) : -1;
      if (idx >= 0) el.children.splice(idx, 0, item);
      else el.children.push(item);
      return item;
    },
    before(other) {
      if (!el.parentElement) return;
      el.parentElement.insertBefore(other, el);
    },
    after(other) {
      if (!el.parentElement) return;
      const idx = el.parentElement.children.indexOf(el);
      const next = el.parentElement.children[idx + 1] || null;
      el.parentElement.insertBefore(other, next);
    },
    remove() {
      if (!el.parentElement) return;
      const idx = el.parentElement.children.indexOf(el);
      if (idx >= 0) el.parentElement.children.splice(idx, 1);
      el.parentElement = null;
    },
    get nextSibling() {
      if (!el.parentElement) return null;
      const idx = el.parentElement.children.indexOf(el);
      return idx >= 0 ? (el.parentElement.children[idx + 1] || null) : null;
    },
    contains(other) {
      let cur = other;
      while (cur) {
        if (cur === el) return true;
        cur = cur.parentElement;
      }
      return false;
    },
    matches(sel) {
      return String(sel).split(",").some((part) => {
        const s = part.trim();
        if (!s) return false;
        if (s.startsWith(".")) return classes.has(s.slice(1));
        if (s.startsWith("#")) return el.id === s.slice(1);
        if (s === "[data-size-card]") return el.dataset.sizeCard !== undefined;
        if (s === "[data-fw-inner-item]") return el.dataset.fwInnerItem !== undefined;
        if (s === "[data-fleet-top-btn]") return attrs.has("data-fleet-top-btn");
        return el.tagName.toLowerCase() === s.toLowerCase();
      });
    },
    closest(sel) {
      let cur = el;
      while (cur) {
        if (typeof cur.matches === "function" && cur.matches(sel)) return cur;
        cur = cur.parentElement;
      }
      return null;
    },
    querySelector(sel) {
      const all = el.querySelectorAll(sel);
      return all[0] || null;
    },
    querySelectorAll(sel) {
      const directOnly = sel.startsWith(":scope > ");
      const clean = directOnly ? sel.slice(":scope > ".length) : sel;
      const out = [];
      const walk = (node, depth) => {
        for (const child of node.children) {
          if (child.matches(clean)) out.push(child);
          if (!directOnly || depth === 0) {
            if (!directOnly) walk(child, depth + 1);
          }
        }
      };
      walk(el, 0);
      return out;
    },
    getBoundingClientRect() {
      return el._rect || { left: 0, top: 0, right: 400, bottom: 120, width: 400, height: 120 };
    },
    getClientRects() { return [el.getBoundingClientRect()]; },
    focus() {},
  };
  return el;
}

function makeDataTransfer(initial = {}) {
  const data = new Map(Object.entries(initial));
  return {
    effectAllowed: "none",
    get types() { return [...data.keys()]; },
    setData(k, v) { data.set(k, String(v)); },
    getData(k) { return data.get(k) || ""; },
  };
}

test("CSS hides drag/resize handles and HTML removes hardcoded draggable when Full Edit is OFF", () => {
  const htmlRuleRe = new RegExp(
    [
      'html body:not\\(\\.fw-full-edit\\) \\.fw-resize-edge,',
      'html body:not\\(\\.fw-full-edit\\) \\.fw-grid-drag-handle,',
      'html body:not\\(\\.fw-full-edit\\) \\.fw5-tile-handle',
      '\\{display:none!important;pointer-events:none!important\\}',
    ].join('\\s*')
  );
  const cssRuleRe = new RegExp(
    [
      'body:not\\(\\.fw-full-edit\\) \\.fw-grid-drag-handle,\\s*',
      'html\\[data-mode\\] body:not\\(\\.fw-full-edit\\) \\.fw-resize-edge,\\s*',
      'html\\[data-mode\\] body:not\\(\\.fw-full-edit\\) \\.fw5-tile-handle \\{\\s*',
      'display: none !important;\\s*pointer-events: none !important;\\s*\\}',
    ].join('')
  );
  assert.match(html, htmlRuleRe);
  assert.match(resizeCss, cssRuleRe);
  assert.doesNotMatch(html, /id="fleetAddAnyProviderBtn"[^>]*draggable="true"/);
  assert.doesNotMatch(html, /id="fleetViewJsonBtn"[^>]*draggable="true"/);
});

test("desktop 2D grid cards, resize edges, inner items, and long-press reorder are blocked when Full Edit is OFF and work when ON", () => {
  const body = makeEl("body", "body");
  const docEl = makeEl("html", "html");
  const grid = makeEl("div", "overviewGrid");
  grid._rect = { left: 0, top: 0, right: 960, bottom: 600, width: 960, height: 600 };
  grid.offsetWidth = 960;

  const cardA = makeEl("section", "cardA");
  cardA._rect = { left: 0, top: 0, right: 480, bottom: 120, width: 480, height: 120 };
  const headA = makeEl("div");
  headA.className = "panel-head";
  const inner1 = makeEl("div", "inner1");
  const inner2 = makeEl("div", "inner2");
  cardA.append(headA, inner1, inner2);

  const cardB = makeEl("section", "cardB");
  cardB._rect = { left: 480, top: 0, right: 960, bottom: 120, width: 480, height: 120 };
  grid.append(cardA, cardB);

  const fleetBtn = makeEl("button", "fleetAddAnyProviderBtn");
  fleetBtn.setAttribute("data-fleet-top-btn", "add-provider");
  const tileHandle = makeEl("button", "tileHandle");
  tileHandle.className = "fw5-tile-handle";
  const openSettingsBtn = makeEl("button", "openSettingsBtn");
  body.append(grid, fleetBtn, tileHandle, openSettingsBtn);

  const docListeners = new Map();
  const winListeners = new Map();
  const addL = (m, t, fn) => { if (!m.has(t)) m.set(t, []); m.get(t).push(fn); };
  const remL = (m, t, fn) => { const a = m.get(t); if (!a) return; const i = a.indexOf(fn); if (i >= 0) a.splice(i, 1); };
  const fire = (m, t, ev) => { for (const fn of (m.get(t) || []).slice()) fn(ev); };

  const document = {
    body,
    documentElement: docEl,
    createElement: (tag) => makeEl(tag),
    getElementById: (id) => {
      if (id === "openSettingsBtn") return openSettingsBtn;
      if (id === "overviewGrid") return grid;
      return null;
    },
    querySelector: () => null,
    querySelectorAll: (sel) => body.querySelectorAll(sel),
    addEventListener: (t, fn) => addL(docListeners, t, fn),
    removeEventListener: (t, fn) => remL(docListeners, t, fn),
  };

  const savedStore = new Map();
  const store = {
    get: (k) => savedStore.get(k),
    set: (k, v) => savedStore.set(k, JSON.parse(JSON.stringify(v))),
  };

  let layoutSaves = 0;
  let timers = [];
  const windowObj = {
    addEventListener: (t, fn) => addL(winListeners, t, fn),
    removeEventListener: (t, fn) => remL(winListeners, t, fn),
    dispatchEvent: (ev) => fire(winListeners, ev.type, ev),
  };

  class FakeCustomEvent {
    constructor(type, opts) { this.type = type; this.detail = opts && opts.detail; }
  }
  class FakeMutationObserver {
    observe() {}
  }

  const gridSection = new Map([[grid, "overview"]]);
  const code = slice("  const sizeKey = \"fw.desktopGrid.v1\";", "  function gridInfo() {");
  const ctx = vm.createContext({
    document,
    window: windowObj,
    CustomEvent: FakeCustomEvent,
    MutationObserver: FakeMutationObserver,
    matchMedia: () => ({ matches: true, addEventListener() {} }),
    getComputedStyle: () => ({ display: "block", columnGap: "8", rowGap: "8" }),
    requestAnimationFrame: (fn) => { fn(); return 1; },
    setTimeout: (fn, ms) => { timers.push({ fn, ms }); return timers.length; },
    clearTimeout: (id) => { if (timers[id - 1]) timers[id - 1].fn = null; },
    store,
    toast: () => {},
    stampIds: () => {},
    addBars: () => {},
    keyedContainers: () => [{ c: grid, items: [{ el: cardA, id: "cardA" }, { el: cardB, id: "cardB" }] }],
    containers: () => [grid],
    cardsOf: (c) => c.children.filter((el) => el === cardA || el === cardB),
    isCard: (el) => el === cardA || el === cardB,
    cardId: (el) => el.id,
    gridSection,
    SECTIONS: [{ key: "overview", root: "#overviewGrid" }],
    sectionContainers: () => [grid],
    LAYOUTS_KEY: "fw.layouts",
    CFG: { layoutKey: "fw.layout", holdMs: 420, holdSlopPx: 10 },
    IGNORE: "button, input",
    readLayouts: () => ({}),
    applyLayout: () => {},
    serverToggles: async () => null,
    saveLayout: async () => { layoutSaves += 1; return { ok: true }; },
    resetSection: () => {},
    resetDesktopSections: () => {},
  });

  vm.runInContext(code + "\ninitGrid();", ctx);

  const editBtn = body.children.find((el) => el.id === "fwFullEdit");
  assert.ok(editBtn, "Full Edit toggle button mounted");
  const dragHandleA = cardA.children.find((el) => el.classList.contains("fw-grid-drag-handle"));
  const resizeEdgeA = cardA.children.find((el) => el.classList.contains("fw-resize-edge") && el.dataset.axis === "x");
  assert.ok(dragHandleA && resizeEdgeA, "cardA drag handle and resize edge created");

  // --- Full Edit OFF ---
  assert.equal(body.classList.contains("fw-full-edit"), false);
  assert.equal(inner1.draggable, false);
  assert.equal(inner2.draggable, false);

  const colBefore = cardA.style.getPropertyValue("--fw-col");
  const colsBefore = cardA.style.getPropertyValue("--fw-columns");

  // 1) Drag handle pointerdown ignored
  dragHandleA.dispatch("pointerdown", { button: 0, pointerId: 1, clientX: 50, clientY: 20 });
  fire(winListeners, "pointermove", { pointerId: 1, clientX: 300, clientY: 140, preventDefault() {} });
  fire(winListeners, "pointerup", { pointerId: 1, clientX: 300, clientY: 140 });
  assert.equal(cardA.style.getPropertyValue("--fw-col"), colBefore);
  assert.equal(savedStore.has("fw.desktopGrid.v1"), false);

  // 2) Card header pointerdown ignored
  cardA.dispatch("pointerdown", { button: 0, pointerId: 2, clientX: 50, clientY: 20, target: headA });
  fire(winListeners, "pointermove", { pointerId: 2, clientX: 350, clientY: 160, preventDefault() {} });
  fire(winListeners, "pointerup", { pointerId: 2, clientX: 350, clientY: 160 });
  assert.equal(cardA.style.getPropertyValue("--fw-col"), colBefore);

  // 3) Resize edge pointerdown ignored
  resizeEdgeA.dispatch("pointerdown", { button: 0, pointerId: 3, clientX: 480, clientY: 50 });
  assert.equal(cardA.classList.contains("is-resizing"), false);
  assert.equal(resizeEdgeA._captured.size, 0);
  resizeEdgeA.dispatch("pointermove", { pointerId: 3, clientX: 680, clientY: 50 });
  resizeEdgeA.dispatch("pointerup", { pointerId: 3, clientX: 680, clientY: 50 });
  assert.equal(cardA.style.getPropertyValue("--fw-columns"), colsBefore);
  assert.equal(savedStore.has("fw.desktopGrid.v1"), false);

  // 4) Inner item dragstart + drop ignored
  const dtOff = makeDataTransfer();
  const dsOff = inner1.dispatch("dragstart", { target: inner1, dataTransfer: dtOff });
  assert.equal(dsOff.defaultPrevented, true);
  assert.equal(dtOff.getData("text/fw-inner"), "");
  inner2.dispatch("drop", { dataTransfer: makeDataTransfer({ "text/fw-inner": inner1.dataset.fwInnerToken }) });
  assert.deepEqual(cardA.children.filter((c) => c === inner1 || c === inner2), [inner1, inner2]);
  assert.equal(savedStore.has("fw.desktopGrid.v1.order"), false);

  // 5) Document long-press card reorder ignored
  timers = [];
  fire(docListeners, "pointerdown", { button: 0, pointerId: 4, clientX: 100, clientY: 40, target: cardA });
  assert.equal(cardA.classList.contains("fwx-holding"), false);
  assert.equal(timers.length, 0);
  assert.equal(layoutSaves, 0);

  // --- Toggle Full Edit ON ---
  editBtn.onclick();
  assert.equal(body.classList.contains("fw-full-edit"), true);
  assert.equal(inner1.draggable, true);
  assert.equal(inner2.draggable, true);
  assert.equal(fleetBtn.draggable, true);
  assert.equal(tileHandle.draggable, true);

  // 1) Resize works when Full Edit ON
  resizeEdgeA.dispatch("pointerdown", { button: 0, pointerId: 10, clientX: 480, clientY: 50 });
  assert.equal(cardA.classList.contains("is-resizing"), true);
  resizeEdgeA.dispatch("pointermove", { pointerId: 10, clientX: 600, clientY: 50 });
  resizeEdgeA.dispatch("pointerup", { pointerId: 10, clientX: 600, clientY: 50 });
  assert.notEqual(cardA.style.getPropertyValue("--fw-columns"), colsBefore);
  assert.equal(savedStore.has("fw.desktopGrid.v1"), true);

  // 2) Drag handle 2D move works when Full Edit ON
  const rowBeforeMove = cardA.style.getPropertyValue("--fw-row");
  dragHandleA.dispatch("pointerdown", { button: 0, pointerId: 11, clientX: 50, clientY: 20 });
  fire(winListeners, "pointermove", { pointerId: 11, clientX: 50, clientY: 260, preventDefault() {} });
  fire(winListeners, "pointerup", { pointerId: 11, clientX: 50, clientY: 260 });
  assert.notEqual(cardA.style.getPropertyValue("--fw-row"), rowBeforeMove);

  // 3) Inner item reorder works when Full Edit ON
  const dtOn = makeDataTransfer();
  inner2.dispatch("dragstart", { target: inner2, dataTransfer: dtOn });
  assert.equal(dtOn.getData("text/fw-inner"), inner2.dataset.fwInnerToken);
  inner1.dispatch("drop", { dataTransfer: dtOn });
  assert.deepEqual(cardA.children.filter((c) => c === inner1 || c === inner2), [inner2, inner1]);
  assert.equal(savedStore.has("fw.desktopGrid.v1.order"), true);

  // --- Toggle Full Edit back OFF ---
  editBtn.onclick();
  assert.equal(body.classList.contains("fw-full-edit"), false);
  assert.equal(inner1.draggable, false);
  assert.equal(inner2.draggable, false);
  assert.equal(fleetBtn.draggable, false);
  assert.equal(tileHandle.draggable, false);
});

test("Fleet top buttons cannot be reordered via drag or press-hold when Full Edit is OFF, and can when ON", () => {
  const body = makeEl("body", "body");
  const headRow = makeEl("div");
  headRow.className = "fleet-head-row";
  const bar = makeEl("div", "fleetTopActionsBar");
  const btn1 = makeEl("button", "fleetAddAnyProviderBtn");
  btn1.setAttribute("data-fleet-top-btn", "add-provider");
  const btn2 = makeEl("button", "fleetViewJsonBtn");
  btn2.setAttribute("data-fleet-top-btn", "view-json");
  const moveBtn = makeEl("button", "fleetMoveTopBtnsBtn");
  bar.append(btn1, btn2, moveBtn);
  headRow.append(bar);
  body.append(headRow);

  const ls = new Map();
  let pressHoldOpts = null;
  const code = slice("  (function wireMovableFleetTopButtons() {", "  function ensureBackingFileChips() {");
  vm.runInNewContext(code, {
    document: {
      body,
      getElementById: (id) => (id === "fleetTopActionsBar" ? bar : id === "fleetMoveTopBtnsBtn" ? moveBtn : null),
    },
    window: {
      __fwCreatePressHold: (opts) => { pressHoldOpts = opts; },
    },
    localStorage: {
      getItem: (k) => (ls.has(k) ? ls.get(k) : null),
      setItem: (k, v) => ls.set(k, String(v)),
    },
    showToast: () => {},
  });

  // Full Edit OFF
  assert.equal(btn1.draggable, false);
  assert.equal(btn2.draggable, false);
  const dsOff = btn1.dispatch("dragstart", {});
  assert.equal(dsOff.defaultPrevented, true);
  btn2.dispatch("drop", {});
  assert.deepEqual(bar.children.slice(0, 2), [btn1, btn2]);
  assert.equal(ls.has("fw.fleetTopBtnOrder"), false);
  assert.equal(pressHoldOpts.find(btn2), null);
  pressHoldOpts.onHold(btn2);
  assert.deepEqual(bar.children.slice(0, 2), [btn1, btn2]);

  // Full Edit ON
  body.classList.add("fw-full-edit");
  const dsOn = btn1.dispatch("dragstart", {});
  assert.equal(dsOn.defaultPrevented, false);
  btn2.dispatch("drop", {});
  assert.deepEqual(bar.children.slice(0, 2), [btn2, btn1]);
  assert.equal(ls.get("fw.fleetTopBtnOrder"), JSON.stringify(["view-json", "add-provider"]));
});

test("Visualizer tile handles cannot move tiles when Full Edit is OFF, and can when ON", () => {
  const body = makeEl("body", "body");
  const grid = makeEl("div", "vizGrid");
  body.append(grid);
  const tiles = [];
  const moves = [];

  const code = slice("  function addTile(mode, persist) {", "  /* ── Live feed from the W3 suite ── */");
  const ctx = vm.createContext({
    document: { body },
    tiles,
    CFG5: { limit: 6, modes: [["graph", "Graph"], ["pulse", "Pulse"]] },
    MODE_IDS: new Set(["graph", "pulse"]),
    ensureGrid: () => true,
    grid,
    el: (tag, cls, text) => {
      const node = makeEl(tag);
      if (cls) node.className = cls;
      if (text) node.textContent = text;
      return node;
    },
    relabel: () => {},
    syncDupButtons: () => {},
    paint: () => {},
    writeStore: () => {},
    teardown: () => {},
    nextMode: () => "graph",
    primary: { select: null },
    model: null,
    dragging: null,
    moveTile: (tile, idx) => moves.push({ tile, idx }),
  });
  vm.runInContext(code, ctx);

  const t1 = ctx.addTile("graph", false);
  const t2 = ctx.addTile("pulse", false);
  const h1 = t1.card.querySelector(".fw5-tile-handle");
  assert.ok(h1, "tile handle created");

  // Full Edit OFF
  assert.equal(h1.draggable, false);
  h1.dispatch("keydown", { key: "ArrowRight" });
  const dsOff = h1.dispatch("dragstart", { dataTransfer: makeDataTransfer() });
  assert.equal(dsOff.defaultPrevented, true);
  t2.card.dispatch("drop", {});
  assert.equal(moves.length, 0);

  // Full Edit ON
  body.classList.add("fw-full-edit");
  h1.dispatch("keydown", { key: "ArrowRight" });
  assert.equal(moves.length, 1);
  assert.equal(moves[0].idx, 1);

  const dsOn = h1.dispatch("dragstart", { dataTransfer: makeDataTransfer() });
  assert.equal(dsOn.defaultPrevented, false);
  t2.card.dispatch("drop", {});
  assert.equal(moves.length, 2);
  assert.equal(moves[1].tile, t1);
  assert.equal(moves[1].idx, 1);
});
