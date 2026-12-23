const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");

function section(start, end) {
  const from = html.indexOf(start);
  const to = html.indexOf(end, from);
  assert.ok(from >= 0 && to > from);
  return html.slice(from, to);
}

function wallpaper(t, coarse) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let draws = 0, frame;
  const noop = () => {};
  const ctx = { clearRect() { draws++; }, setTransform: noop, beginPath: noop,
    moveTo: noop, lineTo: noop, stroke: noop, arc: noop, fill: noop };
  const style = { getPropertyValue: () => "" };
  const document = Object.assign(new EventTarget(), { documentElement: { style },
    createElement: () => ({ setAttribute: noop, getContext: () => ctx }) });
  const window = { matchMedia: () => ({ matches: coarse }), getComputedStyle: () => style,
    setTimeout, clearTimeout, requestAnimationFrame(fn) { frame = fn; return 1; },
    cancelAnimationFrame() { frame = null; } };
  const state = { preset: "particles", paused: false };
  const layer = { classList: { add: noop, remove: noop }, querySelector: () => null, appendChild: noop };
  const api = vm.runInNewContext(section("const coarsePointer =", "function applyLayerStyles()") +
    "particleEngine.mount(layer); syncMediaPlayback(); ({syncMediaPlayback, SCROLL_IDLE_MS})",
    { window, document, layer, state, isEffectivelyPaused: () => state.paused });
  return { document, state, sync: api.syncMediaPlayback, idle: () => t.mock.timers.tick(api.SCROLL_IDLE_MS),
    scroll: () => document.dispatchEvent(new Event("scroll")), running: () => !!frame,
    drawAt(ms) { const before = draws; frame(ms); return draws - before; } };
}

test("momentum stops mobile drawing and idle respects visibility and pause", t => {
  const bg = wallpaper(t, true);
  assert.equal(bg.drawAt(40), 0);
  assert.equal(bg.drawAt(70), 1);
  bg.scroll();
  t.mock.timers.tick(100);
  bg.scroll();
  t.mock.timers.tick(100);
  assert.equal(bg.running(), false);
  bg.idle();
  assert.equal(bg.running(), true);
  bg.scroll();
  bg.document.hidden = true;
  bg.idle();
  assert.equal(bg.running(), false);
  bg.document.hidden = false;
  bg.sync();
  bg.scroll();
  bg.state.paused = true;
  bg.idle();
  assert.equal(bg.running(), false);
});

test("desktop keeps its frame budget while scrolling", t => {
  const bg = wallpaper(t, false);
  bg.scroll();
  assert.equal(bg.drawAt(40), 1);
});

test("identical thread polls keep buttons but refresh metadata and recover after replacement", () => {
  let writes = 0, mounted = false;
  const listEl = { set innerHTML(value) { writes++; mounted = true; },
    querySelector: sel => sel === "[data-chat-tid]" && mounted || null, querySelectorAll: () => [] };
  const row = { id: "a", title: "A", archived: true };
  const renderedThreads = new Map();
  const render = vm.runInNewContext(section("let lastThreadMarkup =", "function openScheduleAsThread") +
    "renderThreadList", { activeFilter: "archived", pendingThreadPress: null, renderedThreads,
    collectRunningIdSet: () => new Set(), allThreads: [], archivedThreads: [row], listEl,
    isRunningStatus: () => false, isFailedStatus: () => false, normStatus: () => "done", isScheduledThreadRecord: () => false,
    formatThreadSource: () => "test", isMainConsoleThread: () => false, activeThreadId: "",
    THREAD_LIST_LIMIT: 10, esc: String, t3Recent() {}, window: { __fwT3Threads: [{ id: "t3:x", title: "Saved", archived: true }, { id: "t3:y" }] } });
  render();
  renderedThreads.clear();
  render();
  assert.equal(writes, 1);
  assert.equal(renderedThreads.get("t3:x").archived, true);
  assert.equal(renderedThreads.get("t3:x").persisted, true);
  assert.equal(renderedThreads.has("t3:y"), false);
  assert.equal(renderedThreads.get("a").title, "A");
  row.title = "B";
  render();
  assert.equal(writes, 2);
  mounted = false;
  render();
  assert.equal(writes, 3);
});
