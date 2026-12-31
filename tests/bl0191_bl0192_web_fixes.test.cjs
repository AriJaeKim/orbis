"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");
const html = require("./support/web_page.cjs").dashboardPage();
const editorialCss = fs.readFileSync(path.join(ROOT, "web", "assets", "styles", "main-console-editorial.css"), "utf8");
const geminiBCss = fs.readFileSync(path.join(ROOT, "web", "assets", "styles", "gemini-design-system-b.css"), "utf8");
const navJs = fs.readFileSync(path.join(ROOT, "web", "assets", "collapsible_bottom_nav.js"), "utf8");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, `missing section: ${start} .. ${end}`);
  return html.slice(i, j);
}

test("chat message footer prevents 1-char vertical wrap and bounds usage pill on live & restored rows", () => {
  for (const css of [html, editorialCss]) {
    assert.match(css, /\.fw-md-foot\s*\{[^}]*flex-wrap:\s*wrap/s);
    assert.match(css, /\.fw-md-copy\s*\{[^}]*flex-shrink:\s*0[^}]*white-space:\s*nowrap/s);
    assert.match(css, /\.fw-md-ts[^{]*\{[^}]*flex-shrink:\s*0[^}]*white-space:\s*nowrap/s);
    assert.match(css, /\.fw-md-usage-row\s*\{[^}]*flex:\s*1\s+0\s+100%/s);
    assert.match(css, /\.fw-md-usage[^{]*\{[^}]*max-width:\s*100%[^}]*white-space:\s*normal[^}]*overflow-wrap:\s*break-word/s);
  }
  const livePart = section('foot.className = "fw-md-foot";', "const rowParts = [heading];");
  assert.match(livePart, /ts\.className = "fw-md-ts"/);
  assert.match(livePart, /usageRow\.className = "fw-md-usage-row"/);
  assert.match(livePart, /badge\.className = "tag mono fw-md-usage"/);

  assert.match(html, /const row = createChatEntry\(stream, kind, label, message, meta\)/);
  assert.match(html, /const row = live \|\| window\.__fwCreateChatEntry\(targetStream, kind, label, m\.content/);
});

test("mobile corner tools reserve top clearance on <= 768px tabs so + New Custom Schedule never overlaps", () => {
  assert.match(geminiBCss, /@media\s*\(max-width:\s*768px\)/);
  const idx = geminiBCss.indexOf("@media (max-width: 768px)");
  const block = geminiBCss.slice(idx, idx + 700);
  assert.match(block, /body:not\(\.fw-on-chats-tab\)\s*\.fw-mobile-corner-tools\s*\{[^}]*position:\s*absolute/s);
  for (const tab of ["#tab-quotas", "#tab-constellation", "#tab-monitor", "#tab-fleet"]) {
    assert.ok(block.includes(tab), `expected ${tab} in <= 768px clearance block`);
  }
  assert.match(block, /padding-top:\s*calc\(env\(safe-area-inset-top,\s*0px\)\s*\+\s*56px\)/);
});

test("FAB collision avoidance clears visible Queue instead (.fw-sq-alt) and re-clamps on composer changes", () => {
  const start = navJs.indexOf("  const ORB_POS_KEY =");
  const source = navJs.slice(start, navJs.indexOf("})();", start));
  const styles = {};
  const altRect = { left: 260, right: 370, top: 680, bottom: 710, width: 110, height: 30 };
  const composeRect = { left: 0, right: 390, top: 675, bottom: 820, width: 390, height: 145 };
  let mutCb = null;
  const altEl = { hidden: false, getBoundingClientRect: () => altRect };
  const composeEl = { hidden: false, getBoundingClientRect: () => composeRect };
  const element = { addEventListener() {}, setAttribute() {}, querySelector: () => null, classList: { contains: () => false } };
  const nav = {
    ...element,
    querySelector: () => element,
    style: { setProperty(k, v) { styles[k] = parseFloat(v); } },
    classList: { add() {}, contains: () => false, remove() {}, toggle() {} },
    getBoundingClientRect: () => ({ left: 320, top: 680, width: 50, height: 50 }),
    children: [],
  };
  const win = { innerWidth: 390, innerHeight: 844, CSS: { supports: () => false }, matchMedia: () => ({ matches: true }), addEventListener() {} };
  const doc = {
    documentElement: { style: { setProperty() {} } },
    querySelector: (sel) => sel === ".fw-sq-alt" ? altEl : null,
    getElementById: (id) => id === "orchCompose" ? composeEl : element,
    body: { classList: { toggle() {}, add() {}, remove() {} } },
    addEventListener() {},
  };
  const env = {
    window: win, document: doc, nav, orbBtn: { ...element, getAttribute: () => "false" }, closeBtn: element,
    getComputedStyle: () => ({ getPropertyValue: () => "1" }),
    localStorage: { getItem: () => JSON.stringify({ rx: 0.9, ry: 0.9 }), setItem() {} },
    MutationObserver: class { constructor(fn) { this._fn = fn; } observe(target) { if (target === composeEl) mutCb = this._fn; } },
    setTimeout() {}, clearTimeout() {},
  };
  const api = new Function(...Object.keys(env), source + "\nreturn { clampOrbPos, syncComposerHeight };")(...Object.values(env));
  const pos = api.clampOrbPos(310, 680);
  assert.ok(pos.y + 50 <= composeRect.top - 6, `expected orb bottom ${pos.y + 50} above ${composeRect.top - 6}`);
  assert.ok(typeof mutCb === "function", "expected MutationObserver on #orchCompose");
  composeRect.top = 600;
  altRect.top = 605;
  mutCb();
  assert.ok(styles["--fw-orb-y"] + 50 <= composeRect.top - 6, "re-clamped saved FAB above taller composer");
});

test("3D Orbit label placement prioritizes selected/active nodes and offsets or suppresses overlapping labels", () => {
  const fnSrc = section("    _resolveOrbitLabelPlacements(candidates, boundsW, boundsH) {", "    _drawLabelPill(ctx, cand, pillX, pillY) {");
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
  const resolve = new Function("HALF", "TWO", "clamp", `return ({ ${fnSrc} })._resolveOrbitLabelPlacements;`);
  const place = resolve(0.5, 2, clamp);
  const makeCand = (id, sx, sy, priority, forceShow = false) => ({
    item: { id, proj: { sx, sy } },
    r: 12,
    gap: 6,
    pillW: 90,
    pillH: 20,
    priority,
    depth: 10,
    forceShow,
    defaultX: sx - 45,
    defaultY: sy + 18,
  });
  // Crowded cluster of 8 nodes projected at the same screen point
  const candidates = [
    makeCand("sec-1", 160, 120, 1),
    makeCand("active-node", 160, 120, 2),
    makeCand("selected-node", 160, 120, 4, true),
    makeCand("sec-2", 160, 120, 1),
    makeCand("sec-3", 160, 120, 1),
    makeCand("sec-4", 160, 120, 1),
    makeCand("sec-5", 160, 120, 1),
    makeCand("sec-6", 160, 120, 1),
  ];
  const placed = place(candidates, 320, 220);
  const ids = placed.map((p) => p.cand.item.id);
  assert.equal(ids[0], "selected-node");
  assert.equal(ids[1], "active-node");
  assert.ok(placed.length < candidates.length, "crowded secondary labels should be suppressed");
  for (let i = 0; i < placed.length; i++) {
    for (let j = i + 1; j < placed.length; j++) {
      const a = placed[i];
      const b = placed[j];
      const overlap = a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y;
      assert.equal(overlap, false, `labels ${a.cand.item.id} and ${b.cand.item.id} must not overlap`);
    }
  }
});

test("PromptTraceStore settles running events on finishPrompt and prompt_end while preserving errors and ownership", () => {
  const traceSrc = section("function summarizeOneLine(text, maxLen)", "  wrapOrbitEmit();") + "\nwrapOrbitEmit();";
  const win = { fwOrbitEmitRealTrace() {} };
  const ctx = vm.createContext({ window: win, Date });
  vm.runInContext(traceSrc, ctx);
  const store = win.PromptTraceStore;

  store.startPrompt({ promptId: "p-1", prompt: "Fix mobile layout" });
  store.ingestEvent({ kind: "status", title: "Running codex CLI", status: "running" });
  store.ingestEvent({ kind: "status", title: "Thread started", status: "active" });
  store.ingestEvent({ kind: "status", title: "Turn started", status: "started" });
  store.ingestEvent({ kind: "tool_call", call_id: "c-run", title: "Running tool", status: "running" });
  store.ingestEvent({ kind: "tool_call", call_id: "c-err", title: "Lint check", status: "error" });

  // Unrelated promptId must NOT settle p-1
  win.fwOrbitEmitRealTrace({ kind: "prompt_end", promptId: "p-other", ok: true });
  assert.equal(store.getSnapshot().done, false);
  assert.equal(store.getSnapshot().events[0].status, "done");
  assert.equal(store.getSnapshot().events.find(row => row.id === "c-run").status, "running");

  // Matching prompt_end settles open running rows to done, preserving actual error status
  win.fwOrbitEmitRealTrace({ kind: "prompt_end", promptId: "p-1", ok: true });
  const snap1 = store.getSnapshot();
  assert.equal(snap1.done, true);
  assert.equal(snap1.status, "completed");
  assert.deepEqual(Array.from(snap1.events, (e) => e.status), ["done", "done", "done", "done", "error"]);

  // Failed finishPrompt settles open rows to error while keeping already done rows as done
  store.startPrompt({ promptId: "p-2", prompt: "Run checks" });
  store.ingestEvent({ kind: "status", title: "Prepared", status: "done" });
  store.ingestEvent({ kind: "tool_call", call_id: "c-2", title: "Running tool", status: "running" });
  store.finishPrompt({ promptId: "p-2", ok: false, error: "timed_out" });
  const snap2 = store.getSnapshot();
  assert.equal(snap2.status, "failed");
  assert.deepEqual(Array.from(snap2.events, (e) => e.status), ["done", "error"]);
});

test("Mika computeCompanionMood never fabricates failed count, validates PR metadata, and ignores stale failures", () => {
  const moodSrc = section("  function computeCompanionMood(data) {", "  function renderCompanionAvatarPreviews(");
  const now = Date.parse("2026-12-16T12:00:00Z");
  const ctx = vm.createContext({
    liveData: {},
    liveFetchErr: "",
    fmtPctOrUnknown: (v) => v == null ? "unknown" : v + "%",
    Date: Object.assign(function (...a) { return new Date(...a); }, { now: () => now, parse: Date.parse }),
  });
  vm.runInContext(moodSrc, ctx);

  // Missing failed count -> must NOT fabricate "(1 fail)"
  const missingFail = ctx.computeCompanionMood({
    gate_queue: {
      running: [],
      queued: [],
      recent_completed: [{ pr: 408, state: "failed", completed_at: new Date(now - 5 * 60 * 1000).toISOString() }],
    },
  });
  assert.equal(missingFail.mood, "alert");
  assert.match(missingFail.line, /PR #408/);
  assert.match(missingFail.line, /fail count unknown/);
  assert.doesNotMatch(missingFail.line, /\(1 fail\)/);

  // Zero failed count -> distinguished from unknown and must NOT fabricate "(1 fail)"
  const zeroFail = ctx.computeCompanionMood({
    gate_queue: {
      running: [],
      queued: [],
      recent_completed: [{ pr: 408, state: "failed", failed: 0, completed_at: new Date(now - 60 * 1000).toISOString() }],
    },
  });
  assert.equal(zeroFail.mood, "alert");
  assert.match(zeroFail.line, /\(0 test failures\)/);
  assert.doesNotMatch(zeroFail.line, /fail count unknown/);
  assert.doesNotMatch(zeroFail.line, /\(1 fail\)/);

  // Future timestamp -> must NOT trigger a live alert
  const futureFail = ctx.computeCompanionMood({
    gate_queue: {
      running: [],
      queued: [],
      recent_completed: [{ pr: 408, state: "failed", failed: 2, completed_at: new Date(now + 10 * 60 * 1000).toISOString() }],
    },
  });
  assert.notEqual(futureFail.mood, "alert");

  // Real positive failed count -> reported accurately
  const realFail = ctx.computeCompanionMood({
    gate_queue: {
      running: [],
      queued: [],
      recent_completed: [{ pr: 408, state: "failed", failed: 3, completed_at: new Date(now - 60 * 1000).toISOString() }],
    },
  });
  assert.match(realFail.line, /\(3 fail\)/);

  // Missing PR metadata -> suppressed
  const noPr = ctx.computeCompanionMood({
    gate_queue: {
      running: [],
      queued: [],
      recent_completed: [{ state: "failed", failed: 2, completed_at: new Date(now - 60 * 1000).toISOString() }],
    },
  });
  assert.notEqual(noPr.mood, "alert");

  // Stale historical failure (5 hours old) -> suppressed
  const stale = ctx.computeCompanionMood({
    gate_queue: {
      running: [],
      queued: [],
      recent_completed: [{ pr: 408, state: "failed", failed: 2, completed_at: new Date(now - 5 * 60 * 60 * 1000).toISOString() }],
    },
  });
  assert.notEqual(stale.mood, "alert");
});

test("multi-image ingest uses bounded concurrency (3), preserves order, reports progress, and downscales >2048px images", async () => {
  const ingestSrc = section("    async function ingestAttachedFiles(", "    // Composer Ask Clarifying Questions");
  let active = 0;
  let maxActive = 0;
  const resolvers = [];
  const toasts = [];
  const uploadedPayloads = [];
  const ctx = vm.createContext({
    window: { __fwSyncComposerButtons() {}, V1_ROUTES: { postAttachments: "/v1/attachments" } },
    state: { attachments: [], attachmentUploads: 0 },
    isTextLikeFile: () => false,
    renderAttachments() {},
    showToast: (m) => toasts.push(m),
    URL: { createObjectURL: (f) => "blob:" + f.name },
    FileReader: class {
      readAsDataURL(f) {
        this.result = "data:image/jpeg;base64," + "A".repeat(200) + f.name;
        this.onload();
      }
    },
    Image: class {
      set src(v) {
        this._src = v;
        this.naturalWidth = v.includes("huge") ? 4096 : 800;
        this.naturalHeight = v.includes("huge") ? 2048 : 600;
        setImmediate(() => this.onload && this.onload());
      }
    },
    document: {
      createElement(tag) {
        assert.equal(tag, "canvas");
        return {
          width: 0,
          height: 0,
          getContext() { return { drawImage() {} }; },
          toDataURL() {
            assert.equal(this.width, 2048);
            assert.equal(this.height, 1024);
            return "data:image/jpeg;base64,SCALED";
          },
        };
      },
    },
    fetch: async (_url, init) => {
      active++;
      if (active > maxActive) maxActive = active;
      const body = JSON.parse(init.body);
      uploadedPayloads.push(body);
      return await new Promise((resolve) => {
        resolvers.push(() => {
          active--;
          resolve({ ok: true, status: 200, json: async () => ({ upload_id: "id-" + body.name }) });
        });
      });
    },
  });
  vm.runInContext(ingestSrc, ctx);

  const files = [
    { name: "0-huge.jpg", size: 2 * 1024 * 1024, type: "image/jpeg" },
    { name: "1-b.jpg", size: 1000, type: "image/jpeg" },
    { name: "2-c.jpg", size: 1000, type: "image/jpeg" },
    { name: "3-d.jpg", size: 1000, type: "image/jpeg" },
    { name: "4-e.jpg", size: 1000, type: "image/jpeg" },
  ];
  const run = ctx.window.fwAttachFiles(files);
  // Wait for first 3 to reach fetch
  for (let i = 0; i < 10 && resolvers.length < 3; i++) await new Promise((r) => setImmediate(r));
  assert.equal(resolvers.length, 3);
  assert.equal(maxActive, 3);
  // Resolve out-of-order: index 2, then 0, then 1, then remaining
  resolvers.splice(2, 1)[0]();
  for (let i = 0; i < 10 && resolvers.length < 3; i++) await new Promise((r) => setImmediate(r));
  assert.equal(maxActive, 3);
  while (resolvers.length) {
    resolvers.pop()();
    await new Promise((r) => setImmediate(r));
  }
  const added = await run;
  assert.equal(added, 5);
  assert.deepEqual(ctx.state.attachments.map((a) => a.name), files.map((f) => f.name));
  const hugeReq = uploadedPayloads.find((p) => p.name === "0-huge.jpg");
  assert.equal(hugeReq.data_url, "data:image/jpeg;base64,SCALED");
  assert.ok(toasts.some((t) => /Uploading 5 files/.test(t)));
  assert.ok(toasts.some((t) => /Uploaded \d+\/5/.test(t)));
});

test("BL-0191 Web Settings consolidates everyday controls first, collapses advanced folds, and preserves all settings", () => {
  const settingsHtml = section('id="settingsSheet"', 'id="customizeFwBackdrop"');

  // Everyday sections precede Advanced folds
  assert.ok(settingsHtml.indexOf('id="fwReplySettings"') < settingsHtml.indexOf('id="settingsFileVisibilityFold"'));
  assert.ok(settingsHtml.indexOf('id="settingsThemeGalleryGroup"') < settingsHtml.indexOf('id="settingsThemeStudioFold"'));
  assert.ok(settingsHtml.indexOf('id="settingsProvidersGroup"') < settingsHtml.indexOf('id="settingsUniversalProviderFold"'));
  assert.ok(settingsHtml.indexOf('id="settingsDelegationGroup"') < settingsHtml.indexOf('id="settingsCoreFold"'));

  // Advanced/developer folds exist and default closed
  const advancedFolds = [
    "settingsModeCompareFold",
    "settingsUpdaterAdvancedFold",
    "settingsOverviewBlocksFold",
    "settingsFileVisibilityFold",
    "settingsQuickJumpFold",
    "settingsThemeStudioFold",
    "settingsVibeThemeFold",
    "settingsCustomColorsFold",
    "settingsLiveWallpaperFold",
    "settingsT3DisplayFold",
    "settingsUniversalProviderFold",
    "settingsCustomHarnessFold",
    "settingsPolymathPacksFold",
    "settingsReviewProcessFold",
    "settingsOverviewProvidersFold",
    "settingsOrbitRingOrderFold",
    "settingsCoreFold",
    "settingsJsonInspectorFold",
  ];
  for (const foldId of advancedFolds) {
    const tag = settingsHtml.match(new RegExp(`<details\\b[^>]*\\bid="${foldId}"[^>]*>`));
    assert.ok(tag, `missing <details id="${foldId}">`);
    assert.doesNotMatch(tag[0], /\bopen\b/, `${foldId} should default closed`);
  }

  // Zero dropped settings or custom-creation flows
  const preservedIds = [
    "fwReplyNotifications", "fwReplyBubbles", "fwServerUrlInput", "fwUpdaterMetaPanel",
    "settingsOverviewBlocksList", "settingsMaxUsageToggle", "visibilityMode",
    "settingsDesignThemeGroup", "settingsThemeGallery", "settingsFontSizeGroup",
    "settingsMenuSizeGroup", "settingsBackgroundsGroup", "settingsCompanionToggle",
    "themeStudio", "vibeThemeInput", "settingsColorAccent", "fwLiveBgPresetGroup", "t3Console",
    "settingsBuiltinProvidersList", "mainConsoleRoute", "orchDecision", "stayInConsoleToggle",
    "modelCatalogPanel", "fwWaProviderForm", "customHarnessPanel", "packPanel", "reviewProcessPanel",
    "settingsOrbitRingOrderList", "settingsAutoDelegateToggle", "fwEngineAddCustomLoopBtn",
    "fwEngineRagEngineSelect", "settingsCoreGroup", "userCores", "automationPanel",
    "settingsProEnvGroup", "fwEngineJsonInspectorBar", "engineResetAppearanceBtn",
  ];
  for (const id of preservedIds) {
    assert.ok(settingsHtml.includes(`id="${id}"`), `preserved setting ID missing: ${id}`);
  }

  // Search auto-opens matching folds and restores them on clear
  const searchScript = html.match(/<script id="fwSettingsSearchScript">([\s\S]*?)<\/script>/)[1];
  const classes = new Set();
  const group = {
    textContent: "Custom CLI Harnesses",
    matches: () => false,
    classList: { toggle: (c, on) => on ? classes.add(c) : classes.delete(c) },
  };
  const fold = { open: false, dataset: {}, closest: () => classes.has("is-search-hidden") ? group : null };
  const body = {
    addEventListener() {},
    querySelectorAll: selector => selector === ".settings-page" ? [group] : [fold],
  };
  let onInput;
  const input = { value: "", addEventListener: (_t, fn) => { onInput = fn; } };
  const sheet = { classList: { toggle() {} } };
  const byId = { settingsSheet: sheet, settingsSheetBody: body, settingsSearchInput: input };
  vm.runInNewContext(searchScript, {
    document: { getElementById: (id) => byId[id] ?? null },
    MutationObserver: class { observe() {} disconnect() {} },
  });

  input.value = "Harnesses";
  onInput();
  assert.equal(fold.open, true);
  assert.equal(fold.dataset.fwSearchOpened, "1");

  input.value = "";
  onInput();
  assert.equal(fold.open, false);
  assert.equal(fold.dataset.fwSearchOpened, undefined);
});

test("select tooltip reads only wrapping label text and ignores child option text", () => {
  const tipScript = section(" function labelText(lbl){", " const MUTATION_BATCH_MS=60;");
  const ctx = vm.createContext({ ids: {}, actions: {} });
  vm.runInContext(tipScript, ctx);
  const optionNodes = ["Balanced", "Max Quality", "Min Cost", "Optimal (Cost-Aware)"].map((t) => ({
    nodeType: 1,
    matches: (s) => s.includes("option"),
    childNodes: [{ nodeType: 3, nodeValue: t }],
    textContent: t,
  }));
  const selectNode = {
    nodeType: 1,
    id: "",
    dataset: {},
    name: "profile",
    getAttribute: () => null,
    matches: (s) => s.includes("select"),
    childNodes: optionNodes,
    textContent: "BalancedMax QualityMin CostOptimal (Cost-Aware)",
  };
  const labelNode = {
    nodeType: 1,
    childNodes: [{ nodeType: 3, nodeValue: "Goal " }, selectNode],
    textContent: "Goal BalancedMax QualityMin CostOptimal (Cost-Aware)",
  };
  selectNode.labels = [labelNode];
  assert.equal(ctx.describe(selectNode), "Choose Goal.");
});

test("pace goal labels cross-provider API price as cheapest API alternative and wraps Reset Auto on mobile", () => {
  const paceJs = fs.readFileSync(path.join(ROOT, "web", "assets", "pace_goal.js"), "utf8");
  assert.match(paceJs, /"cheapest API alternative: "\s*\+\s*api\.provider\s*\+\s*" "\s*\+\s*api\.detail/);
  assert.doesNotMatch(paceJs, /api\.provider\s*\+\s*" API "\s*\+\s*api\.detail/);

  const mobileIdx = html.lastIndexOf("#tab-constellation .orb-bezel-top {");
  assert.ok(mobileIdx > 0, "expected <= 859px mobile panel-head block");
  const mobileBlock = html.slice(mobileIdx, mobileIdx + 800);
  assert.match(mobileBlock, /\.panel-head\s*>\s*\.fw-head-right\s*\{[^}]*flex-wrap:\s*wrap\s*!important[^}]*justify-content:\s*flex-start\s*!important/s);
  assert.match(mobileBlock, /\.panel-head\s*>\s*\.fw-head-right\s*>\s*\.keycap-btn\s*\{[^}]*max-width:\s*100%[^}]*flex-shrink:\s*0/s);
});

test("What Usage Mode Is Doing stays Unavailable offline and hydrates read-only live daemon state", () => {
  const levers = ["symbol_rag", "local_embeddings", "review_packets", "local_offload", "step_down_pacing", "bounded_workers"];
  const buttons = levers.map((k) => {
    const attrs = { "data-usage-lever": k, "aria-checked": "true" };
    return {
      disabled: false,
      title: "",
      getAttribute: (a) => attrs[a] ?? null,
      setAttribute: (a, v) => { attrs[a] = String(v); },
    };
  });
  const tag = { textContent: "", className: "" };
  const win = {};
  const ctx = vm.createContext({
    window: win,
    document: {
      getElementById: (id) => (id === "usageEffActiveTag" ? tag : null),
      querySelectorAll: (sel) => (sel === "#usageEffLeversList [data-usage-lever]" ? buttons : []),
    },
  });
  vm.runInContext(section("(function initUsageEffLevers()", "  // Place the disclosure"), ctx);

  // Offline / unhydrated -> Unavailable + all disabled & false
  assert.equal(tag.textContent, "Unavailable");
  assert.ok(buttons.every((b) => b.disabled && b.getAttribute("aria-checked") === "false"));

  // Hydrated live daemon state -> reflects live capabilities read-only
  win.syncUsageEffLevers(
    {
      rag: { healthy: true, vectors: 1200, backend: "sqlite_fts5" },
      services: { bonsai: { up: true } },
      gate_queue: { available: true, running: [], queued: [] },
      toggles: { gate_queue_enabled: true },
    },
    { enabled: true, modules: { cacheBatch: true, glidePath: true, spillover: true } }
  );
  assert.equal(tag.textContent, "6/6 Active");
  assert.equal(tag.className, "tag ok mono");
  assert.ok(buttons.every((b) => b.disabled && b.getAttribute("aria-checked") === "true"));

  // Partial live state -> accurate subset count
  win.syncUsageEffLevers(
    {
      rag: { healthy: true, vectors: 0, vector_collections: [], backend: "" },
      services: { bonsai: { up: false } },
      gate_queue: { available: true },
      toggles: { gate_queue_enabled: true },
    },
    { enabled: false, modules: { cacheBatch: true, glidePath: true, spillover: false } }
  );
  assert.equal(tag.textContent, "2/6 Active");
  assert.equal(buttons[0].getAttribute("aria-checked"), "true");
  assert.equal(buttons[1].getAttribute("aria-checked"), "false");
  assert.equal(buttons[5].getAttribute("aria-checked"), "true");
});

test("assistant chat bubble header wraps model label and Collapse button cleanly without collision", () => {
  for (const css of [html, editorialCss]) {
    assert.match(css, /\.orch-entry-head\s*\{[^}]*display:\s*flex[^}]*flex-wrap:\s*wrap[^}]*gap:\s*8px/s);
    assert.match(css, /\.orch-entry-head\s*>\s*\.reply-toggle\s*\{[^}]*flex-shrink:\s*0/s);
  }

  function makeEl(tag) {
    const node = {
      tagName: tag.toUpperCase(),
      className: "",
      dataset: {},
      children: [],
      attrs: {},
      hidden: false,
      disabled: false,
      textContent: "",
      parentNode: null,
      classList: {
        contains: (c) => node.className.split(/\s+/).includes(c),
      },
      setAttribute: (k, v) => { node.attrs[k] = String(v); },
      addEventListener() {},
      closest: () => null,
      get firstElementChild() { return node.children[0] || null; },
      append(...items) {
        for (const it of items) {
          if (it.parentNode) {
            const idx = it.parentNode.children.indexOf(it);
            if (idx >= 0) it.parentNode.children.splice(idx, 1);
          }
          it.parentNode = node;
          node.children.push(it);
        }
      },
      before(...items) {
        const idx = node.parentNode.children.indexOf(node);
        for (let i = 0; i < items.length; i++) {
          items[i].parentNode = node.parentNode;
          node.parentNode.children.splice(idx + i, 0, items[i]);
        }
      },
      after(...items) {
        const idx = node.parentNode.children.indexOf(node);
        for (let i = 0; i < items.length; i++) {
          items[i].parentNode = node.parentNode;
          node.parentNode.children.splice(idx + 1 + i, 0, items[i]);
        }
      },
    };
    return node;
  }

  const row = makeEl("article");
  row.className = "orch-entry";
  row.dataset.kind = "assistant";
  const label = makeEl("strong");
  label.textContent = "codex · gpt-6.2-sol";
  const body = makeEl("div");
  body.className = "fw-md";
  body.textContent = "Reply text";
  row.append(label, body);
  row.querySelector = () => body;

  const restored = makeEl("article");
  restored.className = "orch-entry";
  restored.dataset.kind = "assistant";
  const existingHead = makeEl("div");
  existingHead.className = "orch-entry-head";
  const restoredLabel = makeEl("strong");
  restoredLabel.textContent = "antigravity · gemini-4-neon";
  existingHead.append(restoredLabel);
  const restoredBody = makeEl("div");
  restoredBody.className = "fw-md";
  restoredBody.textContent = "Restored reply text";
  restored.append(existingHead, restoredBody);
  restored.querySelector = () => restoredBody;

  const toolbar = makeEl("button");
  const stream = { querySelector: () => null, querySelectorAll: () => [row, restored] };
  const scriptSrc = html.match(/<script id="orchReplyDisclosure">([\s\S]*?)<\/script>/)[1];
  vm.runInNewContext(scriptSrc, {
    document: { createElement: makeEl, getElementById: (id) => (id === "orchStream" ? stream : toolbar) },
    window: {},
    MutationObserver: class { observe() {} },
  });

  assert.equal(row.children[0].className, "orch-entry-head");
  assert.equal(row.children[0].children[0], label);
  assert.equal(row.children[0].children[1].className, "reply-toggle");
  assert.equal(row.children[1].className, "reply-preview");
  assert.equal(row.children[2], body);

  assert.equal(restored.children[0], existingHead);
  assert.equal(existingHead.children[0], restoredLabel);
  assert.equal(existingHead.children[1].className, "reply-toggle");
  assert.equal(restored.children[1].className, "reply-preview");
  assert.equal(restored.children[2], restoredBody);
});

test("chat stream anchors bottom-to-top and console stays pinned with collapse-into-pill toggle", () => {
  const html = require("./support/web_page.cjs").dashboardPage();
  const css = fs.readFileSync(path.join(ROOT, "web", "assets", "styles", "main-console-editorial.css"), "utf8");
  const js = fs.readFileSync(path.join(ROOT, "web", "assets", "collapsible_bottom_nav.js"), "utf8");

  assert.match(css, /\.orch-stream\s*>\s*:first-child\s*\{[^}]*margin-top:\s*auto/);
  assert.match(css, /#orchPage\.is-docked-main\s+#orchCompose,\s*#orchCompose\s*\{[^}]*position:\s*sticky;[^}]*bottom:\s*0/);
  assert.match(css, /#orchPage\.is-docked-main\s+#orchCompose\.is-collapsed,\s*#orchCompose\.is-collapsed\s*\{/);
  assert.match(css, /#orchCompose\.is-collapsed\s*>\s*:not\(#orchComposePill\)\s*\{[^}]*display:\s*none/);
  assert.match(html, /id="orchComposeMinBtn"[^>]*aria-controls="orchComposeCard"/);
  assert.match(html, /id="orchComposePill"[^>]*hidden[^>]*aria-controls="orchComposeCard"/);

  const storage = new Map();
  const cssVars = new Map();
  let focused = null;
  function mkEl(id) {
    const classes = new Set();
    const attrs = new Map();
    const listeners = new Map();
    return {
      id,
      hidden: id === "orchComposePill",
      style: { setProperty: () => {}, removeProperty: () => {} },
      classList: {
        add: (c) => classes.add(c),
        remove: (c) => classes.delete(c),
        toggle: (c, force) => (force === undefined ? (classes.has(c) ? classes.delete(c) : classes.add(c)) : (force ? classes.add(c) : classes.delete(c))),
        contains: (c) => classes.has(c),
      },
      setAttribute: (k, v) => attrs.set(k, String(v)),
      getAttribute: (k) => attrs.get(k),
      addEventListener: (ev, fn) => listeners.set(ev, fn),
      click: () => listeners.get("click")?.({ stopPropagation() {}, preventDefault() {} }),
      focus: () => { focused = id; },
      contains: () => false,
      querySelector: () => null,
      querySelectorAll: () => [],
      getBoundingClientRect: () => ({ height: classes.has("is-collapsed") ? 46 : 148, width: 320, left: 0, top: 0, right: 320, bottom: 148 }),
    };
  }
  const els = {
    fwNavOrbToggle: mkEl("fwNavOrbToggle"),
    fwNavPillClose: mkEl("fwNavPillClose"),
    openSettingsBtn: mkEl("openSettingsBtn"),
    orchCompose: mkEl("orchCompose"),
    orchComposeMinBtn: mkEl("orchComposeMinBtn"),
    orchComposePill: mkEl("orchComposePill"),
    orchDraft: mkEl("orchDraft"),
  };
  const bottomNav = mkEl("bottomNav");
  bottomNav.querySelector = (sel) => mkEl(sel);
  const doc = {
    getElementById: (id) => els[id] || null,
    querySelector: (sel) => (sel === ".bottom-nav" ? bottomNav : null),
    querySelectorAll: () => [],
    addEventListener: () => {},
    documentElement: { style: { setProperty: (k, v) => cssVars.set(k, v) } },
  };
  const win = {
    innerWidth: 390,
    innerHeight: 844,
    addEventListener: () => {},
    matchMedia: () => ({ matches: false, addEventListener: () => {} }),
  };
  vm.runInNewContext(js, {
    window: win,
    document: doc,
    localStorage: { getItem: (k) => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, String(v)), removeItem: (k) => storage.delete(k) },
    requestAnimationFrame: (fn) => fn(),
  });

  assert.equal(cssVars.get("--fw-composer-h"), "148px");
  els.orchComposeMinBtn.click();
  assert.equal(els.orchCompose.classList.contains("is-collapsed"), true);
  assert.equal(els.orchComposePill.hidden, false);
  assert.equal(els.orchComposePill.getAttribute("aria-expanded"), "false");
  assert.equal(els.orchComposeMinBtn.getAttribute("aria-expanded"), "false");
  assert.equal(storage.get("fw_orch_compose_collapsed"), "1");
  assert.equal(cssVars.get("--fw-composer-h"), "46px");
  assert.equal(focused, "orchComposePill");

  els.orchComposePill.click();
  assert.equal(els.orchCompose.classList.contains("is-collapsed"), false);
  assert.equal(els.orchComposePill.hidden, true);
  assert.equal(els.orchComposePill.getAttribute("aria-expanded"), "true");
  assert.equal(els.orchComposeMinBtn.getAttribute("aria-expanded"), "true");
  assert.equal(storage.get("fw_orch_compose_collapsed"), "0");
  assert.equal(cssVars.get("--fw-composer-h"), "148px");
  assert.equal(focused, "orchDraft");
});
