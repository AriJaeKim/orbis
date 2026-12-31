const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const scriptPath = path.join(__dirname, "../web/assets/safety_guardrails_panel.js");
const source = fs.readFileSync(scriptPath, "utf8");
const panelMod = require(scriptPath);

const EXPECTED_KEYS = [
  "protected_path_overlay_and_diff_gate",
  "signed_junit_merge_receipts",
  "claude_ml_context_isolation",
  "commit_reveal_blind_review_receipts",
  "mutation_and_drift_canaries",
];

function createFakeDom() {
  const byId = new Map();
  function makeNode(tag) {
    const children = [];
    const attrs = new Map();
    const listeners = new Map();
    let text = "";
    let idVal = "";
    const node = {
      tagName: String(tag).toUpperCase(),
      dataset: {},
      className: "",
      disabled: false,
      parentElement: null,
      children,
      get id() { return idVal; },
      set id(v) {
        if (idVal && byId.get(idVal) === node) byId.delete(idVal);
        idVal = String(v || "");
        if (idVal) byId.set(idVal, node);
      },
      get nextSibling() {
        if (!node.parentElement) return null;
        const idx = node.parentElement.children.indexOf(node);
        return idx >= 0 && idx + 1 < node.parentElement.children.length
          ? node.parentElement.children[idx + 1]
          : null;
      },
      set textContent(v) { text = String(v ?? ""); children.length = 0; },
      get textContent() { return text + children.map(c => c.textContent).join("\n"); },
      append(...nodes) {
        for (const n of nodes) {
          if (n && typeof n === "object") n.parentElement = node;
          children.push(n);
        }
      },
      insertBefore(newNode, refNode) {
        if (newNode && typeof newNode === "object") newNode.parentElement = node;
        const idx = refNode ? children.indexOf(refNode) : -1;
        if (idx >= 0) children.splice(idx, 0, newNode);
        else children.push(newNode);
        return newNode;
      },
      setAttribute(k, v) { attrs.set(k, String(v)); },
      getAttribute(k) { return attrs.get(k) ?? null; },
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type).push(fn);
      },
      async dispatch(type, ev = {}) {
        const event = Object.assign({ preventDefault() {} }, ev);
        for (const fn of listeners.get(type) || []) await fn(event);
      },
      remove() {
        if (idVal && byId.get(idVal) === node) byId.delete(idVal);
      },
    };
    return node;
  }

  const safetyHost = makeNode("div");
  safetyHost.id = "fleetSafetyProSection";
  const rulesPanel = makeNode("div");
  rulesPanel.id = "proSafetyRulesPanel";
  safetyHost.append(rulesPanel);
  const body = makeNode("body");
  body.append(safetyHost);
  return {
    document: {
      body,
      createElement: makeNode,
      getElementById(id) { return byId.get(id) || null; },
    },
    safetyHost,
  };
}

function jsonRes(status, body) {
  return { ok: status >= 200 && status < 300, status, async json() { return body; } };
}

test("safety_guardrails_panel.js enforces strict DOM, size caps, and theme-only colors", () => {
  const lines = source.split(/\r?\n/);
  assert.ok(lines.length <= 500, `Expected <= 500 lines, got ${lines.length}`);
  const maxLen = Math.max(...lines.map(l => l.length));
  assert.ok(maxLen <= 200, `Expected max line length <= 200, got ${maxLen}`);
  assert.doesNotMatch(source, /innerHTML|outerHTML|insertAdjacentHTML/);
  assert.doesNotMatch(source, /#[0-9a-fA-F]{3,8}\b|rgba?\(/);
  assert.deepEqual(panelMod.GUARDRAIL_DEFS.map(d => d.key), EXPECTED_KEYS);
});

test("renders disabled read-only switches with blunt banner when daemon lacks safety_guardrails", async () => {
  const { document, safetyHost } = createFakeDom();
  const calls = [];
  const fetchFn = async (url, opts) => {
    calls.push({ url, opts });
    assert.equal(url, "/v1/toggles");
    assert.equal(opts.credentials, "same-origin");
    assert.equal(opts.redirect, "error");
    assert.equal(opts.cache, "no-store");
    return jsonRes(200, { toggles: { auto_clear: false } });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  assert.ok(api);
  const res = await api.hydrate();
  assert.equal(res.ok, true);
  assert.equal(res.supported, false);
  assert.equal(api.isSupported(), false);
  assert.equal(calls.length, 1);
  assert.match(safetyHost.textContent, /Anti-Sabotage Guardrails/);
  assert.equal(document.getElementById("fwSafetyGuardrailsTag").textContent, "Unsupported");
  assert.equal(
    document.getElementById("fwSafetyGuardrailsStatus").textContent,
    "Daemon does not support safety_guardrails toggles yet"
  );
  for (const key of EXPECTED_KEYS) {
    const sw = api.switches[key];
    assert.equal(sw.getAttribute("role"), "switch");
    assert.equal(sw.getAttribute("aria-describedby"), "fwGuardrailState_" + key);
    assert.equal(sw.getAttribute("aria-checked"), "false");
    assert.equal(sw.disabled, true);
    assert.equal(sw.getAttribute("aria-disabled"), "true");
    assert.equal(document.getElementById("fwGuardrailState_" + key).textContent, "Unknown");
  }
  await api.switches.signed_junit_merge_receipts.dispatch("click");
  const direct = await api.toggle("signed_junit_merge_receipts", false);
  assert.equal(direct.ok, false);
  assert.equal(direct.error, "unsupported");
  assert.equal(calls.length, 1);
});

test("toggling a switch sends exact POST /v1/toggles safety_guardrails payload and updates UI", async () => {
  const { document } = createFakeDom();
  const serverState = {
    protected_path_overlay_and_diff_gate: true,
    signed_junit_merge_receipts: true,
    claude_ml_context_isolation: true,
    commit_reveal_blind_review_receipts: false,
    mutation_and_drift_canaries: true,
  };
  const posts = [];
  const fetchFn = async (url, opts) => {
    assert.equal(url, "/v1/toggles");
    if (opts.method === "GET") {
      return jsonRes(200, { toggles: { safety_guardrails: Object.assign({}, serverState) } });
    }
    assert.equal(opts.method, "POST");
    const parsed = JSON.parse(opts.body);
    posts.push(parsed);
    Object.assign(serverState, parsed.safety_guardrails);
    return jsonRes(200, { ok: true, toggles: { safety_guardrails: Object.assign({}, serverState) } });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.hydrate();
  assert.equal(document.getElementById("fwSafetyGuardrailsTag").textContent, "4/5 ON");
  assert.equal(api.switches.commit_reveal_blind_review_receipts.getAttribute("aria-checked"), "false");

  await api.switches.signed_junit_merge_receipts.dispatch("click");
  assert.deepEqual(posts, [{ safety_guardrails: { signed_junit_merge_receipts: false } }]);
  assert.equal(api.switches.signed_junit_merge_receipts.getAttribute("aria-checked"), "false");
  assert.equal(document.getElementById("fwGuardrailState_signed_junit_merge_receipts").textContent, "OFF");
  assert.equal(document.getElementById("fwSafetyGuardrailsTag").textContent, "3/5 ON");
  const statusText = document.getElementById("fwSafetyGuardrailsStatus").textContent;
  assert.match(statusText, /Saved Runner-signed JUnit merge receipts = OFF/);
  assert.doesNotMatch(statusText, /signed_junit_merge_receipts/);
});

test("failed POST rolls back switch state and reports real error without fake success", async () => {
  const { document } = createFakeDom();
  let mode = "http_err";
  const fetchFn = async (_url, opts) => {
    if (opts.method === "GET") {
      return jsonRes(200, { toggles: { safety_guardrails: panelMod.defaultGuardrails() } });
    }
    if (mode === "http_err") return jsonRes(400, { error: { code: "invalid_request" } });
    if (mode === "network") throw new Error("connection refused");
    return jsonRes(200, { ok: true, toggles: { safety_guardrails: { claude_ml_context_isolation: true } } });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.hydrate();

  // 1. HTTP 400 rejection rolls back to ON.
  await api.switches.claude_ml_context_isolation.dispatch("click");
  assert.equal(api.switches.claude_ml_context_isolation.getAttribute("aria-checked"), "true");
  assert.equal(api.getState().claude_ml_context_isolation, true);
  assert.match(
    document.getElementById("fwSafetyGuardrailsStatus").textContent,
    /Save failed \(Claude ML-context isolation\):.*invalid_request.*Reverted/
  );
  assert.doesNotMatch(document.getElementById("fwSafetyGuardrailsStatus").textContent, /claude_ml_context_isolation/);
  assert.match(document.getElementById("fwSafetyGuardrailsStatus").className, /\bis-err\b/);

  // 2. Network error rolls back to ON.
  mode = "network";
  await api.switches.claude_ml_context_isolation.dispatch("click");
  assert.equal(api.switches.claude_ml_context_isolation.getAttribute("aria-checked"), "true");
  assert.match(document.getElementById("fwSafetyGuardrailsStatus").textContent, /connection refused.*Reverted/);

  // 3. Server echo mismatch rolls back to ON.
  mode = "echo_mismatch";
  await api.switches.claude_ml_context_isolation.dispatch("click");
  assert.equal(api.switches.claude_ml_context_isolation.getAttribute("aria-checked"), "true");
  assert.match(document.getElementById("fwSafetyGuardrailsStatus").textContent, /Save rejected/);
});

test("missing POST ack rolls back and partial echo preserves unrelated disabled switches", async () => {
  const { document } = createFakeDom();
  let postMode = "no_section";
  const initialState = Object.assign(panelMod.defaultGuardrails(), {
    commit_reveal_blind_review_receipts: false,
  });
  const fetchFn = async (_url, opts) => {
    if (opts.method === "GET") {
      return jsonRes(200, { toggles: { safety_guardrails: Object.assign({}, initialState) } });
    }
    if (postMode === "no_section") return jsonRes(200, { ok: true });
    if (postMode === "missing_key") {
      return jsonRes(200, { ok: true, toggles: { safety_guardrails: { mutation_and_drift_canaries: true } } });
    }
    return jsonRes(200, { ok: true, toggles: { safety_guardrails: { signed_junit_merge_receipts: false } } });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.hydrate();
  assert.equal(api.getState().commit_reveal_blind_review_receipts, false);

  // 1. Missing safety_guardrails object in POST response rolls back.
  const noSec = await api.toggle("signed_junit_merge_receipts", false);
  assert.equal(noSec.ok, false);
  assert.equal(noSec.error, "missing_echo");
  assert.equal(noSec.reverted, true);
  assert.equal(api.getState().signed_junit_merge_receipts, true);
  assert.match(document.getElementById("fwSafetyGuardrailsStatus").textContent, /Save unconfirmed.*Reverted/);

  // 2. Echo missing target key rolls back.
  postMode = "missing_key";
  const missKey = await api.toggle("signed_junit_merge_receipts", false);
  assert.equal(missKey.ok, false);
  assert.equal(missKey.error, "missing_echo");
  assert.equal(api.getState().signed_junit_merge_receipts, true);

  // 3. Partial echo confirms target key WITHOUT resetting unrelated disabled switch back to true.
  postMode = "partial_ack";
  const okRes = await api.toggle("signed_junit_merge_receipts", false);
  assert.equal(okRes.ok, true);
  assert.equal(api.getState().signed_junit_merge_receipts, false);
  assert.equal(api.getState().commit_reveal_blind_review_receipts, false);
  assert.equal(api.switches.commit_reveal_blind_review_receipts.getAttribute("aria-checked"), "false");
  assert.equal(document.getElementById("fwSafetyGuardrailsTag").textContent, "3/5 ON");
});

test("delayed GET refresh started before a POST never overwrites confirmed POST state", async () => {
  const { document } = createFakeDom();
  let getCount = 0;
  let releaseDelayedGet;
  let releaseDelayedFailGet;
  const fetchFn = async (_url, opts) => {
    if (opts.method === "GET") {
      getCount += 1;
      if (getCount === 1) {
        return jsonRes(200, { toggles: { safety_guardrails: panelMod.defaultGuardrails() } });
      }
      if (getCount === 2) {
        return new Promise((resolve) => {
          releaseDelayedGet = () => resolve(jsonRes(200, {
            toggles: { safety_guardrails: panelMod.defaultGuardrails() },
          }));
        });
      }
      return new Promise((resolve) => {
        releaseDelayedFailGet = () => resolve(jsonRes(503, { error: "stale_failure" }));
      });
    }
    const body = JSON.parse(opts.body);
    return jsonRes(200, { ok: true, toggles: { safety_guardrails: body.safety_guardrails } });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.hydrate();

  // Start delayed GET #2 before POST.
  const staleGetPromise = api.hydrate();
  // User toggles switch OFF and POST confirms before GET #2 completes.
  const postRes = await api.toggle("signed_junit_merge_receipts", false);
  assert.equal(postRes.ok, true);
  assert.equal(api.getState().signed_junit_merge_receipts, false);

  // Now delayed GET #2 resolves with old ON state; must be ignored as stale.
  releaseDelayedGet();
  const staleRes = await staleGetPromise;
  assert.equal(staleRes.stale, true);
  assert.equal(api.getState().signed_junit_merge_receipts, false);
  assert.equal(api.switches.signed_junit_merge_receipts.getAttribute("aria-checked"), "false");
  assert.equal(document.getElementById("fwSafetyGuardrailsTag").textContent, "4/5 ON");

  // Also verify a stale failed GET started before another POST does not clobber confirmed state.
  const staleFailPromise = api.hydrate();
  const post2 = await api.toggle("claude_ml_context_isolation", false);
  assert.equal(post2.ok, true);
  releaseDelayedFailGet();
  const staleFailRes = await staleFailPromise;
  assert.equal(staleFailRes.stale, true);
  assert.equal(api.isHydrated(), true);
  assert.equal(api.isSupported(), true);
  assert.equal(api.getState().claude_ml_context_isolation, false);
  assert.equal(api.getState().signed_junit_merge_receipts, false);
});

test("failed GET /v1/toggles keeps switches unchecked, disabled, and Unknown with Unavailable (?)", async () => {
  const { document } = createFakeDom();
  const fetchFn = async () => jsonRes(503, { error: "endpoint_unavailable" });

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  const res = await api.hydrate();
  assert.equal(res.ok, false);
  assert.equal(api.isHydrated(), false);
  assert.equal(document.getElementById("fwSafetyGuardrailsTag").textContent, "Unavailable (?)");
  assert.match(document.getElementById("fwSafetyGuardrailsStatus").textContent, /Load failed: endpoint_unavailable/);
  for (const key of EXPECTED_KEYS) {
    assert.equal(api.getState()[key], null);
    assert.equal(api.switches[key].disabled, true);
    assert.equal(api.switches[key].getAttribute("aria-checked"), "false");
    assert.equal(api.switches[key].dataset.guardrailState, "unknown");
    assert.equal(document.getElementById("fwGuardrailState_" + key).textContent, "Unknown");
  }
});

test("partial GET payload shows explicit Unknown per missing row and counts only confirmed ON/OFF values", async () => {
  const { document } = createFakeDom();
  let payload = { protected_path_overlay_and_diff_gate: false };
  let postCount = 0;
  const fetchFn = async (_url, opts) => {
    if (opts.method === "POST") {
      postCount += 1;
      return jsonRes(200, { ok: true, toggles: { safety_guardrails: payload } });
    }
    return jsonRes(200, { toggles: { safety_guardrails: payload } });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.hydrate();
  assert.equal(document.getElementById("fwSafetyGuardrailsTag").textContent, "0/1 ON (4 Unknown)");
  assert.equal(api.getState().protected_path_overlay_and_diff_gate, false);
  assert.equal(api.switches.protected_path_overlay_and_diff_gate.disabled, false);
  assert.equal(api.switches.protected_path_overlay_and_diff_gate.getAttribute("aria-checked"), "false");
  assert.equal(document.getElementById("fwGuardrailState_protected_path_overlay_and_diff_gate").textContent, "OFF");
  for (const key of EXPECTED_KEYS.slice(1)) {
    assert.equal(api.getState()[key], null);
    assert.equal(api.switches[key].disabled, true);
    assert.equal(api.switches[key].getAttribute("aria-checked"), "false");
    assert.equal(document.getElementById("fwGuardrailState_" + key).textContent, "Unknown");
  }
  const unknownToggle = await api.toggle("signed_junit_merge_receipts", true);
  assert.equal(unknownToggle.ok, false);
  assert.equal(unknownToggle.error, "unknown_state");
  assert.equal(postCount, 0);

  // One confirmed ON + four missing must report 1/1 ON (4 Unknown), never 5/5 ON.
  payload = { signed_junit_merge_receipts: true };
  await api.hydrate();
  assert.equal(document.getElementById("fwSafetyGuardrailsTag").textContent, "1/1 ON (4 Unknown)");
  assert.equal(document.getElementById("fwGuardrailState_signed_junit_merge_receipts").textContent, "ON");

  // All five missing must report Unknown (0/5 confirmed).
  payload = {};
  await api.hydrate();
  assert.equal(document.getElementById("fwSafetyGuardrailsTag").textContent, "Unknown (0/5 confirmed)");
});
