const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");

function section(start, end) {
  const from = html.indexOf(start);
  const to = html.indexOf(end, from);
  assert.ok(from >= 0 && to > from, start);
  return html.slice(from, to);
}

function node(tag = "div") {
  const el = {
    tag, id: "", type: "", hidden: false, dataset: {}, style: { cssText: "" }, children: [], _text: "", className: "", textWrites: 0,
    classList: { add: name => { el.className = (el.className + " " + name).trim(); } },
    setAttribute() {}, addEventListener() {}, focus() {},
    get textContent() { return el._text; },
    set textContent(value) { el._text = String(value); el.textWrites++; el.children = []; },
    get lastChild() { return el.children[el.children.length - 1] || null; },
    append(...nodes) { el.children.push(...nodes); },
    appendChild(child) { el.children.push(child); return child; },
    replaceChildren(...nodes) { el.children = nodes; },
    remove() { el.removed = true; },
    matches: sel => sel.startsWith("#") ? el.id === sel.slice(1) : sel.startsWith(".") && el.className.split(/\s+/).includes(sel.slice(1)),
    querySelectorAll(sel) {
      if (!/^[.#][\w-]+$/.test(sel)) return [];
      return el.children.flatMap(child => [...(child.matches(sel) ? [child] : []), ...child.querySelectorAll(sel)]);
    },
    querySelector(sel) { return el.querySelectorAll(sel)[0] || null; }
  };
  return el;
}

function liveFeed() {
  const stream = node("div");
  const running = [{ id: "r1", title: "Build", model: "opus", source: "T3", snippet: "step 1" }];
  const outputs = [{ id: "o1", kind: "thread", title: "Reply", status: "running", meta: "0s", text: "Hello", ts: 1 }];
  const ctx = vm.createContext({
    document: { createElement: node }, ts: stream, orchStream: stream, streamEl: stream, isDockedOrch: false,
    activeThreadId: "", MAIN_CONSOLE_ID: "main", orchOutputsCollapsed: false, ORCH_OUTPUTS_COLLAPSED_KEY: "k",
    localStorage: { setItem() {} }, collectRunningItems: () => running.map(it => ({ ...it })),
    t3RunningThreads: () => [], collectOrchestratorOutputItems: () => outputs.map(it => ({ ...it })),
    t3Outputs: () => [], isRunningStatus: s => s === "running", loadThread() {}, t3Open() {},
    window: { __fwOpenSubagentInspector() {} }
  });
  const render = vm.runInContext(section("let lastMainFeedSig =", 'window.addEventListener("fw:orch-prompt-finished"') +
    "renderMainConsoleLiveFeed", ctx);
  return { stream, running, outputs, render, ctx };
}

test("T3 image-only outputs render right away and retain previews on text-only updates", () => {
  const { ctx, stream, render } = liveFeed();
  const shown = [];
  const reply = { id: "reply", text: "", attachments: [{ type: "image", id: "preview-1" }] };
  ctx.t3Console = { checked: true };
  ctx.t3Snapshot = [{ id: "a", recent_outputs: [reply, { text: "" }] }];
  ctx.window.fwThreadMedia = { async t3Attachments(parent, items) {
    assert.equal(parent.className, "fw-md", "attachments share the reply disclosure");
    shown.push(items[0].id);
    parent.appendChild(node("img")).className = "fw-media-thumb";
  } };
  ctx.collectOrchestratorOutputItems = vm.runInContext(
    section("function t3Outputs()", "let t3Pending;") + "t3Outputs", ctx);
  render();
  const rows = () => stream.querySelectorAll(".orch-feed-output");
  assert.equal(rows().length, 1);
  const card = rows()[0];
  const image = card.querySelector(".fw-md").querySelector(".fw-media-thumb");
  assert.equal(image.tag, "img");
  assert.deepEqual(shown, ["preview-1"]);
  reply.text = "Look";
  render();
  assert.equal(rows()[0], card);
  assert.equal(card.querySelector(".orch-feed-body").textContent, "Look");
  assert.equal(card.querySelector(".fw-md").querySelector(".fw-media-thumb"), image);
  assert.deepEqual(shown, ["preview-1"]);
  reply.attachments = [{ type: "image", id: "preview-2" }];
  render();
  assert.deepEqual(shown, ["preview-1", "preview-2"]);
  assert.notEqual(rows()[0], card);
  reply.attachments = [];
  render();
  assert.equal(rows()[0].lastChild.tag, "button");
});

test("live feed polls with changed streaming text patch the same nodes without recreating them", () => {
  const { stream, running, outputs, render } = liveFeed();
  render();
  const box = stream.querySelector("section") || stream.children[0];
  assert.ok(box, "feed card mounted");
  const [runRow] = box.querySelectorAll(".orch-feed-run");
  const dot = runRow.children[0];
  const snip = runRow.querySelector(".orch-feed-run-snip");
  const body = box.querySelector(".orch-feed-body");
  assert.ok(runRow && dot && snip && body);

  render();
  render();
  assert.equal(box.querySelectorAll(".orch-feed-run")[0], runRow, "identical polls keep rows");
  assert.equal(snip.textWrites, 1, "identical polls do not touch text");

  running[0].snippet = "step 2";
  outputs[0].text = "Hello world";
  outputs[0].meta = "1s";
  render();
  assert.equal(stream.children.length, 1);
  assert.equal(stream.children[0], box, "the card is reused");
  assert.equal(box.querySelectorAll(".orch-feed-run")[0], runRow, "row node identity survives");
  assert.equal(runRow.children[0], dot, "pulsing dot is not recreated, so its animation never restarts");
  assert.equal(snip.textContent.endsWith("step 2"), true);
  assert.equal(body.textContent, "Hello world");
  assert.equal(box.querySelector(".orch-feed-meta").textContent, "1s");
  assert.equal(box.querySelector(".orch-feed-body"), body);
});

test("a structural change such as a new running item still rebuilds the card", () => {
  const { stream, running, render } = liveFeed();
  render();
  const box = stream.children[0];
  running.push({ id: "r2", title: "Test", model: "m", source: "T3", snippet: "" });
  render();
  assert.equal(stream.children[0], box);
  assert.equal(box.querySelectorAll(".orch-feed-run").length, 2);
});

test("the one-second working tick only writes text and never rebuilds markup", () => {
  const tick = section("turn.timerId = fwVisibleInterval(() => {", "WORK_ACTIVITY_TICK_MS);");
  assert.match(tick, /tm\.textContent = elapsed/);
  assert.doesNotMatch(tick, /innerHTML|replaceChildren|createElement|className\s*=|willChange|backdropFilter/);
});

function wallpaper({ coarse = true, width = 400, height = 800 } = {}) {
  let frame, clears = 0, assigns = 0, arcs = [];
  const noop = () => {};
  const ctx = { clearRect() { clears++; arcs = []; }, setTransform: noop, beginPath: noop, moveTo: noop, lineTo: noop,
    stroke: noop, fill: noop, arc(x, y) { arcs.push([x, y]); } };
  const canvas = { setAttribute: noop, getContext: () => ctx, _w: 0, _h: 0,
    set width(v) { assigns++; canvas._w = v; }, get width() { return canvas._w; },
    set height(v) { assigns++; canvas._h = v; }, get height() { return canvas._h; } };
  const style = { getPropertyValue: () => "" };
  const document = Object.assign(new EventTarget(), { documentElement: { style }, createElement: () => canvas });
  const window = { innerWidth: width, innerHeight: height, devicePixelRatio: 1,
    matchMedia: () => ({ matches: coarse }), getComputedStyle: () => style, setTimeout, clearTimeout,
    requestAnimationFrame(fn) { frame = fn; return 1; }, cancelAnimationFrame() { frame = null; } };
  let seed = 7;
  const rng = Object.create(Math);
  rng.random = () => (seed = (seed * 16807) % 2147483647) / 2147483647;
  const layer = { classList: { add: noop, remove: noop }, querySelector: () => null, appendChild: noop };
  const api = vm.runInNewContext(section("const coarsePointer =", "function applyLayerStyles()") +
    "particleEngine.mount(layer); ({ particleEngine })",
    { window, document, layer, Math: rng, state: { preset: "particles" }, isEffectivelyPaused: () => false });
  return { engine: api.particleEngine, window, assigns: () => assigns, clears: () => clears, arcs: () => arcs.slice(),
    running: () => !!frame, frame: ms => frame(ms) };
}

test("redundant resizes skip canvas width/height writes but still repaint synchronously", () => {
  const bg = wallpaper();
  const base = bg.assigns();
  assert.ok(base >= 2, "initial sizing happens once");
  const clearsBefore = bg.clears();
  bg.engine.resize();
  bg.engine.resize();
  assert.equal(bg.assigns(), base, "same dimensions: no bitmap reset");
  assert.equal(bg.clears(), clearsBefore + 2, "each resize repaints in the same task");
  assert.ok(bg.arcs().length > 0, "particles are drawn right after resize");
  bg.window.innerWidth = 640;
  bg.engine.resize();
  assert.equal(bg.assigns(), base + 1, "only the dimension that changed is assigned");
  assert.ok(bg.arcs().length > 0);
});

test("resuming after a long pause advances one small step and never blanks or teleports", () => {
  const bg = wallpaper();
  bg.engine.start();
  bg.frame(100);
  const before = bg.arcs();
  const clears = bg.clears();
  bg.engine.stop();
  assert.equal(bg.clears(), clears, "pausing does not clear the canvas");
  bg.engine.start();
  assert.equal(bg.clears(), clears, "resuming does not clear the canvas before the first frame");
  bg.frame(60000);
  const after = bg.arcs();
  assert.equal(after.length, before.length);
  const jump = Math.max(...after.map(([x, y], i) => Math.hypot(x - before[i][0], y - before[i][1])));
  assert.ok(jump <= 1, "frame step is fixed, not scaled by the paused time (moved " + jump + ")");
});

test("wallpaper stage and canvas are promoted to stable compositor layers", () => {
  const css = section('<style id="fwLiveWallpaper20261210Css">', "</style>");
  const rule = sel => css.slice(css.indexOf(sel), css.indexOf("}", css.indexOf(sel)));
  const stage = rule("#fwLiveBgLayer .fw-live-bg-stage {");
  assert.match(stage, /transform:\s*translate3d\(0,\s*0,\s*0\)/);
  assert.match(stage, /backface-visibility:\s*hidden/);
  assert.match(stage, /contain:\s*layout paint/);
  const canvas = rule(".fw-live-bg-canvas {");
  assert.match(canvas, /translate3d\(0,\s*0,\s*0\)/);
  assert.match(css, /\.fw-working-bubble\s*\{[^}]*backface-visibility:\s*hidden/);
  assert.match(css, /prefers-reduced-motion:\s*reduce/);
  assert.match(css, /#fwLiveBgLayer\.is-scrolling/);
});
