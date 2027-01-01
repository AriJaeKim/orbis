const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const path = require("node:path");
const { readFileSync } = require("node:fs");
const web = path.join(__dirname, "../web");
const html = require("./support/web_page.cjs").dashboardPage();
const calmModeCss = require("./support/web_page.cjs").pageStylesheet("assets/bundles/simple-default-vibe.css");
const styles = /<style\b[^>]*>([\s\S]*?)<\/style>|<link\b[^>]*rel="stylesheet"[^>]*href="(assets\/styles\/[^"]+)"[^>]*>/g;
const css = [...html.matchAll(styles)]
  .map(([, inline, href]) => href ? readFileSync(path.join(web, href), "utf8") : inline)
  .join("\n");

function section(start, end, source = html) {
  const from = source.indexOf(start);
  const to = source.indexOf(end, from);
  assert.ok(from >= 0 && to > from, start);
  return source.slice(from, to);
}

// ── tiny CSS helper: which selectors force `display:none !important`, and under which data-mode? ──
function hidingSelectors() {
  const out = [];
  const re = /([^{}]+)\{([^{}]*)\}/g;
  let m;
  while ((m = re.exec(css))) {
    if (!/display:\s*none\s*!important/.test(m[2])) continue;
    for (const sel of m[1].replace(/\/\*[\s\S]*?\*\//g, "").split(",")) out.push(sel.trim());
  }
  return out;
}
function hiddenIn(mode, token) {
  return hidingSelectors().some(sel => sel.includes(token) && sel.includes('[data-mode="' + mode + '"]'));
}
function shownIn(mode, token) {
  // A later rule that force-shows the element in this mode would defeat the hide rule.
  const re = /([^{}]+)\{([^{}]*)\}/g;
  let m;
  while ((m = re.exec(css))) {
    if (!/display:\s*(inline-flex|flex|inline|block)\s*!important/.test(m[2])) continue;
    if (m[1].split(",").some(sel => sel.includes(token) && sel.includes('[data-mode="' + mode + '"]'))) return true;
  }
  return false;
}

test("model picker is hidden in default and vibe, never in engineer or complex", () => {
  for (const token of ["#orchTargetBtn", "#composerTargetWrap", "#orbitModelSheetBtn", "#promptTargetBtn"]) {
    for (const mode of ["default", "vibe"]) {
      assert.ok(hiddenIn(mode, token), token + " hidden in " + mode);
      assert.equal(shownIn(mode, token), false, token + " must not be force-shown in " + mode);
    }
    for (const mode of ["engineer", "complex"]) {
      assert.equal(hiddenIn(mode, token), false, token + " stays available in " + mode);
    }
  }
  // The phone rule force-shows #orchTargetBtn; the new gate must out-rank it.
  assert.match(html, /html:root\[data-mode="vibe"\] body #orchTargetBtn\.orch-pill-target/);
  assert.match(html, /html:root\[data-mode="default"\] body #orchTargetBtn\.orch-pill-target/);
});

test("picker DOM ids stay in the page (hidden by CSS only) so scripts and the desktop picker test keep working", () => {
  for (const id of ["orchTargetBtn", "orchTargetLabel", "composerTargetPill", "composerFamily", "composerModel", "composerEffort", "orbitModelSheetBtn"]) {
    assert.match(html, new RegExp('id="' + id + '"'), id);
  }
});

test("technical telemetry (Pipeline, Devices, Expand all, CORE) is hidden in default and vibe only", () => {
  for (const token of ["#orchPipelineTogglePill", "#orchDevicesBtn", "#orchToggleAll", "#orchFloatingQueue"]) {
    for (const mode of ["default", "vibe"]) assert.ok(hiddenIn(mode, token), token + " hidden in " + mode);
    for (const mode of ["engineer", "complex"]) assert.equal(hiddenIn(mode, token), false, token + " visible in " + mode);
  }
  // Side Chat stays in vibe, goes in default; always available in engineer/complex.
  assert.equal(hiddenIn("vibe", "#sideToggle"), false);
  assert.ok(hiddenIn("default", "#sideToggle"));
  for (const mode of ["engineer", "complex"]) assert.equal(hiddenIn(mode, "#sideToggle"), false);
});

test("settings, drawer, attach, voice and send are never hidden by the calm-mode gates", () => {
  const block = calmModeCss;
  for (const token of ["orchRightDrawerBtn", "orchAttachBtn", "orchVoiceBtn", "orchSend", "orchDraft", "ettings"]) {
    assert.equal(block.includes(token), false, token + " must not appear in the calm-mode CSS");
  }
});

// ── resolveComposerSelection ──
function resolver(mode, { explicit = true, manual = ["engineer", "complex", "pro"] } = {}) {
  const selects = { composerEnv: { value: "Local Host" }, composerFamily: { value: "Claude" }, composerModel: { value: "Claude Opus 5.5" }, composerEffort: { value: "High" } };
  const win = {
    __fwExplicitComposerTarget: explicit,
    FW_AI_ROUTING: { isManualMode: () => manual.includes(mode), pick: () => null }
  };
  const ctx = vm.createContext({
    $: id => selects[id] || null, composerComputerSelection: "Local Host",
    window: win, document: { documentElement: { getAttribute: name => name === "data-mode" ? mode : null } },
    apiProfiles: new Map(), autoDefaults: vm.runInNewContext(section("const autoDefaults = window.FW_COMPOSER_DEFAULTS", "function resolveComposerSelection()") + "autoDefaults", {window: win}),
    getModelsForProvider: () => ["Claude Sonnet 5.5"], findFamilyForModel: () => "Claude"
  });
  const fn = vm.runInContext(section("function resolveComposerSelection()", "const DELEGATION_MODES") + "resolveComposerSelection", ctx);
  return { fn, selects };
}

test("resolveComposerSelection forces Auto/Auto/Auto in default and vibe even with a saved or explicit target", () => {
  for (const mode of ["default", "vibe"]) {
    const { fn, selects } = resolver(mode);
    const sel = fn();
    assert.equal(sel.provider, "Auto", mode);
    assert.equal(sel.model, "Auto", mode);
    assert.equal(sel.effort, "Auto", mode);
    assert.equal(sel.isAllAuto, true, mode);
    assert.equal(sel.resolvedModel, "Auto", mode);
    assert.equal(sel.resolvedFamily, "Auto", mode);
    assert.equal(sel.label, "Auto", mode);
    // The saved manual choice is left in place for when the user switches to Engineer/Complex.
    assert.equal(selects.composerFamily.value, "Claude");
    assert.equal(selects.composerModel.value, "Claude Opus 5.5");
    assert.equal(selects.composerEffort.value, "High");
  }
});

test("resolveComposerSelection still honours the saved manual selection in engineer and complex", () => {
  for (const mode of ["engineer", "complex"]) {
    const sel = resolver(mode).fn();
    assert.equal(sel.provider, "Claude", mode);
    assert.equal(sel.model, "Claude Opus 5.5", mode);
    assert.equal(sel.effort, "High", mode);
    assert.equal(sel.isAllAuto, false, mode);
  }
});

test("switching default → engineer on one page restores the manual choice (no clobbering)", () => {
  let mode = "default";
  const selects = { composerFamily: { value: "Codex" }, composerModel: { value: "GPT-6.2 Sol" }, composerEffort: { value: "Low" } };
  const ctx = vm.createContext({
    $: id => selects[id] || null, composerComputerSelection: "Local Host",
    window: { __fwExplicitComposerTarget: true, FW_AI_ROUTING: { isManualMode: () => mode === "engineer", pick: () => null } },
    document: { documentElement: { getAttribute: () => mode } },
    apiProfiles: new Map(), autoDefaults: {}, getModelsForProvider: () => ["x"], findFamilyForModel: () => "Codex"
  });
  const fn = vm.runInContext(section("function resolveComposerSelection()", "const DELEGATION_MODES") + "resolveComposerSelection", ctx);
  assert.equal(fn().provider, "Auto");
  mode = "engineer";
  assert.equal(fn().provider, "Codex");
  assert.equal(fn().model, "GPT-6.2 Sol");
  mode = "vibe";
  assert.equal(fn().provider, "Auto");
});

// ── live feed collapse ──
function node(tag = "div") {
  const el = {
    tag, id: "", type: "", hidden: false, dataset: {}, attrs: {}, style: { cssText: "" }, children: [], _text: "", className: "", handlers: {},
    classList: { add: name => { el.className = (el.className + " " + name).trim(); } },
    setAttribute(k, v) { el.attrs[k] = String(v); }, focus() {},
    addEventListener(type, fn) { el.handlers[type] = fn; },
    click() { el.handlers.click && el.handlers.click(); },
    get textContent() { return el._text; },
    set textContent(value) { el._text = String(value); el.children = []; },
    get innerHTML() { throw new Error("innerHTML must never be read"); },
    set innerHTML(_) { throw new Error("innerHTML must never be written"); },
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

function feed({ running = [], saved = null, finished = [] } = {}) {
  const stream = node("div");
  const store = {};
  if (saved != null) store["fw.mainFeedExpanded.v1"] = saved;
  const win = { __fwOpenSubagentInspector() {}, addEventListener() {} };
  const ctx = vm.createContext({
    document: { createElement: node }, ts: stream, orchStream: stream, streamEl: stream, isDockedOrch: false,
    activeThreadId: "", MAIN_CONSOLE_ID: "main", orchOutputsCollapsed: false, ORCH_OUTPUTS_COLLAPSED_KEY: "k",
    localStorage: { getItem: k => (k in store ? store[k] : null), setItem: (k, v) => { store[k] = v; } },
    collectRunningItems: () => running.map(it => ({ ...it })),
    t3RunningThreads: () => [], collectOrchestratorOutputItems: () => [], t3Outputs: () => [],
    optimisticSideChats: new Map(),
    isRunningStatus: s => s === "running", loadThread() {}, t3Open() {}, allThreads: [], localThreadsCache: new Map(), window: win
  });
  const render = vm.runInContext(section("let lastMainFeedSig =", "function restoreMainConsoleView") + "renderMainConsoleLiveFeed", ctx);
  finished.forEach(f => win.__fwRecordFinishedThread({ ...f }));
  return { stream, render, store, ctx, win, running };
}

const RUN = [
  { id: "r1", title: "Build", model: "opus", source: "T3", snippet: "step 1" },
  { id: "r2", title: "Test", model: "opus", source: "T3", snippet: "step 2" },
  { id: "r3", title: "Lint", model: "opus", source: "T3", snippet: "step 3" }
];

test("a saved collapsed feed shows a one-line summary, expands on tap, and remembers the choice", () => {
  const { stream, render, store, win } = feed({ running: RUN, saved: "0" });
  render();
  const box = stream.children[0];
  const summary = box.querySelector(".orch-feed-summary");
  assert.ok(summary, "summary bar rendered");
  assert.equal(box.attrs["data-collapsed"], "1", "saved collapse restored");
  assert.equal(summary.attrs["aria-expanded"], "false");
  assert.equal(summary.querySelector(".orch-feed-summary-text").textContent, "3 running");
  assert.equal(summary.querySelector(".orch-feed-summary-action").textContent, "Show ▸");
  // Full content is still in the DOM (CSS hides it), so the anti-flicker patching keeps working.
  assert.equal(box.querySelectorAll(".orch-feed-run").length, 3);

  win.__fwRecordFinishedThread({ threadId: "t9", title: "Done", reply: "ok", finishedAt: Date.now() });
  const text = stream.children[0].querySelector(".orch-feed-summary-text").textContent;
  assert.equal(text, "3 running · 1 finished");

  stream.children[0].querySelector(".orch-feed-summary").click();
  assert.equal(stream.children[0].attrs["data-collapsed"], "0", "tap expands");
  assert.equal(store["fw.mainFeedExpanded.v1"], "1");
  assert.equal(stream.children[0].querySelector(".orch-feed-summary").attrs["aria-expanded"], "true");
  assert.equal(stream.children[0].querySelector(".orch-feed-summary-action").textContent, "Hide ▾");

  // A structural rebuild keeps the expanded state.
  win.__fwRecordFinishedThread({ threadId: "t10", title: "Another", reply: "ok2", finishedAt: Date.now() });
  assert.equal(stream.children[0].attrs["data-collapsed"], "0");
  stream.children[0].querySelector(".orch-feed-summary").click();
  assert.equal(stream.children[0].attrs["data-collapsed"], "1", "tap again collapses");
  assert.equal(store["fw.mainFeedExpanded.v1"], "0");
});

for (const saved of [null, "1"]) test("feed expands by default and after saving open " + saved, () => {
  const { stream, render } = feed({ running: RUN, saved });
  render();
  assert.equal(stream.children[0].attrs["data-collapsed"], "0");
});

test("summary uses textContent only and in-place text patches keep every node (anti-flicker)", () => {
  const { stream, render, ctx } = feed({ running: RUN });
  render();
  const box = stream.children[0];
  const summary = box.querySelector(".orch-feed-summary");
  const runRows = box.querySelectorAll(".orch-feed-run");
  ctx.__running = RUN;
  RUN[0].snippet = "step 1 — more streamed text";
  render();
  assert.equal(stream.children[0], box, "same box node");
  assert.equal(box.querySelector(".orch-feed-summary"), summary, "summary not recreated");
  assert.deepEqual(box.querySelectorAll(".orch-feed-run"), runRows, "rows not recreated");
  assert.equal(box.querySelectorAll(".orch-feed-run")[0].querySelector(".orch-feed-run-snip").textContent, "— step 1 — more streamed text");
  const src = section("// One-line summary bar", "if (runningItems.length) {");
  assert.equal(/innerHTML|insertAdjacentHTML|outerHTML/.test(src), false);
});

test("live feed collapse is gated to default and vibe; engineer and complex always show everything", () => {
  const sels = calmModeCss;
  const collapsing = [...sels.matchAll(/([^{}]*#fwMainConsoleLiveFeed\[data-collapsed="1"\][^{}]*)\{/g)].map(m => m[1]).join(",");
  assert.match(collapsing, /data-mode="default"/);
  assert.match(collapsing, /data-mode="vibe"/);
  assert.equal(/engineer|complex/.test(collapsing), false);
  // The summary bar itself is only displayed in default/vibe.
  assert.match(sels, /\.orch-feed-summary \{ display: none;/);
  assert.match(sels, /:root\[data-mode="default"\] \.orch-feed-summary,\s*:root\[data-mode="vibe"\] \.orch-feed-summary \{\s*display: flex/);
});

// ── compact active-work badge ──
test("floating pill shows a compact 'N running' badge only while agents run", () => {
  const els = {};
  const get = id => (els[id] = els[id] || { textContent: "", dataset: {}, title: "" });
  const ctx = vm.createContext({ document: { getElementById: get }, buildStageStates: () => null });
  const pipeline = readFileSync(path.join(web, "assets/orch_thinking_pipeline.js"), "utf8");
  const source = section("function syncFloatingAgentPill(", "function renderPipelineTracker", pipeline);
  const sync = vm.runInContext(source + "syncFloatingAgentPill", ctx);
  sync({ floatAgentsText: "Agents 2 run · 2 recent", floatQueueText: "CORE 1 run · 2 q", agentSummary: null });
  assert.equal(els.orchFloatingBadge.textContent, "2 running");
  assert.equal(els.orchFloatingPill.dataset.active, "1");
  assert.equal(els.orchFloatingAgents.textContent, "Agents 2 run · 2 recent", "full text kept for engineer/complex");
  assert.equal(els.orchFloatingPill.title, "Agents 2 run · 2 recent · CORE 1 run · 2 q");
  sync({ floatAgentsText: "Agents idle", floatQueueText: "", agentSummary: null });
  assert.equal(els.orchFloatingBadge.textContent, "");
  assert.equal(els.orchFloatingPill.dataset.active, "0");
  assert.equal(els.orchFloatingQueue.textContent, "");
  assert.equal(els.orchFloatingPill.title, "Agents idle");
  sync({ floatAgentsText: "Agents 3 recent", floatQueueText: "", agentSummary: null });
  assert.equal(els.orchFloatingPill.dataset.active, "0", "recent-only is not active work");
  // The badge is only displayed in default/vibe.
  assert.match(html, /\.orch-floating-badge \{ display: none; \}/);
  assert.ok(hiddenIn("default", "#orchFloatingPill[data-active=\"0\"]"));
  assert.equal(hiddenIn("engineer", "#orchFloatingPill"), false);
});

test("the subagents pill displays CORE counts only while the queue has work", () => {
  assert.match(html, /<span id="orchFloatingQueue"><\/span>/);
  assert.match(css, /#orchFloatingQueue:empty\s*\{\s*display:\s*none/);
  const elements = new Map();
  const getElementById = id => {
    if (!elements.has(id)) {
      elements.set(id, { addEventListener() {}, classList: { toggle() {} }, dataset: {}, hidden: true });
    }
    return elements.get(id);
  };
  const window = {};
  const document = { getElementById, addEventListener() {} };
  const pipeline = readFileSync(path.join(web, "assets/orch_thinking_pipeline.js"), "utf8");
  vm.runInNewContext(pipeline, { window, document });
  const queue = elements.get("orchFloatingQueue");
  const pill = elements.get("orchFloatingPill");

  assert.equal(queue.textContent, "");
  assert.equal(pill.title, "Agents idle");
  for (const [gateQueue, text] of [
    [{ queued: [{ pr: 42 }] }, "CORE 1 q"],
    [{ running: [{ pr: 42 }], queued: [{ pr: 43 }] }, "CORE 1 run · 1 q"],
    [{ counts: { running: 1 } }, "CORE 1 run"],
    [{ running: [], queued: [], counts: { passed: 8 } }, ""],
  ]) {
    window.liveData = { gate_queue: gateQueue };
    window.__fwSyncFloatingAgentPill();
    assert.equal(queue.textContent, text);
    assert.equal(pill.title, text ? "Agents idle · " + text : "Agents idle");
  }
});
