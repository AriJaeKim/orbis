const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const scriptPath = path.join(__dirname, "../web/assets/safety_hooks_panel.js");
const source = fs.readFileSync(scriptPath, "utf8");
const panelMod = require(scriptPath);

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
      style: "",
      className: "",
      value: "",
      children,
      get id() { return idVal; },
      set id(v) {
        if (idVal && byId.get(idVal) === node) byId.delete(idVal);
        idVal = String(v || "");
        if (idVal) byId.set(idVal, node);
      },
      set textContent(v) { text = String(v ?? ""); children.length = 0; },
      get textContent() { return text + children.map(c => c.textContent).join("\n"); },
      append(...nodes) { for (const n of nodes) children.push(n); },
      replaceChildren(...nodes) { text = ""; children.length = 0; for (const n of nodes) children.push(n); },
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
      findAll(pred) {
        const out = [];
        if (pred(node)) out.push(node);
        for (const c of children) out.push(...c.findAll(pred));
        return out;
      },
    };
    return node;
  }
  const safetyHost = makeNode("div");
  safetyHost.id = "fleetSafetyProSection";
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

test("safety_hooks_panel.js enforces strict DOM (zero innerHTML), <= 500 lines, and <= 200 char lines", () => {
  const lines = source.split(/\r?\n/);
  assert.ok(lines.length <= 500, `Expected <= 500 lines, got ${lines.length}`);
  const maxLen = Math.max(...lines.map(l => l.length));
  assert.ok(maxLen <= 200, `Expected max line length <= 200, got ${maxLen}`);
  assert.doesNotMatch(source, /innerHTML|outerHTML|insertAdjacentHTML/);
});

test("mounts into Safety tab, sends live /v1/* requests with safe fetch options, and renders all tabs", async () => {
  const { document, safetyHost } = createFakeDom();
  const calls = [];
  const fetchFn = async (url, opts) => {
    calls.push({ url, opts });
    assert.equal(opts.credentials, "same-origin");
    assert.equal(opts.redirect, "error");
    assert.equal(opts.cache, "no-store");
    if (url === "/v1/hook-timers") {
      return jsonRes(200, { hook_timers: [{ id: "ht-1", name: "Nightly Lint", command: "cargo", status: "active", cadence: { kind: "interval", interval_secs: 300 } }] });
    }
    if (url === "/v1/custom-scripts") {
      return jsonRes(200, { allowed_dirs: ["/scripts"], scripts: [{ id: "sc-1", name: "Audit", path: "/scripts/audit.py", invocation: "python", permissions: { enabled: true } }] });
    }
    if (url === "/v1/memory-files") {
      return jsonRes(200, { memory_files: [{ slot_key: "global__shared", bytes: 42, sha256: "abc123" }] });
    }
    if (url === "/v1/file-policy/session") {
      return jsonRes(200, { bearer: "fp-tok-1" });
    }
    if (url === "/v1/file-policy") {
      assert.equal(opts.headers && opts.headers.Authorization, "Bearer fp-tok-1");
      return jsonRes(200, { mode: "exclusions", allowed_roots: [], blocked_paths: ["vault"], blocked_globs: ["*.env"], project_exclusions: [] });
    }
    if (url === "/v1/feature-requests") {
      return jsonRes(200, { items: [{ id: "fr_1", project_id: "orbis", prompt: "Add wave 3B", priority: "high", status: "queued" }] });
    }
    if (url === "/v1/toggles") {
      return jsonRes(200, {
        ok: true,
        toggles: {
          safety_guardrails: {
            protected_path_overlay_and_diff_gate: true,
            signed_junit_merge_receipts: true,
            claude_ml_context_isolation: true,
            commit_reveal_blind_review_receipts: true,
            mutation_and_drift_canaries: true,
          },
          auto_dispatch_feature_requests: true,
          oss_reuse_check: true,
        },
      });
    }
    return jsonRes(404, { error: "not_found" });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  assert.ok(api);
  await api.refreshAll();

  const urls = calls.map(c => c.url).sort();
  assert.deepEqual(urls, [
    "/v1/custom-scripts",
    "/v1/feature-requests",
    "/v1/file-policy",
    "/v1/file-policy/session",
    "/v1/hook-timers",
    "/v1/memory-files",
    "/v1/toggles",
  ]);
  assert.match(safetyHost.textContent, /Nightly Lint/);
  assert.match(safetyHost.textContent, /1 items/);

  api.selectTab("scripts");
  assert.match(safetyHost.textContent, /Audit/);

  api.selectTab("memory");
  assert.match(safetyHost.textContent, /global__shared/);

  api.selectTab("policy");
  assert.match(safetyHost.textContent, /mode: exclusions/);

  api.selectTab("requests");
  assert.match(safetyHost.textContent, /Add wave 3B/);

  api.selectTab("toggles");
  assert.match(safetyHost.textContent, /7\/7 ON/);
  assert.match(safetyHost.textContent, /Protected-path overlay & AST diff gate/);
});

test("script Run status reports processes left after cleanup and never hides an unverified exit", async () => {
  const { document, safetyHost } = createFakeDom();
  let runResponse = () => jsonRes(200, {});
  const fetchFn = async (url) => {
    if (url === "/v1/custom-scripts") {
      return jsonRes(200, { scripts: [{ id: "sc-1", name: "Audit", permissions: { enabled: true } }] });
    }
    if (url === "/v1/custom-scripts/sc-1/run") return runResponse();
    return jsonRes(200, {});
  };
  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.refreshAll();
  api.selectTab("scripts");
  const run = async (next) => {
    runResponse = () => jsonRes(200, { result: next });
    await safetyHost.findAll(n => n.textContent === "Run")[0].dispatch("click");
    return safetyHost.textContent;
  };
  const clean = await run({ success: true, survivors: { status: "none" } });
  assert.match(clean, /sc-1 ran successfully(\n|$)/);
  assert.match(await run({ success: false, timed_out: true, survivors: { status: "some", count: 2 } }),
    /sc-1 failed: timed out; processes still running after kill: 2/);
  assert.match(await run({ success: true, survivors: { status: "unknown" } }),
    /sc-1 ran successfully; process exit could not be verified/);
  assert.match(await run({ success: true }),
    /sc-1 ran successfully; process exit could not be verified/);
  assert.match(await run({ success: true, survivors: { status: "unexpected" } }),
    /sc-1 ran successfully; process exit could not be verified/);
  assert.match(await run({ success: false, timed_out: true, survivors: { status: "some" } }),
    /sc-1 failed: timed out; process exit could not be verified/);
  assert.match(await run({ success: false, timed_out: true, survivors: { status: "some", count: "2" } }),
    /sc-1 failed: timed out; process exit could not be verified/);
  assert.match(await run({ success: false, timed_out: true, survivors: { status: "some", count: Number.NaN } }),
    /sc-1 failed: timed out; process exit could not be verified/);
  assert.match(await run({ success: false, timed_out: true, survivors: { status: "some", count: 0 } }),
    /sc-1 failed: timed out; process exit could not be verified/);
  assert.match(await run({ success: false, timed_out: true, survivors: { status: "some", count: -1 } }),
    /sc-1 failed: timed out; process exit could not be verified/);
  assert.match(await run({ success: false, timed_out: true, survivors: { status: "some", count: 1.5 } }),
    /sc-1 failed: timed out; process exit could not be verified/);

  runResponse = () => jsonRes(500, { error: { code: "script_execution_failed" } });
  await safetyHost.findAll(n => n.textContent === "Run")[0].dispatch("click");
  assert.match(safetyHost.textContent, /sc-1 failed: script_execution_failed(\n|$)/);
});

test("create/edit/delete forms submit expected POST/PATCH/PUT/DELETE payloads", async () => {
  const { document } = createFakeDom();
  const mutations = [];
  const fetchFn = async (url, opts) => {
    const parsed = opts.body ? JSON.parse(opts.body) : undefined;
    if (opts.method !== "GET") mutations.push({ method: opts.method, url, body: parsed });
    if (url === "/v1/hook-timers" && opts.method === "POST") return jsonRes(201, { hook_timer: { id: "ht-new" } });
    if (url === "/v1/hook-timers") return jsonRes(200, { hook_timers: [] });
    if (url === "/v1/custom-scripts" && opts.method === "POST") return jsonRes(201, { script: { id: "sc-new" } });
    if (url === "/v1/custom-scripts") return jsonRes(200, { scripts: [] });
    if (url === "/v1/memory-files/global__shared" && opts.method === "PUT") return jsonRes(200, { ok: true, memory_file: { slot_key: "global__shared", content: parsed.content, sha256: "newsha" } });
    if (url === "/v1/memory-files") return jsonRes(200, { memory_files: [] });
    if (url === "/v1/file-policy/session") return jsonRes(200, { bearer: "fp-tok-1" });
    if (url === "/v1/file-policy" && opts.method === "POST") {
      assert.equal(opts.headers && opts.headers.Authorization, "Bearer fp-tok-1");
      return jsonRes(200, parsed);
    }
    if (url === "/v1/file-policy/check" && opts.method === "POST") {
      assert.equal(opts.headers && opts.headers.Authorization, "Bearer fp-tok-1");
      return jsonRes(200, { mode: "exclusions", allowed: false, reason: "blocked_glob" });
    }
    if (url === "/v1/file-policy") {
      assert.equal(opts.headers && opts.headers.Authorization, "Bearer fp-tok-1");
      return jsonRes(200, { mode: "exclusions", allowed_roots: [], blocked_paths: [], blocked_globs: ["*.env"], project_exclusions: [] });
    }
    if (url === "/v1/feature-requests" && opts.method === "POST") return jsonRes(201, { item: { id: "fr_new" } });
    if (url === "/v1/feature-requests") return jsonRes(200, { items: [] });
    return jsonRes(404, { error: "not_found" });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.refreshAll();

  // 1. Create hook timer
  const hookForm = api.panel.findAll(n => n.dataset.shForm === "hookCreate")[0];
  api.panel.findAll(n => n.dataset.shField === "hookName")[0].value = "Check";
  api.panel.findAll(n => n.dataset.shField === "hookCommand")[0].value = "python";
  api.panel.findAll(n => n.dataset.shField === "hookArgs")[0].value = "-V";
  api.panel.findAll(n => n.dataset.shField === "hookKind")[0].value = "interval";
  api.panel.findAll(n => n.dataset.shField === "hookCadence")[0].value = "120";
  await hookForm.dispatch("submit");

  // 2. Register custom script
  api.selectTab("scripts");
  const scriptForm = api.panel.findAll(n => n.dataset.shForm === "scriptCreate")[0];
  api.panel.findAll(n => n.dataset.shField === "scriptName")[0].value = "Build";
  api.panel.findAll(n => n.dataset.shField === "scriptPath")[0].value = "/scripts/build.py";
  api.panel.findAll(n => n.dataset.shField === "scriptInvocation")[0].value = "python";
  await scriptForm.dispatch("submit");

  // 3. Save memory file slot and verify saved content immediately renders in editor
  api.selectTab("memory");
  const memForm = api.panel.findAll(n => n.dataset.shForm === "memorySave")[0];
  api.panel.findAll(n => n.dataset.shField === "memorySlot")[0].value = "global__shared";
  api.panel.findAll(n => n.dataset.shField === "memoryContent")[0].value = "# Shared memory";
  await memForm.dispatch("submit");
  assert.equal(api.panel.findAll(n => n.dataset.shField === "memoryContent")[0].value, "# Shared memory");

  // 4. Save file policy & check path
  api.selectTab("policy");
  const polForm = api.panel.findAll(n => n.dataset.shForm === "policySave")[0];
  api.panel.findAll(n => n.dataset.shField === "policyMode")[0].value = "exclusions";
  api.panel.findAll(n => n.dataset.shField === "policyBlockedGlobs")[0].value = "*.env\n*.key";
  await polForm.dispatch("submit");
  const checkForm = api.panel.findAll(n => n.dataset.shForm === "policyCheck")[0];
  api.panel.findAll(n => n.dataset.shField === "policyCheckPath")[0].value = "/repo/secret.env";
  await checkForm.dispatch("submit");
  assert.match(api.panel.textContent, /DENIED \(blocked_glob\)/);

  // 5. Add feature request
  api.selectTab("requests");
  const frForm = api.panel.findAll(n => n.dataset.shForm === "frCreate")[0];
  api.panel.findAll(n => n.dataset.shField === "frProject")[0].value = "orbis";
  api.panel.findAll(n => n.dataset.shField === "frPrompt")[0].value = "Ship wave 3B";
  api.panel.findAll(n => n.dataset.shField === "frPriority")[0].value = "high";
  await frForm.dispatch("submit");

  assert.deepEqual(
    mutations.map(m => `${m.method} ${m.url}`),
    [
      "POST /v1/hook-timers",
      "POST /v1/custom-scripts",
      "PUT /v1/memory-files/global__shared",
      "POST /v1/file-policy",
      "POST /v1/file-policy/check",
      "POST /v1/feature-requests",
    ],
  );
  assert.deepEqual(mutations[0].body.cadence, { kind: "interval", interval_secs: 120 });
  assert.deepEqual(mutations[3].body.blocked_globs, ["*.env", "*.key"]);
});

test("error and unavailable states show ? / unavailable and never report unknown as 0", async () => {
  const { document } = createFakeDom();
  const fetchFn = async (url) => {
    if (url === "/v1/hook-timers") return jsonRes(503, { error: "endpoint_unavailable" });
    if (url === "/v1/custom-scripts") throw new Error("connection refused");
    if (url === "/v1/memory-files") return jsonRes(200, { unexpected: true });
    if (url === "/v1/file-policy") return jsonRes(503, { error: "file_policy_unavailable" });
    return jsonRes(503, { error: "feature_requests_unavailable" });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.refreshAll();

  for (const key of ["hooks", "scripts", "memory", "policy", "requests", "toggles"]) {
    api.selectTab(key);
    const text = api.panel.textContent;
    assert.match(text, /Unavailable \(\?\)/);
    assert.doesNotMatch(text, /0 items|No hook timers|No custom scripts|No memory files|No feature requests|0\/7 ON/);
  }
});

test("file-policy bearer handshake retries once on 401 session expiry", async () => {
  const { document } = createFakeDom();
  let sessionCount = 0;
  let postAttempts = 0;
  const authHeaders = [];
  const fetchFn = async (url, opts) => {
    if (url === "/v1/file-policy/session") {
      sessionCount += 1;
      return jsonRes(200, { bearer: "tok-" + sessionCount });
    }
    if (url === "/v1/file-policy" && opts.method === "GET") {
      authHeaders.push({ method: "GET", url, auth: opts.headers && opts.headers.Authorization });
      return jsonRes(200, { mode: "specific", allowed_roots: ["/ok"], blocked_paths: [], blocked_globs: [], project_exclusions: [] });
    }
    if (url === "/v1/file-policy" && opts.method === "POST") {
      postAttempts += 1;
      authHeaders.push({ method: "POST", url, auth: opts.headers && opts.headers.Authorization });
      if (postAttempts === 1) return jsonRes(401, { error: "session_expired" });
      return jsonRes(200, JSON.parse(opts.body));
    }
    if (url === "/v1/file-policy/check" && opts.method === "POST") {
      authHeaders.push({ method: "POST", url, auth: opts.headers && opts.headers.Authorization });
      return jsonRes(200, { mode: "specific", allowed: true, reason: "allowed_root" });
    }
    if (url === "/v1/hook-timers") return jsonRes(200, { hook_timers: [] });
    if (url === "/v1/custom-scripts") return jsonRes(200, { scripts: [] });
    if (url === "/v1/memory-files") return jsonRes(200, { memory_files: [] });
    if (url === "/v1/feature-requests") return jsonRes(200, { items: [] });
    return jsonRes(404, { error: "not_found" });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.refreshAll();
  api.selectTab("policy");

  const polForm = api.panel.findAll(n => n.dataset.shForm === "policySave")[0];
  await polForm.dispatch("submit");

  const checkForm = api.panel.findAll(n => n.dataset.shForm === "policyCheck")[0];
  api.panel.findAll(n => n.dataset.shField === "policyCheckPath")[0].value = "/ok/file.txt";
  await checkForm.dispatch("submit");

  assert.equal(sessionCount, 2);
  assert.equal(postAttempts, 2);
  assert.deepEqual(authHeaders, [
    { method: "GET", url: "/v1/file-policy", auth: "Bearer tok-1" },
    { method: "POST", url: "/v1/file-policy", auth: "Bearer tok-1" },
    { method: "POST", url: "/v1/file-policy", auth: "Bearer tok-2" },
    { method: "GET", url: "/v1/file-policy", auth: "Bearer tok-2" },
    { method: "POST", url: "/v1/file-policy/check", auth: "Bearer tok-2" },
  ]);
  assert.match(api.panel.textContent, /ALLOWED \(allowed_root\)/);
});

test("failed mutate shows error banner in place without wiping user-entered form inputs", async () => {
  const { document } = createFakeDom();
  const fetchFn = async (url, opts) => {
    if (url === "/v1/hook-timers" && opts.method === "POST") return jsonRes(400, { error: "invalid_cadence" });
    if (url === "/v1/hook-timers") return jsonRes(200, { hook_timers: [] });
    if (url === "/v1/custom-scripts") return jsonRes(200, { scripts: [] });
    if (url === "/v1/memory-files") return jsonRes(200, { memory_files: [] });
    if (url === "/v1/file-policy/session") return jsonRes(200, { bearer: "tok-1" });
    if (url === "/v1/file-policy") return jsonRes(200, { mode: "specific", allowed_roots: [], blocked_paths: [], blocked_globs: [], project_exclusions: [] });
    if (url === "/v1/feature-requests") return jsonRes(200, { items: [] });
    return jsonRes(404, { error: "not_found" });
  };

  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.refreshAll();

  const hookForm = api.panel.findAll(n => n.dataset.shForm === "hookCreate")[0];
  const nameIn = api.panel.findAll(n => n.dataset.shField === "hookName")[0];
  const cmdIn = api.panel.findAll(n => n.dataset.shField === "hookCommand")[0];
  nameIn.value = "My Draft Timer";
  cmdIn.value = "cargo";
  await hookForm.dispatch("submit");

  assert.match(document.getElementById("fwShStatus").textContent, /Create timer failed: invalid_cadence/);
  assert.equal(api.panel.findAll(n => n.dataset.shField === "hookName")[0], nameIn);
  assert.equal(nameIn.value, "My Draft Timer");
  assert.equal(cmdIn.value, "cargo");
});

test("hook_timers_disabled renders actionable config guidance while endpoint_unavailable stays unavailable", async () => {
  const { document } = createFakeDom();
  const fetchFn = async (url) => {
    if (url === "/v1/hook-timers") return jsonRes(503, { error: { code: "hook_timers_disabled" } });
    if (url === "/v1/custom-scripts") return jsonRes(200, { scripts: [] });
    if (url === "/v1/memory-files") return jsonRes(200, { memory_files: [] });
    if (url === "/v1/file-policy/session") return jsonRes(200, { bearer: "tok-1" });
    if (url === "/v1/file-policy") return jsonRes(200, { mode: "specific", allowed_roots: [], blocked_paths: [], blocked_globs: [] });
    return jsonRes(200, { items: [] });
  };
  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.refreshAll();
  const bodyText = document.getElementById("fwShBody").textContent;
  assert.match(bodyText, /Hook timers disabled/);
  assert.match(bodyText, /daemon_hook_timers\.enabled/i);
  assert.doesNotMatch(bodyText, /endpoint_unavailable/);
});

test("script and hook timer writes use the connected private bearer", async (t) => {
  const page = require("./support/web_page.cjs").bundle("dashboard.js");
  const start = page.indexOf('let harnessBearer = "";');
  const sent = [];
  const sandbox = { URL, Headers, location: { origin: "https://localhost" }, fetch: async (url, opts) => {
    sent.push([opts.method, url, opts.headers.get("Authorization")]);
    return jsonRes(200, {});
  } };
  sandbox.window = sandbox;
  require("node:vm").runInNewContext(page.slice(start, page.indexOf("window.sendProjectPrompt =", start)) + 'harnessBearer = "synthetic";', sandbox);
  globalThis.fwPrivateFetch = sandbox.fwPrivateFetch;
  t.after(() => delete globalThis.fwPrivateFetch);

  const plain = [];
  const { document, safetyHost } = createFakeDom();
  const api = panelMod.mount({ document, autoLoad: false, fetch: async (url, opts) => {
    plain.push([opts.method, url]);
    if (url === "/v1/hook-timers") return jsonRes(200, { hook_timers: [{ id: "ht-1", name: "Lint", status: "active" }] });
    if (url === "/v1/custom-scripts") return jsonRes(200, { scripts: [{ id: "sc-1", name: "Audit", permissions: { enabled: true } }] });
    return jsonRes(200, {});
  } });
  await api.refreshAll();
  for (const tab of ["hooks", "scripts"]) {
    api.selectTab(tab);
    await safetyHost.findAll(n => n.textContent === "Run")[0].dispatch("click");
  }
  const hooks = require("../web/assets/hooks_loops_controller.js").createController({ fetch: async (url, opts) => {
    assert.equal(opts.method, "GET", "write bypassed the bearer");
    return jsonRes(200, { hook_timers: [{ id: "ht-1", name: "Lint", status: "active" }] });
  } });
  assert.equal((await hooks.listCustomHooks()).ok, true);
  await hooks.createCustomHook({ name: "Guard", command: "python", args: [], cadence: "5m", timeout_ms: 5000 });
  await hooks.updateCustomHook("ht-1", { active: false });
  await hooks.runCustomHook("ht-1");
  await hooks.deleteCustomHook("ht-1");

  assert.deepEqual(sent, [
    ["POST", "/v1/hook-timers/ht-1/run", "Bearer synthetic"],
    ["POST", "/v1/custom-scripts/sc-1/run", "Bearer synthetic"],
    ["POST", "/v1/hook-timers", "Bearer synthetic"],
    ["PATCH", "/v1/hook-timers/ht-1", "Bearer synthetic"],
    ["POST", "/v1/hook-timers/ht-1/run", "Bearer synthetic"],
    ["DELETE", "/v1/hook-timers/ht-1", "Bearer synthetic"],
  ]);
  assert.ok(plain.length && plain.every(([method]) => method === "GET"));
  for (const url of ["/v1/custom-scripts/sc-1/other", "/v1/hook-timers-extra"]) {
    assert.throws(() => sandbox.fwPrivateFetch(url), /Unexpected private API route/);
  }
});

test("Safety Toggles panel & Settings Safety & Hooks unify canonically over /v1/toggles with rollback on failure", async (t) => {
  delete globalThis.__fwSafetyTogglesHub;
  t.after(() => delete globalThis.__fwSafetyTogglesHub);
  const vm = require("node:vm");
  const dash = require("./support/web_page.cjs").bundle("dashboard.js");
  const slice = (a, b) => {
    const i = dash.indexOf(a), j = dash.indexOf(b, i);
    assert.ok(i >= 0 && j > i, `Missing slice ${a} .. ${b}`);
    return dash.slice(i, j);
  };

  const daemonToggles = {
    safety_guardrails: {
      protected_path_overlay_and_diff_gate: true,
      signed_junit_merge_receipts: true,
      claude_ml_context_isolation: true,
      commit_reveal_blind_review_receipts: true,
      mutation_and_drift_canaries: true,
    },
    auto_dispatch_feature_requests: true,
    oss_reuse_check: false,
  };
  let failNextPost = false;
  let badEchoNextPost = false;
  const posts = [];
  const fetchFn = async (url, opts = {}) => {
    const method = opts.method || "GET";
    if (url === "/v1/toggles" && method === "GET") {
      return jsonRes(200, { ok: true, toggles: JSON.parse(JSON.stringify(daemonToggles)) });
    }
    if (url === "/v1/toggles" && method === "POST") {
      const patch = JSON.parse(opts.body);
      posts.push(patch);
      if (failNextPost) {
        failNextPost = false;
        return jsonRes(500, { ok: false, error: "disk_write_failed" });
      }
      if (badEchoNextPost) {
        badEchoNextPost = false;
        return jsonRes(200, { ok: true, toggles: JSON.parse(JSON.stringify(daemonToggles)) });
      }
      if (patch.safety_guardrails) Object.assign(daemonToggles.safety_guardrails, patch.safety_guardrails);
      if (typeof patch.auto_dispatch_feature_requests === "boolean") daemonToggles.auto_dispatch_feature_requests = patch.auto_dispatch_feature_requests;
      if (typeof patch.oss_reuse_check === "boolean") daemonToggles.oss_reuse_check = patch.oss_reuse_check;
      return jsonRes(200, { ok: true, toggles: JSON.parse(JSON.stringify(daemonToggles)) });
    }
    if (url === "/v1/hook-timers") return jsonRes(200, { hook_timers: [] });
    if (url === "/v1/custom-scripts") return jsonRes(200, { scripts: [] });
    if (url === "/v1/memory-files") return jsonRes(200, { memory_files: [] });
    if (url === "/v1/file-policy/session") return jsonRes(200, { bearer: "tok-1" });
    if (url === "/v1/file-policy") return jsonRes(200, { mode: "exclusions", allowed_roots: [], blocked_paths: [], blocked_globs: [] });
    if (url === "/v1/feature-requests") return jsonRes(200, { items: [] });
    return jsonRes(404, { error: "not_found" });
  };

  const { document } = createFakeDom();
  const api = panelMod.mount({ document, fetch: fetchFn, autoLoad: false });
  await api.refreshAll();
  api.selectTab("toggles");
  assert.equal(document.getElementById("fwShCountTag").textContent, "6/7 ON");

  const els = {
    uthHooksToggle: { attrs: {}, setAttribute(k, v) { this.attrs[k] = v; } },
    uthHooksBadge: { textContent: "", className: "" },
    uthHooksSummaryTag: { textContent: "", className: "" },
    uthGranularHooksTag: { textContent: "", className: "" },
    uthSafetyFootNote: { textContent: "" },
  };
  const toasts = [];
  const ctx = vm.createContext({
    globalThis,
    window: { V1_ROUTES: { getToggles: "/v1/toggles" } },
    fetch: fetchFn,
    $: (id) => els[id] || null,
    state: { hooksEnabled: true, proEnv: null },
    savePass3State() {},
    saveProEnv() {},
    showToast(m) { toasts.push(m); },
    renderProEnvSettings() {
      const cnt = ctx.countActiveProHooks(ctx.state.proEnv.hooks);
      els.uthGranularHooksTag.textContent = ctx.state.hooksEnabled && cnt > 0 ? `${cnt}/5 guardrails ON` : "Guardrails OFF";
    },
  });
  vm.runInContext(
    slice("  const PRO_HOOK_DEFS =", "  function normalizeAgentCount") +
    slice("  let _lastActiveHooksSnapshot =", "  function countActiveComputeFleet"),
    ctx,
  );
  ctx.state.proEnv = ctx.createDefaultProEnv();
  ctx.ensureSafetyTogglesHub().subscribe((snap, src) => {
    if (src !== "dashboard_save" && snap?.safety_guardrails) ctx.applyCanonicalSafetyGuardrails(snap.safety_guardrails);
  });

  // Panel -> Settings unification: flipping a guardrail in Safety panel updates Settings state immediately
  const r1 = await api.toggleSetting("signed_junit_merge_receipts", false);
  assert.equal(r1.ok, true);
  assert.deepEqual(posts.at(-1), { safety_guardrails: { signed_junit_merge_receipts: false } });
  assert.equal(ctx.state.proEnv.hooks.signed_junit_merge_receipts, false);
  assert.equal(els.uthHooksBadge.textContent, "4/5 guardrails ON");
  assert.equal(document.getElementById("fwShCountTag").textContent, "5/7 ON");

  // Root toggle persistence in Safety panel
  const rRoot = await api.toggleSetting("oss_reuse_check", true);
  assert.equal(rRoot.ok, true);
  assert.deepEqual(posts.at(-1), { oss_reuse_check: true });
  assert.equal(document.getElementById("fwShCountTag").textContent, "6/7 ON");

  // Settings -> Panel unification: master switch OFF disables all 5 guardrails on daemon & updates panel
  const rMasterOff = await ctx.setHooksEnabled(false);
  assert.equal(rMasterOff.ok, true);
  assert.equal(ctx.state.hooksEnabled, false);
  assert.equal(els.uthHooksToggle.attrs["aria-checked"], "false");
  assert.equal(els.uthHooksBadge.textContent, "Guardrails OFF");
  assert.equal(api.getState().toggles.data.protected_path_overlay_and_diff_gate, false);
  assert.equal(document.getElementById("fwShCountTag").textContent, "2/7 ON");

  // Master switch ON restores last active 4/5 guardrails snapshot
  const rMasterOn = await ctx.setHooksEnabled(true);
  assert.equal(rMasterOn.ok, true);
  assert.equal(ctx.state.proEnv.hooks.protected_path_overlay_and_diff_gate, true);
  assert.equal(ctx.state.proEnv.hooks.signed_junit_merge_receipts, false);
  assert.equal(els.uthHooksBadge.textContent, "4/5 guardrails ON");
  assert.equal(document.getElementById("fwShCountTag").textContent, "6/7 ON");

  // Error rollback on HTTP 500 in Safety panel & unconfirmed echo
  failNextPost = true;
  const rFail = await api.toggleSetting("claude_ml_context_isolation", false);
  assert.equal(rFail.ok, false);
  assert.equal(rFail.reverted, true);
  assert.equal(api.getState().toggles.data.claude_ml_context_isolation, true);
  assert.match(document.getElementById("fwShStatus").textContent, /reverted/);

  badEchoNextPost = true;
  const rSettingsFail = await ctx.persistSafetyGuardrailsToDaemon(
    { mutation_and_drift_canaries: false },
    Object.assign({}, ctx.state.proEnv.hooks),
    ctx.state.hooksEnabled,
  );
  assert.equal(rSettingsFail.ok, false);
  assert.equal(rSettingsFail.reverted, true);
  assert.equal(ctx.state.proEnv.hooks.mutation_and_drift_canaries, true);
});

test("Saved Model Preference, Quick Connect switches, and Pro Envelope openPrCap persist & hydrate via /v1/toggles", async () => {
  const vm = require("node:vm");
  const webPage = require("./support/web_page.cjs");
  const dash = webPage.bundle("dashboard.js");
  const ux5 = webPage.bundle("ux5.js");
  const aiRoutingSrc = fs.readFileSync(path.join(__dirname, "../web/assets/ai_routing.js"), "utf8");
  const slice = (src, a, b) => {
    const i = src.indexOf(a), j = src.indexOf(b, i);
    assert.ok(i >= 0 && j > i, `Missing slice ${a} .. ${b}`);
    return src.slice(i, j);
  };

  // 1. Saved Model Preference (state.defaultModel) + AI routing + Composer selection
  let daemonGranularity = { default: { model: "gpt-6.3-astra" } };
  let modelMode = "ok";
  const modelPatches = [];
  const selectEl = {
    value: "Auto", hidden: false, listeners: {},
    addEventListener(ev, fn) { this.listeners[ev] = fn; },
    replaceChildren() {}, focus() {},
  };
  const formEl = { hidden: true, addEventListener() {} };
  const inputEl = { value: "", addEventListener() {}, setCustomValidity() {}, reportValidity() { return true; }, focus() {} };
  const modelWin = {
    V1_ROUTES: { getToggles: "/v1/toggles" },
    liveData: { providers: { codex: { enabled: true, auth_ready: true, models: ["gpt-6.3-astra"] } } },
  };
  const modelCtx = vm.createContext({
    window: modelWin,
    document: {
      activeElement: null,
      documentElement: { getAttribute: () => "complex" },
      createDocumentFragment: () => ({ append() {} }),
      createElement: () => ({ append() {} }),
    },
    $: (id) => ({
      settingsDefaultModel: selectEl, settingsCustomModelForm: formEl, settingsCustomModelId: inputEl,
      composerFamily: { value: "Auto" }, composerModel: { value: "Auto" }, composerEffort: { value: "Auto" },
      composerEnv: { value: "Local" },
    })[id] || null,

    MODEL_DISPLAY_LABELS: {},
    DEFAULT_T3_MODEL_CATALOG: [{ provider: "Codex", id: "gpt-6.3-astra", label: "Astra 6.3" }],
    fallbackCatalog: [{ provider: "Codex", id: "gpt-6.3-astra", label: "Astra 6.3" }],
    apiProfiles: new Map(),
    modelAliases: new Map([["codex", "Codex"]]),
    autoDefaults: { Codex: "gpt-6.2-sol", Auto: "Auto" },
    getModelsForProvider: (p) => (p === "Codex" ? ["Auto", "gpt-6.3-astra"] : ["Auto"]),
    findFamilyForModel: (m) => (m === "gpt-6.3-astra" ? "Codex" : ""),
    state: { defaultModel: "Auto", customProviders: [] },
    saveCustomization() {},
    showToast() {},
    fetch: async (_, opts = {}) => {
      if ((opts.method || "GET") === "GET") return jsonRes(200, { ok: true, toggles: { schema_version: 1, provider_granularity: daemonGranularity } });
      const body = JSON.parse(opts.body);
      modelPatches.push(body);
      if (modelMode === "400") return jsonRes(400, { ok: false, error: "invalid_model" });
      if (modelMode === "offline") throw new Error("ECONNREFUSED");
      daemonGranularity = body.provider_granularity;
      return jsonRes(200, { ok: true, toggles: { schema_version: 1, provider_granularity: daemonGranularity } });
    },
  });
  modelWin.window = modelWin;
  vm.runInContext(
    slice(dash, "  let fallbackSignature;", "  function renderProvidersModelsSettings()"),
    modelCtx,
  );
  modelCtx.wireFallbackModels();
  const hydModel = await modelWin.__fwHydrateDefaultModel();
  assert.equal(hydModel.ok, true);
  assert.equal(modelCtx.state.defaultModel, "gpt-6.3-astra");

  // Wire into FW_AI_ROUTING.autoRoute("chat") & resolveComposerSelection()
  const routeWin = {
    __fwGetSavedDefaultModel: modelWin.__fwGetSavedDefaultModel,
    FW_MODEL_CATALOG: { Claude: ["claude-sonnet-5-6"], Codex: ["gpt-6.3-astra"] },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    addEventListener() {},
  };
  vm.runInContext(aiRoutingSrc, vm.createContext({
    window: routeWin,
    fetch: async () => jsonRes(200, { claude: { status: "connected" }, codex: { status: "connected" } }),
    document: {
      readyState: "loading", currentScript: { dataset: { authUrl: "/v1/providers/auth" } },
      documentElement: { getAttribute: () => "complex" },
      getElementById: () => null, querySelector: () => null, querySelectorAll: () => [], addEventListener() {},
    },
    localStorage: routeWin.localStorage, CustomEvent: function () {}, setTimeout, clearTimeout,
  }));
  await routeWin.FW_AI_ROUTING.refresh(true);
  const picked = routeWin.FW_AI_ROUTING.autoRoute("chat");
  assert.equal(picked.model, "gpt-6.3-astra");
  assert.equal(picked.provider, "codex");

  vm.runInContext("function resolveComposerSelection() {\n  const comp = 'Local', routing = window.FW_AI_ROUTING || null;\n" +
    slice(dash, "    const { family: prov, model: mod, effort: eff } = composerIntent();", "  const DELEGATION_MODES ="), modelCtx);
  const compSel = modelCtx.resolveComposerSelection();
  assert.equal(compSel.resolvedModel, "gpt-6.3-astra");
  assert.equal(compSel.savedDefaultModel, "gpt-6.3-astra");

  // 4xx rolls back to confirmed model; offline falls back safely locally; "Auto" clears with null
  modelMode = "400";
  const rej = await modelWin.__fwSetDefaultModel("bad-model");
  assert.equal(rej.reverted, true);
  assert.equal(modelCtx.state.defaultModel, "gpt-6.3-astra");

  modelMode = "offline";
  const off = await modelWin.__fwSetDefaultModel("claude-sonnet-5-6");
  assert.equal(off.offline, true);
  assert.equal(modelCtx.state.defaultModel, "claude-sonnet-5-6");

  modelMode = "ok";
  const clr = await modelWin.__fwSetDefaultModel("Auto");
  assert.equal(clr.ok, true);
  assert.deepEqual(modelPatches.at(-1), { provider_granularity: { default: null } });

  // 2. Quick Connect switches (hydrate + optimistic save + rollback on failure)
  let daemonQuick = { claude: false, gemini: true };
  let failQuick = false;
  const quickPosts = [];
  const cardResultEl = { dataset: {}, textContent: "" };
  const quickGrid = { innerHTML: "", querySelector: () => cardResultEl };
  const qcWin = { ORBIS_PACING_MODES: [{ wire: "auto", label: "Auto" }], V1_ROUTES: { getToggles: "/v1/toggles" } };
  const qcStore = new Map();
  const qcCtx = vm.createContext({
    window: qcWin,
    localStorage: { getItem: k => qcStore.get(k) ?? null, setItem: (k, v) => qcStore.set(k, v) },
    document: { readyState: "loading", addEventListener() {}, getElementById: (id) => id === "fwxQuickGrid" ? quickGrid : null },
    fetch: async (url, opts = {}) => {
      if (url === "/v1/toggles" && (opts.method || "GET") === "GET") return jsonRes(200, { ok: true, toggles: { quick_connect: daemonQuick } });
      if (url === "/v1/toggles" && opts.method === "POST") {
        const body = JSON.parse(opts.body);
        quickPosts.push(body);
        if (failQuick) return jsonRes(503, { error: "daemon_busy" });
        daemonQuick = Object.assign({}, daemonQuick, body.quick_connect);
        return jsonRes(200, { ok: true, toggles: { quick_connect: daemonQuick } });
      }
      return jsonRes(200, {});
    },
    setTimeout, clearTimeout, console,
  });
  vm.runInContext(ux5, qcCtx);
  const qHyd = await qcWin.fwUx5.hydrateQuickConnect(false);
  assert.equal(qHyd.ok, true);
  assert.equal(qHyd.quick.claude, false);
  assert.equal(qHyd.quick.gemini, true);

  const qSave = await qcWin.fwUx5.toggleQuickConnect("claude");
  assert.equal(qSave.ok, true);
  assert.equal(qSave.on, true);
  assert.deepEqual(quickPosts.at(-1), { quick_connect: { claude: true } });

  failQuick = true;
  const qFail = await qcWin.fwUx5.toggleQuickConnect("claude");
  assert.equal(qFail.ok, false);
  assert.equal(qFail.reverted, true);
  assert.equal(qFail.on, true);
  assert.match(cardResultEl.textContent, /Save failed/);

  // 3. Pro Operator Envelope openPrCap (bounds, hydration, sibling preservation, rollback)
  let daemonEs = {
    disk_free_gb: 40, tailscale_enabled: true, tailscale_hosts: "node-a", phone_https_bridge: false,
    parallel_streams: 4, slot_refill: { enabled: true, min_active_streams: 2 },
    limits: { max_concurrent_agents: 6, max_open_prs: 25, max_backlog_items: 50 },
  };
  let failPrCap = false;
  const esPosts = [];
  const prCtx = vm.createContext({
    window: { V1_ROUTES: { getToggles: "/v1/toggles" } },
    $: () => null,
    fetch: async (_, opts = {}) => {
      if ((opts.method || "GET") === "GET") return jsonRes(200, { ok: true, toggles: { engine_settings: daemonEs } });
      const body = JSON.parse(opts.body);
      esPosts.push(body);
      if (failPrCap) return jsonRes(500, { ok: false, error: "io_err" });
      daemonEs = body.engine_settings;
      return jsonRes(200, { ok: true, toggles: { engine_settings: daemonEs } });
    },
    state: { proEnv: null },
    saveProEnv() {}, renderProEnvSettings() {}, showToast() {},
  });
  vm.runInContext(
    slice(dash, "  const PRO_HOOK_DEFS =", "  function normalizeAgentCount") +
    slice(dash, "  async function resolveDashTogglesUrl()", "  const DEFAULT_PROVIDERS_CATALOG =") +
    slice(dash, "  function normalizeRamGate", "  function buildGranularHooksHtml"),
    prCtx,
  );
  prCtx.state.proEnv = prCtx.createDefaultProEnv();

  assert.equal(prCtx.parseDaemonPrCap("0").ok, false);
  assert.equal(prCtx.parseDaemonPrCap("100001").ok, false);
  assert.deepEqual({ ...prCtx.parseDaemonPrCap("unlimited") }, { ok: true, value: "unlimited", wire: null });
  assert.deepEqual({ ...prCtx.parseDaemonPrCap("42") }, { ok: true, value: 42, wire: 42 });

  const prHyd = await prCtx.hydrateOpenPrCapFromDaemon();
  assert.equal(prHyd.ok, true);
  assert.equal(prCtx.state.proEnv.gates.openPrCap, 25);

  const prSave = await prCtx.persistOpenPrCapToDaemon(18, 25);
  assert.equal(prSave.ok, true);
  assert.equal(esPosts.at(-1).engine_settings.disk_free_gb, 40);
  assert.equal(esPosts.at(-1).engine_settings.limits.max_concurrent_agents, 6);
  assert.equal(esPosts.at(-1).engine_settings.limits.max_open_prs, 18);

  const prUnlim = await prCtx.persistOpenPrCapToDaemon("unlimited", 18);
  assert.equal(prUnlim.ok, true);
  assert.equal(esPosts.at(-1).engine_settings.limits.max_open_prs, null);
  assert.equal(prCtx.state.proEnv.gates.openPrCap, "unlimited");

  failPrCap = true;
  prCtx.state.proEnv.gates.openPrCap = 12;
  const prRollback = await prCtx.persistOpenPrCapToDaemon(12, "unlimited");
  assert.equal(prRollback.ok, false);
  assert.equal(prRollback.reverted, true);
  assert.equal(prCtx.state.proEnv.gates.openPrCap, "unlimited");
});
