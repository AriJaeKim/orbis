"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");
const INDEX_HTML = fs.readFileSync(path.join(ROOT, "web", "index.html"), "utf8");
const V1_ROUTES_SRC = fs.readFileSync(
  path.join(ROOT, "web", "assets", "generated", "v1-routes.js"),
  "utf8"
);
const V1_ROUTES = vm.runInNewContext(V1_ROUTES_SRC.replaceAll("export ", "") + "\nV1_ROUTES");

function sliceBetween(begin, end) {
  const a = INDEX_HTML.indexOf(begin);
  const b = INDEX_HTML.indexOf(end, a);
  assert.ok(a >= 0 && b > a, `markers not found: ${begin} .. ${end}`);
  return INDEX_HTML.slice(a, b + end.length);
}

function loadColabControls(fetchImpl) {
  const snippet = sliceBetween("/* fw-colab-controls:begin */", "/* fw-colab-controls:end */");
  const windowObj = { setTimeout, clearTimeout };
  const sandbox = {
    window: windowObj,
    fetch: fetchImpl || (async () => ({ ok: true, status: 200, json: async () => ({}) })),
    escapeHtml: (v) => String(v ?? ""),
    renderOverviewProviders: () => {},
    renderProviders: () => {},
    showToast: () => {}
  };
  vm.runInNewContext(snippet, sandbox);
  return windowObj;
}

test("dispatch_preview uses V1_ROUTES.postDispatchEvaluate and formats decisions", async () => {
  globalThis.V1_ROUTES = V1_ROUTES;
  const preview = require("../web/assets/dispatch_preview.js");
  assert.equal(V1_ROUTES.postDispatchEvaluate, "/v1/dispatch/evaluate");

  const calls = [];
  const fakeFetch = async (url, init) => {
    calls.push({ url, method: init.method, body: JSON.parse(init.body) });
    return {
      ok: true,
      status: 200,
      json: async () => ({
        allowed: true,
        provider: "codex",
        model: "gpt-6.3-astra",
        effort: "medium",
        effective_risk: "high",
        escalated_risk: true,
        reason: "high-risk path escalation",
        fallback: { provider: "antigravity", model: "gemini-4-neon", effort: "medium" }
      })
    };
  };

  const { payload, decision } = await preview.evaluateDispatch(
    { phase: "audit", stall_count: 2, blind_review: true, high_risk: true, author_provider: "claude" },
    fakeFetch
  );
  assert.deepEqual(payload, {
    stall_count: 2,
    task_kind: "blind_review",
    risk_level: "high",
    author_provider: "claude"
  });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/v1/dispatch/evaluate");
  assert.equal(calls[0].method, "POST");
  assert.deepEqual(calls[0].body, payload);

  const formatted = preview.formatDecision(decision);
  assert.match(formatted, /codex · gpt-6\.3-astra · effort=medium/);
  assert.match(formatted, /risk=high \(escalated\)/);
  assert.match(formatted, /fallback=antigravity\/gemini-4-neon/);

  const blocked = preview.formatDecision({ allowed: false, reason: "quota cap reached" });
  assert.equal(blocked, "Blocked · quota cap reached");

  const scheduleTag = INDEX_HTML.indexOf('<script src="/assets/schedule-compute.js"></script>');
  const previewTag = INDEX_HTML.indexOf('<script src="/assets/dispatch_preview.js"></script>');
  assert.ok(scheduleTag > 0 && previewTag > scheduleTag);
});

test("ScheduleCompute editor Preview route button delegates to FWDispatchPreview", async () => {
  globalThis.V1_ROUTES = V1_ROUTES;
  require("../web/assets/dispatch_preview.js");
  require("../web/assets/schedule-compute.js");

  const origEval = globalThis.FWDispatchPreview.evaluateDispatch;
  const seen = [];
  globalThis.FWDispatchPreview = Object.assign({}, globalThis.FWDispatchPreview, {
    evaluateDispatch: async (ctx) => {
      seen.push(ctx);
      return {
        decision: {
          allowed: true,
          provider: "antigravity",
          model: "gemini-4-neon",
          effort: "medium",
          effective_risk: "low",
          reason: "default route"
        }
      };
    }
  });

  try {
    const controls = [];
    const divs = [];
    const ui = globalThis.ScheduleCompute.editor({
      createElement(tag) {
        const el = {
          tag,
          textContent: "",
          append() {},
          addEventListener(ev, fn) { this[ev] = fn; },
          reportValidity() { return !this.required || !!this.value; }
        };
        if (["select", "input", "button"].includes(tag)) controls.push(el);
        if (tag === "div") divs.push(el);
        return el;
      }
    });
    const [phase, stalls, _conflict, _risk, _blind, _author, _clear, previewBtn] = controls;
    phase.value = "build";
    stalls.value = "0";
    phase.change();
    await previewBtn.click();
    assert.equal(seen.length, 1);
    assert.equal(seen[0].phase, "build");
    const out = divs.find((d) => d.className === "mono");
    assert.ok(out && /antigravity · gemini-4-neon/.test(out.textContent), out?.textContent);
    assert.ok(ui.valid());

    // Invalid stall count displays cleanly in previewOut without an unhandled rejection.
    stalls.value = "-1";
    await previewBtn.click();
    assert.match(out.textContent, /^Preview failed:/);
    assert.equal(previewBtn.disabled, false);
  } finally {
    globalThis.FWDispatchPreview = Object.assign({}, globalThis.FWDispatchPreview, {
      evaluateDispatch: origEval
    });
  }
});

test("pinned Colab runtime without active lease renders Stop Colab and stops cleanly", async () => {
  const stopCalls = [];
  const win = loadColabControls(async (url, init) => {
    stopCalls.push({ url, method: init?.method || "GET", body: init?.body });
    return { ok: true, status: 200, json: async () => ({ status: "stopped" }) };
  });

  win.__fwColabRuntime = {
    status: "running",
    gpu_tier: "t4",
    fleet: {
      max_concurrent_runtimes: 2,
      runtimes: [
        { runtime_id: "t4-qwen4-abliterated", tier: "t4", status: "running", pinned: true, lease_id: null }
      ]
    }
  };
  const html = win.__fwRenderColabControlsHtml();
  assert.match(html, /data-colab-action="stop"/);
  assert.match(html, /Stop Colab/);

  await win.__fwColabStopAction();
  assert.equal(stopCalls[0].url, "/v1/colab/stop");
  assert.equal(stopCalls[0].method, "POST");
  assert.equal(stopCalls[0].body, undefined);
});

test("unknown Colab runtime status reconciles cleanly and never shows fake Running/Stop", () => {
  const win = loadColabControls();
  win.__fwColabRuntime = {
    status: "running",
    gpu_tier: "t4",
    fleet: {
      max_concurrent_runtimes: 1,
      runtimes: [
        { runtime_id: "t4-qwen4-abliterated", tier: "t4", status: "unknown", pinned: true, lease_id: null }
      ]
    }
  };
  const html = win.__fwRenderColabControlsHtml();
  assert.match(html, /Status unknown/);
  assert.doesNotMatch(html, /Running · T4/);
  assert.doesNotMatch(html, /data-colab-action="stop"/);
  assert.match(html, /data-colab-action="start"/);
});

test("mixed unknown + stopped Colab runtimes reconcile to unknown instead of stale Running", () => {
  const win = loadColabControls();
  win.__fwColabRuntime = {
    status: "running",
    gpu_tier: "t4",
    fleet: {
      max_concurrent_runtimes: 2,
      runtimes: [
        { runtime_id: "t4-qwen4-abliterated", tier: "t4", status: "unknown", pinned: true, lease_id: null },
        { runtime_id: "l4-worker", tier: "l4", status: "stopped", pinned: false, lease_id: null }
      ]
    }
  };
  const html = win.__fwRenderColabControlsHtml();
  assert.match(html, /Status unknown/);
  assert.doesNotMatch(html, /Running · T4/);
  assert.doesNotMatch(html, /data-colab-action="stop"/);
  assert.match(html, /data-colab-action="start"/);
});

test("misleading 'No index rebuild' copy is removed from RAG status UI", () => {
  assert.equal(INDEX_HTML.includes("No index rebuild"), false);
});

test("RUN_STATE_POLL_MS is gated on active runs/queues instead of constant idle polling", () => {
  const start = INDEX_HTML.indexOf("const RUN_STATE_POLL_MS = 400;");
  assert.ok(start > 0, "RUN_STATE_POLL_MS must exist");
  const end = INDEX_HTML.indexOf("</script>", start);
  const scriptSrc = INDEX_HTML.slice(start, end);

  assert.equal(scriptSrc.includes("fwVisibleInterval("), false, "no unconditional fwVisibleInterval");
  assert.match(scriptSrc, /function needsActivePoll\(\)/);
  assert.match(scriptSrc, /fw:orch-turn-started/);
  assert.match(scriptSrc, /fw:active-thread-changed/);
  assert.match(scriptSrc, /visibilitychange/);
});

test("#orchStream cards have content-visibility: auto and no streaming subtree childList observers", () => {
  const cssStart = INDEX_HTML.indexOf('<style id="fwWaveHPerfCss">');
  const cssEnd = INDEX_HTML.indexOf("</style>", cssStart);
  const perfCss = INDEX_HTML.slice(cssStart, cssEnd);
  assert.match(perfCss, /#orchStream > \.orch-entry[\s\S]*?content-visibility:\s*auto;/);
  assert.match(perfCss, /contain-intrinsic-size:\s*auto 120px;/);
  assert.match(perfCss, /#orchStream > \.orch-entry\[data-streaming="true"\][\s\S]*?content-visibility:\s*visible;/);
  assert.match(perfCss, /#orchStream > \.orch-entry\[data-streaming="1"\][\s\S]*?content-visibility:\s*visible;/);

  const scrollStart = INDEX_HTML.indexOf("function initScrollBottom()");
  const scrollEnd = INDEX_HTML.indexOf("</script>", scrollStart);
  const scrollSrc = INDEX_HTML.slice(scrollStart, scrollEnd);
  assert.match(scrollSrc, /observe\(el,\s*\{\s*childList:\s*true\s*\}\)/);
  assert.match(scrollSrc, /#fwMainConsoleLiveFeed/);
  assert.match(scrollSrc, /scrollLiveFeedObserver\.observe\(feed,\s*\{\s*childList:\s*true\s*\}\)/);
  assert.doesNotMatch(scrollSrc, /subtree:\s*true/);

  const toolbarStart = INDEX_HTML.indexOf("let liveFeedObserved = null;");
  assert.ok(toolbarStart > 0, "split reply toolbar observer must exist");
  const toolbarEnd = INDEX_HTML.indexOf("</script>", toolbarStart);
  const toolbarSrc = INDEX_HTML.slice(toolbarStart, toolbarEnd);
  assert.match(toolbarSrc, /childObserver\.observe\(stream,\s*\{\s*childList:\s*true\s*\}\)/);
  assert.match(
    toolbarSrc,
    /observe\(stream,\s*\{\s*attributes:\s*true,\s*subtree:\s*true,\s*attributeFilter:\s*\["data-streaming",\s*"hidden"\]\s*\}\)/
  );
  assert.doesNotMatch(toolbarSrc, /observe\(stream,\s*\{[^}]*childList:\s*true[^}]*subtree:\s*true/);
});
