"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = require("./support/web_page.cjs").dashboardPage();

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, `section not found: ${start} -> ${end}`);
  return html.slice(i, j);
}

test("sendT3Draft snapshots attachments and retains them on failed or throwing sends", async () => {
  const removed = [];
  const a1 = { upload_id: "att-1" };
  const a2 = { upload_id: "att-2" };
  const ctx = vm.createContext({
    URL: { revokeObjectURL() {} },
    state: { attachments: [a1] },
    window: {},
    renderAttachments() {}
  });
  vm.runInContext(
    section("async function sendT3Draft(", "function renderAttachments("),
    ctx
  );

  // Failed send (returns false) must not drop attachments
  ctx.window.__fwReplyT3 = async (_chat, _msg, sent) => {
    assert.deepEqual(sent, [a1]);
    return false;
  };
  assert.equal(await ctx.sendT3Draft({ id: "t1" }, "hi"), false);
  assert.deepEqual(ctx.state.attachments, [a1]);

  // Throwing send must not drop attachments
  ctx.window.__fwReplyT3 = async () => { throw new Error("network"); };
  assert.equal(await ctx.sendT3Draft({ id: "t1" }, "hi"), false);
  assert.deepEqual(ctx.state.attachments, [a1]);

  // Successful send removes only the snapshotted attachments, keeping newer ones
  ctx.window.__fwReplyT3 = async () => {
    ctx.state.attachments.push(a2);
    return true;
  };
  assert.equal(await ctx.sendT3Draft({ id: "t1" }, "hi"), true);
  assert.deepEqual(ctx.state.attachments, [a2]);
  assert.equal(removed.length, 0);
});

test("steerActiveTurn retains draft on HTTP 409 and 413 without uncertain tracking", async () => {
  for (const status of [409, 413]) {
    const tracked = [];
    const followUps = [];
    const draft = { value: "steer payload" };
    const inline = { value: "steer payload" };
    let retainedStatus = null;
    const stateEl = { textContent: "" };
    const ctx = {
      window: {
        __fwWorkingTurn: { promptId: "run_1", threadId: "thr_1" },
        __fwSteerQueue: {
          trackSteer: (...args) => tracked.push(args),
          addFollowUp: (...args) => followUps.push(args)
        }
      },
      demo: false,
      draft,
      inline,
      STEER_STATE_WAITING: "waiting",
      STEER_STATE_UNSENT: "unsent",
      STEER_STATE_FOLLOW_UP: "follow-up",
      addEntry: () => ({ steerStateEl: stateEl }),
      fetch: async () => ({ ok: false, status, json: async () => ({ ok: false }) })
    };
    vm.runInNewContext(section("function steerActiveTurn(", "window.__fwOrchSteer ="), ctx);

    const ok = await ctx.steerActiveTurn("steer payload", undefined, {
      onRetainDraft: (code) => { retainedStatus = code; }
    });
    assert.equal(ok, false);
    assert.equal(retainedStatus, status);
    assert.equal(draft.value, "steer payload");
    assert.equal(inline.value, "steer payload");
    assert.equal(tracked.length, 0);
    assert.equal(followUps.length, 0);
    assert.doesNotMatch(stateEl.textContent, /kept in queue/i);
    assert.match(stateEl.textContent, /kept in composer/i);
    if (status === 409) assert.equal(stateEl.textContent, "not delivered · kept in composer");
    if (status === 413) assert.match(stateEl.textContent, /too large/i);
  }
});

test("routed steer clears original draft on success, keeps new user edits, and retains on 409", async () => {
  const submitBlock = section(
    '    async function steerComposerDraft(message) {',
    "      if (!message && (demo || !state.attachments.length)) return;"
  ) + "    });";

  function makeHarness(steerImpl) {
    let submitHandler = null;
    const draft = { value: "use codex, explain this" };
    const inline = { value: "use codex, explain this" };
    const calls = { steer: [], cleared: 0 };
    const ctx = vm.createContext({
      form: { addEventListener: (ev, fn) => { if (ev === "submit") submitHandler = fn; } },
      draft,
      inline,
      state: { attachmentUploads: 0, attachments: [] },
      demo: false,
      demoRunning: false,
      liveRunning: () => true,
      isAdhocRoutingActive: () => false,
      showToast() {},
      updateGoalClarity() { calls.cleared += 1; },
      syncRunningComposerButtons() {},
      addEntry() {},
      sendT3Draft: async () => false,
      steerActiveTurn: async (msg, qid, opts) => {
        calls.steer.push(msg);
        return steerImpl(msg, qid, opts, draft);
      },
      window: {
        __fwCurrentT3: () => null,
        __fwHandleNlModelRoute: (msg) => ({
          matched: true,
          trailingPrompt: msg.replace(/^use codex,\s*/i, ""),
          target: { toastText: "Codex" }
        })
      }
    });
    vm.runInContext(submitBlock, ctx);
    return { submitHandler, draft, inline, calls };
  }

  // 1. Successful routed steer clears original draft even though message was stripped
  const okRun = makeHarness(async () => true);
  await okRun.submitHandler({ preventDefault() {} });
  assert.deepEqual(okRun.calls.steer, ["explain this"]);
  assert.equal(okRun.draft.value, "");
  assert.equal(okRun.inline.value, "");

  // 2. If user edits draft while routed steer is in-flight, keep the new text
  const editedRun = makeHarness(async (_msg, _qid, _opts, draft) => {
    draft.value = "typed something new";
    return true;
  });
  await editedRun.submitHandler({ preventDefault() {} });
  assert.equal(editedRun.draft.value, "typed something new");

  // 3. Retained draft on 409 preserves original draft
  const retainRun = makeHarness(async (_msg, _qid, opts) => {
    opts.onRetainDraft(409);
    return false;
  });
  await retainRun.submitHandler({ preventDefault() {} });
  assert.equal(retainRun.draft.value, "use codex, explain this");
});

test("side-chat deliver includes a stable requestId across retries", async () => {
  const bodies = [];
  let attempt = 0;
  const storage = new Map();
  const list = { children: [], replaceChildren() { this.children = []; }, append(el) { this.children.push(el); } };
  const input = { value: "", focus() {} };
  const auto = { checked: false };
  const submitBtn = { textContent: "" };
  const form = {
    querySelector: (sel) => ({ textarea: input, input: auto, button: submitBtn }[sel])
  };
  const pane = {
    hidden: false,
    querySelector: (sel) => ({
      form,
      "[role=log]": list,
      "[role=alert]": { textContent: "" },
      "header button": { onclick: null, click() {} }
    }[sel])
  };
  const toggle = { setAttribute() {}, focus() {} };
  const ctx = vm.createContext({
    window: {
      __fwWorkingTurn: { promptId: "p_live" },
      __fwActiveChatThreadId: "thr_side"
    },
    document: {
      getElementById: (id) => ({ sideChat: pane, sideToggle: toggle }[id] || null),
      createElement: () => ({
        dataset: {},
        children: [],
        append(...n) { this.children.push(...n); }
      })
    },
    localStorage: {
      getItem: (k) => storage.get(k) ?? null,
      setItem: (k, v) => storage.set(k, v)
    },
    queue: {
      currentKey: () => "thr_side",
      isRunHere: () => true,
      addFollowUp: () => true,
      addLateSteer() {},
      trackSteer() {}
    },
    fetch: async (_url, opts) => {
      bodies.push(JSON.parse(opts.body));
      attempt += 1;
      if (attempt === 1) return { ok: false, status: 500, json: async () => ({}) };
      return { ok: true, status: 200, json: async () => ({ ok: true, steer: { id: "st_1" } }) };
    }
  });
  const body = section('  const prefix = "fw_side_chat_v1:";', "  sync();");
  vm.runInContext(
    `const pane = document.getElementById("sideChat");
     const toggle = document.getElementById("sideToggle");
     const form = pane.querySelector("form");
     const input = form.querySelector("textarea");
     const auto = form.querySelector("input");
     const list = pane.querySelector("[role=log]");\n` + body + "\n  sync();",
    ctx
  );

  ctx.window.__fwSideChat.routeNote("thr_side", "Check retry idempotency");
  const saved = JSON.parse(storage.get("fw_side_chat_v1:thread:thr_side"));
  const noteId = saved.notes[0].id;
  await ctx.window.__fwSideChat.steer("thr_side", noteId);
  await ctx.window.__fwSideChat.steer("thr_side", noteId);

  assert.equal(bodies.length, 2);
  assert.match(bodies[0].requestId, /^side_[a-zA-Z0-9_-]+$/);
  assert.equal(bodies[0].requestId, bodies[1].requestId);
  assert.equal(bodies[0].prompt_id, "p_live");
  assert.equal(bodies[0].message, "Check retry idempotency");

  // A dispatch lock makes isRunHere true even before this thread owns a prompt.
  ctx.window.__fwActivePromptId = "p_other";
  ctx.window.__fwWorkingTurn = null;
  ctx.window.__fwSideChat.routeNote("thr_side", "while preparing");
  const next = JSON.parse(storage.get("fw_side_chat_v1:thread:thr_side")).notes[1];
  await ctx.window.__fwSideChat.steer("thr_side", next.id);
  assert.equal(bodies[2].thread_id, "thr_side");
  assert.equal(bodies[2].prompt_id, undefined);
});

test("leftover simulated voice handler and dead #orchSideChatsBar wiring are removed", () => {
  assert.doesNotMatch(html, /Check auth token rotation tests and keep changes in a worktree/);
  assert.doesNotMatch(html, /\bvoiceListening\b/);
  assert.doesNotMatch(html, /id="orchSideChatsBar"/);
  assert.doesNotMatch(html, /\.orch-side-chats-bar\s*\{/);
  assert.doesNotMatch(html, /function renderSideChatsBar\(/);
  assert.match(html, /window\.__fwCompactThreadLabel\s*=\s*compactThreadLabel/);
});

test("Overview Maximize Token removes simulated telemetry and reports unknown when liveData is absent", () => {
  assert.doesNotMatch(html, /id="maxuTelemetryToggle"/);
  assert.doesNotMatch(html, /\bmanualUnknownSim\b/);
  assert.doesNotMatch(html, /Sim All-Unknown/);

  const ctx = vm.createContext({
    state: {
      providers: [],
      maximizeUsage: { enabled: true, modules: { kickoff: true } }
    },
    liveData: null,
    MAX_USAGE_LEVERS: [{ key: "kickoff", gain: 16 }],
    $: () => ({})
  });
  vm.runInContext(
    section("function fmtPctOrUnknown(", "function buildLiveProviders(") +
    section("function cloudQuota(", "function setMaxUsageEnabled("),
    ctx
  );
  const proj = ctx.computeMaxUsageProjection();
  assert.equal(proj.telemetryUnknown, true);
  assert.equal(proj.allUnknown, true);
  assert.equal(proj.knownCloudProviders.length, 0);
  const copy = ctx.getMaximizeUsageLiveCopy(proj);
  assert.equal(copy.badgeText, "Maximize Token: HOLD");
  assert.match(copy.liveText, /unknown/i);
});

test("setMaxUsageEnabled toast reports HOLD · UNKNOWN when all telemetry is unknown", async () => {
  const toasts = [];
  let saved = true;
  const ctx = vm.createContext({
    state: {
      providers: [],
      maximizeUsage: { enabled: false, modules: { kickoff: true } }
    },
    liveData: null,
    MAX_USAGE_LEVERS: [{ key: "kickoff", gain: 16 }],
    maxUsageLive: () => true, maxUsagePhase: "confirmed",
    persistMaximizeUsage: async () => saved,
    renderMaximizeUsage() {},
    renderOverviewStatus() {},
    showToast: (msg) => toasts.push(msg),
    $: () => ({})
  });
  vm.runInContext(
    section("function fmtPctOrUnknown(", "function buildLiveProviders(") +
    section("function maxUsageEditable(", "function maxUsageScope(") +
    section("function cloudQuota(", "function toggleMaxUsageModule("),
    ctx
  );

  ctx.setMaxUsageEnabled(true, false);
  ctx.setMaxUsageEnabled(false, false);
  assert.equal(toasts.length, 0, "nothing is reported before the save settles");
  await new Promise(setImmediate);
  assert.equal(toasts.length, 2);
  assert.match(toasts[0], /ON \(HOLD · UNKNOWN\)/);
  assert.match(toasts[1], /OFF \(HOLD · UNKNOWN\)/);
  assert.doesNotMatch(toasts[0], /%/);
  assert.doesNotMatch(toasts[1], /40%|%/);
  saved = false;
  ctx.setMaxUsageEnabled(true, false);
  await new Promise(setImmediate);
  assert.match(toasts[2], /not saved/);
});

test("CORE Gate renders unavailable/unknown when available is false", () => {
  const els = {};
  const $ = (id) => (els[id] ??= { textContent: "", className: "", innerHTML: "", style: {} });
  const ctx = vm.createContext({
    $,
    escapeHtml: (s) => String(s ?? ""),
    safeHttpUrl: (u) => String(u ?? ""),
    openPrView: () => ({ visible: [], conflicts: [], label: "0", conflictLabel: "0", summary: "0 open" }),
    document: { createElement: () => ({ className: "", innerHTML: "" }) }
  });
  vm.runInContext(
    section("  function renderLiveOverviewStream(data) {", "    // Bottom bar reflects real Disk C:") + "  }",
    ctx
  );
  ctx.renderLiveOverviewStream({
    open_prs: { ok: true, items: [] },
    gate_queue: { available: false, running: [], queued: [] },
    hardware: {}
  });
  assert.equal(els.gateQueueLed.className, "led amber");
  assert.equal(els.gateQueueMinSummary.textContent, "Unavailable");
  assert.equal(els.overviewQueueTag.textContent, "UNAVAILABLE");
  assert.equal(els.overviewQueueTag.className, "tag mono amber");
  assert.equal(els.ragStage3Stat.textContent, "Unknown");
  assert.match(els.overviewQueueSummaryText.textContent, /unavailable/i);
  assert.match(els.overviewQueueList.innerHTML, /unavailable/i);

  assert.match(
    html,
    /\$\("kpiStreamsVal"\)\.textContent = gqAvailable \? \(runArr\.length \+ " run · " \+ qArr\.length \+ " q"\) : "Unknown"/
  );
  assert.match(
    html,
    /\$\("kpiStreamsLed"\)\.className = "led " \+ \(!gqAvailable \? "amber"/
  );
});

test("buildLiveMachines local host card reports unavailable/unknown when gate_queue.available is false", () => {
  const ctx = vm.createContext({
    window: {},
    fmtPctOrUnknown: (v) => (v == null ? "Unknown" : `${v}%`),
    fmtDurShort: (s) => `${s}s`,
    fmtDateTimeShort: (s) => String(s || "")
  });
  vm.runInContext(fs.readFileSync(path.join(__dirname, "../web/assets/gpu_memory.js"), "utf8"), ctx);
  vm.runInContext(
    section("  function buildLiveMachines(data) {", "  function renderTeamGatePoolsMarkup("),
    ctx
  );
  const machines = ctx.buildLiveMachines({
    fleet: { nodes: [{ is_self: true, online: true, host: "WIN-DEV", ip: "100.64.0.1" }] },
    hardware: {},
    services: {},
    gate_queue: { available: false, running: [], queued: [] }
  });
  assert.equal(machines.length, 1);
  assert.match(machines[0].sys.jobs, /unavailable|unknown/i);
  assert.doesNotMatch(machines[0].sys.jobs, /idle|0 queued/i);
});

test("Phone PWA head links the real manifest route cleanly", () => {
  const head = section("<head>", "</head>");
  assert.match(head, /<link\s+rel="manifest"\s+href="\/app\/manifest\.webmanifest">/);
  assert.match(head, /<meta\s+name="theme-color"\s+content="#07080A">/);
});
