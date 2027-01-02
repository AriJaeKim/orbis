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

  for (const key of ["hooks", "scripts", "memory", "policy", "requests"]) {
    api.selectTab(key);
    const text = api.panel.textContent;
    assert.match(text, /Unavailable \(\?\)/);
    assert.doesNotMatch(text, /0 items|No hook timers|No custom scripts|No memory files|No feature requests/);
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
