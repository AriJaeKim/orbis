"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const INDEX_HTML = fs.readFileSync(path.join(__dirname, "..", "web", "index.html"), "utf8");
const CTRL_BEGIN = "/* fw-colab-controls:begin */";
const CTRL_END = "/* fw-colab-controls:end */";

function loadColabControls(fetchImpl) {
  const start = INDEX_HTML.indexOf(CTRL_BEGIN);
  const end = INDEX_HTML.indexOf(CTRL_END);
  assert.ok(start >= 0 && end > start, "fw-colab-controls block must exist in web/index.html");
  const snippet = INDEX_HTML.slice(start, end + CTRL_END.length);
  const windowObj = {
    setTimeout,
    clearTimeout,
  };
  const sandbox = {
    window: windowObj,
    fetch: fetchImpl,
    escapeHtml: (v) => String(v ?? ""),
    renderOverviewProviders: () => {},
    renderProviders: () => {},
    showToast: () => {},
  };
  vm.runInNewContext(snippet, sandbox);
  return windowObj;
}

test("colab status refresh clears stale fleet when response omits fleet", async () => {
  let call = 0;
  const responses = [
    {
      status: "running",
      gpu_tier: "t4",
      fleet: {
        max_concurrent_runtimes: 2,
        runtimes: [{ runtime_id: "t4-qwen4-abliterated", status: "running", pinned: true }],
      },
    },
    {
      status: "stopped",
      gpu_tier: "t4",
    },
  ];
  const win = loadColabControls(async () => ({
    ok: true,
    status: 200,
    json: async () => responses[call++],
  }));

  await win.__fwRefreshColabStatus(true);
  assert.equal(win.__fwColabRuntime.fleet.runtimes.length, 1);

  await win.__fwRefreshColabStatus(true);
  assert.equal(win.__fwColabRuntime.status, "stopped");
  assert.equal(win.__fwColabRuntime.fleet, undefined);
});

test("stop worker action resolves current worker at click time and ignores pinned/invalid", () => {
  const stopCalls = [];
  const win = loadColabControls(async () => ({ ok: true, status: 200, json: async () => ({}) }));
  win.__fwColabStopAction = (target) => {
    stopCalls.push(target);
    return Promise.resolve(true);
  };
  win.__fwColabRuntime = {
    status: "running",
    fleet: {
      max_concurrent_runtimes: 2,
      runtimes: [
        { runtime_id: "t4-qwen4-abliterated", status: "running", pinned: true, lease_id: "l0" },
        { runtime_id: "l4-worker", status: "running", pinned: false, lease_id: "l1" },
      ],
    },
  };

  let pinnedClick = null;
  let workerClick = null;
  const pinnedBtn = {
    disabled: false,
    getAttribute: (k) => (k === "data-colab-action" ? "worker" : "0"),
    addEventListener: (ev, fn) => {
      if (ev === "click") pinnedClick = fn;
    },
  };
  const workerBtn = {
    disabled: false,
    getAttribute: (k) => (k === "data-colab-action" ? "worker" : "1"),
    addEventListener: (ev, fn) => {
      if (ev === "click") workerClick = fn;
    },
  };
  const root = {
    querySelectorAll: (sel) => (sel === "[data-colab-action]" ? [pinnedBtn, workerBtn] : []),
  };

  win.__fwBindColabControls(root);
  pinnedClick({ stopPropagation: () => {} });
  assert.equal(pinnedBtn.disabled, false);
  assert.equal(stopCalls.length, 0);

  // Mutate fleet before click to ensure click-time lookup is used.
  win.__fwColabRuntime.fleet.runtimes[1] = {
    runtime_id: "l4-worker-new",
    status: "running",
    pinned: false,
    lease_id: "l2",
  };
  workerClick({ stopPropagation: () => {} });
  assert.equal(workerBtn.disabled, true);
  assert.deepEqual(JSON.parse(JSON.stringify(stopCalls)), [{ runtime_id: "l4-worker-new", lease_id: "l2" }]);
});
