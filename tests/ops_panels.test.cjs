"use strict";
// Tests for web/assets/ops_panels.js: DOM rendering, live /v1/* requests,
// interactive actions, and error/unavailable states (unknown never shown as 0).
const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const rootDir = path.join(__dirname, "..");
const source = readFileSync(path.join(rootDir, "web", "assets", "ops_panels.js"), "utf8");
const indexHtml = require("./support/web_page.cjs").dashboardPage();
const embeddedAssetsRs = readFileSync(
  path.join(rootDir, "rust", "crates", "fw-daemon", "src", "web_host_routes", "web_ui", "embedded_assets.rs"),
  "utf8"
);

function makeNode(tag) {
  const listeners = new Map();
  const node = {
    tagName: tag.toUpperCase(),
    id: "",
    className: "",
    textContent: "",
    value: "",
    href: "",
    hidden: false,
    children: [],
    parent: null,
    append(...items) {
      for (const item of items) {
        if (item == null) continue;
        if (typeof item === "object") item.parent = this;
        this.children.push(item);
      }
    },
    replaceChildren(...items) {
      this.children = [];
      this.append(...items);
    },
    remove() {
      if (!this.parent) return;
      this.parent.children = this.parent.children.filter(c => c !== this);
      this.parent = null;
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    async click() {
      for (const fn of listeners.get("click") || []) {
        await fn({ target: this });
      }
    }
  };
  return node;
}

function findNode(root, pred) {
  if (!root || typeof root !== "object") return null;
  if (pred(root)) return root;
  for (const child of root.children || []) {
    const hit = findNode(child, pred);
    if (hit) return hit;
  }
  return null;
}

function allText(root) {
  if (!root || typeof root !== "object") return "";
  const parts = root.textContent ? [String(root.textContent)] : [];
  for (const child of root.children || []) parts.push(allText(child));
  return parts.join(" ");
}

function mountPanels(handler) {
  const monitor = makeNode("section");
  monitor.id = "tab-monitor";
  const calls = [];
  const doc = {
    readyState: "complete",
    createElement: makeNode,
    getElementById(id) {
      if (id === "tab-monitor") return monitor;
      return findNode(monitor, n => n.id === id);
    },
    addEventListener() {}
  };
  const fetchMock = async (url, options) => {
    assert.equal(options.credentials, "same-origin");
    assert.equal(options.redirect, "error");
    assert.equal(options.cache, "no-store");
    const body = options.body ? JSON.parse(options.body) : undefined;
    calls.push({ url, method: options.method || "GET", body });
    const res = await handler(url, options.method || "GET", body);
    return {
      ok: res.status >= 200 && res.status < 300,
      status: res.status,
      json: async () => res.body
    };
  };
  const win = {__fwActiveChatThreadId: "thr_ops"};
  vm.runInNewContext(readFileSync(path.join(rootDir, "web/assets/operator_panel.js"), "utf8"), {window: win});
  vm.runInNewContext(source, {
    window: win,
    document: doc,
    fetch: fetchMock,
    JSON,
    Number,
    Object,
    Set,
    String,
    Array,
    Promise,
    Error,
    encodeURIComponent
  });
  const api = win.fwOpsPanels.mount(monitor);
  return { monitor, api, calls, doc, win };
}

test("module hygiene: under 450 lines, zero innerHTML, registered in web_ui/embedded_assets.rs and index.html", () => {
  const lines = source.split("\n").length;
  assert.ok(lines < 450, `expected < 450 lines, got ${lines}`);
  assert.doesNotMatch(source, /\b(innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/);
  assert.doesNotMatch(source, /\bsetInterval\s*\(/);
  assert.match(indexHtml, /<script\s+defer\s+src="assets\/ops_panels\.js"><\/script>/);
  assert.match(embeddedAssetsRs, /"ops_panels\.js"/);
  assert.match(embeddedAssetsRs, /web\/assets\/ops_panels\.js/);
});

test("renders live telemetry, wake, prs, delegates, experiments, reviews, and diagnostics", async () => {
  const { monitor, api, calls, win } = mountPanels((url, method) => {
  if (url === "/v1/telemetry/resources") {
      return {
        status: 200,
        body: {
          wave_inhibit: true,
          sensors: {
            cpu: { state: "fresh", value: 22.5 },
            ram: { state: "stale", value: 64.0 },
            disk: { state: "uncertain", value: null },
            gpu: { state: "unknown", value: null }
          },
          samples: [
            { sampled_at_ms: 1700000000000, pid: 4242, cpu_percent: 10.0, resident_bytes: 104857600 },
            { sampled_at_ms: 1700000005000, pid: 4242, cpu_percent: null, resident_bytes: 104857600 },
            { sampled_at_ms: 1700000010000, pid: 4242, cpu_percent: 12.5, resident_bytes: 104857600 }
          ]
        }
      };
    }
    if (url === "/v1/wake/status") {
      return {
        status: 200,
        body: {
          running: true,
          latest_sequence: 9,
          delivery_holds: [{ target: "N", provider: "antigravity", reason: "rate_limit", remaining_ms: 5000 }]
        }
      };
    }
    if (url === "/v1/wake/inbox") {
      return { status: 200, body: { inbox: { latest_sequence: 9, events: [{ sequence: 9, kind: "pr_update", thread_id: "thr_1" }] } } };
    }
    if (url === "/v1/wake/poll" && method === "POST") {
      return { status: 202, body: { accepted: true } };
    }
    if (url === "/v1/wake/delivery" && method === "POST") {
      return { status: 200, body: { accepted: true } };
    }
    if (url === "/v1/prs") {
      return { status: 200, body: { watches: [{ id: "pr_abc123", repository: "AriJaeKim/orbis", number: 77, last_event: "ci_passed" }] } };
    }
    if (url === "/v1/prs/watch" && method === "POST") {
      return { status: 201, body: { created: true } };
    }
    if (url === "/v1/prs/pr_abc123/ci-logs") {
      return { status: 200, body: { runs: [{ run_id: 901, tail: "all green" }] } };
    }
    if (url === "/v1/prs/pr_abc123/ci-rerun" && method === "POST") {
      return { status: 202, body: { queued: true } };
    }
    if (url === "/v1/prs/watch/pr_abc123" && method === "DELETE") {
      return { status: 200, body: { watching: false } };
    }
    if (url === "/v1/harnesses") {
      return { status: 200, body: { harnesses: [
        { harness: { id: "aider", name: "Aider", enabled: true }, installed: true },
        { harness: { id: "old", name: "Old", enabled: false }, installed: false }
      ] } };
    }
    if (url === "/v1/delegates?limit=200") {
      return { status: 200, body: { delegates: [{ id: "del_1", provider: "codex", state: "running" }] } };
    }
    if (url === "/v1/delegates/del_1") {
      return { status: 200, body: { delegate: { id: "del_1", state: "running" } } };
    }
    if (url === "/v1/delegates/del_1/cancel" && method === "POST") {
      return { status: 200, body: { delegate: { id: "del_1", state: "cancelled" } } };
    }
    if (url === "/v1/experiments") {
      return {
        status: 200,
        body: {
          settings: { enabled: false, revision: 3 },
          experiments: [{ id: "thread-rag-ranking", enabled: false, history: [], spent_usd: 0.25 }]
        }
      };
    }
    if (url === "/v1/experiments/settings" && method === "PUT") {
      return { status: 200, body: { settings: { enabled: true, revision: 4 } } };
    }
    if (url === "/v1/experiments/thread-rag-ranking") {
      return { status: 200, body: { experiment: { id: "thread-rag-ranking", revision: 1 } } };
    }
    if (url === "/v1/reviews/0123456789abcdef0123456789abcdef") {
      return {
        status: 200,
        body: {
          review: {
            review_id: "0123456789abcdef0123456789abcdef",
            status: "recorded",
            head_sha: "abcd",
            coverage_complete: true,
            diff_sha256: "deadbeef"
          }
        }
      };
    }
    if (url === "/v1/reviews" && method === "POST") {
      return {
        status: 201,
        body: {
          review: {
            review_id: "fedcba9876543210fedcba9876543210",
            status: "recorded",
            head_sha: "1234",
            coverage_complete: false,
            diff_sha256: "cafebabe"
          }
        }
      };
    }
    if (url === "/v1/diagnostics/export" && method === "POST") {
      return {
        status: 200,
        body: {
          zip_bytes: 2048,
          sha256: "aabbcc",
          included_count: 4,
          missing_count: 1,
          skipped_count: 0,
          redactions: 7,
          generated_at: "2026-12-14T00:00:00Z",
          zip_base64: "UEs="
        }
      };
    }
    return { status: 404, body: { error: { code: "not_found" } } };
  });

  await api.refreshAll();
  const telPanel = findNode(monitor, n => n.id === "fwOpsTelemetry");
  assert.match(allText(telPanel), /WAVE INHIBIT.*CPU 22\.5% FRESH · RAM 64% STALE · DISK UNCERTAIN · GPU UNKNOWN.*12\.5%.*100\.0 MiB.*4242/);
  const sparkPath = findNode(telPanel, n => n.id === "fwOpsTelemetrySparkPath");
  assert.ok(sparkPath && (sparkPath.d.match(/M/g) || []).length === 2, "NaN gap must split SVG path into 2 M segments");
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsWake")), /Router: running.*seq 9.*Hold: N/);
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsPrs")), /AriJaeKim\/orbis #77/);
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsDelegates")), /del_1 · codex · running/);
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsHarnesses")), /1 ready \/ 2.*aider · Aider.*enabled · installed.*old · Old.*disabled · not found/);
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsExperiments")), /thread-rag-ranking.*\$0\.25/);

  // Interactive actions
  const url = "https://github.com/AriJaeKim/orbis/pull/77";
  findNode(findNode(monitor, n => n.id === "fwOpsPrs"), n => n.tagName === "INPUT").value = url;
  await findNode(monitor, n => n.textContent === "Watch PR").click();
  assert.deepEqual(calls.find(c => c.url === "/v1/prs/watch").body, {url, thread_id: "thr_ops"});
  for (const id of ["schedule:123", "subs-console"]) {
    win.__fwActiveChatThreadId = id;
    findNode(findNode(monitor, n => n.id === "fwOpsPrs"), n => n.tagName === "INPUT").value = url;
    await findNode(monitor, n => n.textContent === "Watch PR").click();
    assert.deepEqual(calls.filter(c => c.url === "/v1/prs/watch").at(-1).body, {url});
  }
  await findNode(monitor, n => n.textContent === "Poll now").click();
  await findNode(monitor, n => n.textContent === "Clear hold").click();
  await findNode(monitor, n => n.textContent === "CI logs").click();
  await findNode(monitor, n => n.textContent === "Rerun CI").click();
  await findNode(monitor, n => n.textContent === "Unwatch").click();
  await findNode(monitor, n => n.textContent === "Inspect" && n.parent?.parent?.parent?.id === "fwOpsDelegatesList").click();
  await findNode(monitor, n => n.textContent === "Cancel").click();
  await findNode(monitor, n => n.textContent === "Enable globally").click();
  await api.lookupReview("0123456789abcdef0123456789abcdef");
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsReviews")), /deadbeef/);
  await api.createReview({ base_ref: "dev", head_sha: "1234" });
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsReviews")), /cafebabe/);
  await api.exportDiagnostics();
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsDiagnostics")), /2048 B.*aabbcc.*4 \/ 1 \/ 0.*7/);

  const clearCall = calls.find(c => c.url === "/v1/wake/delivery");
  assert.deepEqual(clearCall.body, { outcome: "cleared", target: "N", provider: "antigravity" });
  const expPut = calls.find(c => c.url === "/v1/experiments/settings");
  assert.deepEqual(expPut.body, { expected_revision: 3, enabled: true });
});

test("blocked and no_change delegates are terminal and cannot be cancelled", async () => {
  const delegates = ["blocked", "no_change"].map(state => ({ id: state, provider: "codex", state }));
  const { monitor, api } = mountPanels(url => url === "/v1/delegates?limit=200"
    ? { status: 200, body: { delegates } }
    : { status: 404, body: {} });
  await api.refreshAll();
  const panel = findNode(monitor, n => n.id === "fwOpsDelegates");
  assert.match(allText(panel), /0 active \/ 2.*blocked.*no_change/);
  assert.doesNotMatch(allText(panel), /Cancel/);
});

test("Inspect shows the provider outage and the structured result", async () => {
  const outage = { state: "waiting", attempts_used: null, max_attempts: 7, next_attempt_at_ms: null, parked: null };
  let extra = { provider_outage: outage, structured_output: { status: "invalid", schema_valid: false, attempts: 2 } };
  const { win, monitor, api } = mountPanels(url => ({ status: 200, body: url === "/v1/delegates?limit=200"
    ? { delegates: [{ id: "del_1", provider: "claude", state: "working" }] }
    : { delegate: { id: "del_1" }, ...extra } }));
  win.FwChatsDelegateRecovery = require("../web/assets/chats_delegate_recovery.js");
  await api.refreshAll();
  const inspect = () => findNode(monitor, n => n.textContent === "Inspect" && n.parent?.parent?.parent?.id === "fwOpsDelegatesList").click();
  const detail = () => findNode(monitor, n => n.id === "fwOpsDelegateDetail").textContent;
  await inspect();
  assert.match(detail(), /^Provider outage: waiting to retry at unknown · retries used: unknown of 7\n/);
  assert.match(detail(), /"schema_valid": false/);
  extra = {};
  await inspect();
  assert.equal(detail(), JSON.stringify({ id: "del_1" }, null, 2));
});

test("error and unavailable states never render unknown as 0", async () => {
  const { monitor, api } = mountPanels((url) => {
    if (url === "/v1/telemetry/resources") {
      return { status: 200, body: { samples: [{ sampled_at_ms: null, pid: undefined, cpu_percent: null, resident_bytes: NaN }] } };
    }
    if (url === "/v1/prs") {
      return { status: 503, body: { error: { code: "pr_watch_unavailable" } } };
    }
    if (url === "/v1/wake/status" || url === "/v1/wake/inbox") {
      return { status: 401, body: { error: { code: "unauthorized" } } };
    }
    if (url === "/v1/delegates?limit=200") {
      return { status: 503, body: { error: { code: "session_service_unavailable" } } };
    }
    if (url === "/v1/experiments") {
      return { status: 503, body: { error: { code: "experiment_store_unavailable" } } };
    }
    if (url === "/v1/diagnostics/export") {
      return { status: 503, body: { error: { code: "diagnostics_unavailable" } } };
    }
    return { status: 501, body: { error: { code: "reviews_disabled" } } };
  });

  await api.refreshAll();
  await api.lookupReview("0123456789abcdef0123456789abcdef");
  await api.exportDiagnostics();

  const telText = allText(findNode(monitor, n => n.id === "fwOpsTelemetryBody"));
  assert.ok(telText.includes("\u2014"), "missing telemetry values should render em-dash");
  assert.doesNotMatch(telText, /\b0\.0 MiB\b|\b0%\b/);

  assert.match(allText(findNode(monitor, n => n.id === "fwOpsPrs")), /DISABLED.*503: pr_watch_unavailable.*Retry.*Settings.*PR Watch/);
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsWake")), /UNAVAILABLE.*Auth required \(HTTP 401: unauthorized\)/);
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsDelegates")), /UNAVAILABLE.*503: session_service_unavailable/);
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsExperiments")), /UNAVAILABLE.*503: experiment_store_unavailable/);
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsReviews")), /UNAVAILABLE.*501: reviews_disabled/);
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsDiagnostics")), /UNAVAILABLE.*503: diagnostics_unavailable/);
});

test("refresh preserves drafts and distinguishes missing states from false", async () => {
  const delegates = [{ id: "d", state: "starting" }];
  const { monitor, api } = mountPanels(() => ({
    status: 200, body: { delegates, watches: [], settings: { revision: 1 }, experiments: [{ id: "trial" }] }
  }));
  await api.refreshAll();
  const input = findNode(monitor, n => n.type === "url");
  input.value = "https://github.com/unfinished";
  assert.match(allText(monitor), /1 active .*1/);
  assert.ok(findNode(monitor, n => n.textContent === "Cancel"));
  assert.match(allText(monitor), /Router: Unknown/);
  assert.match(allText(monitor), /trial .*Unknown/);
  assert.doesNotMatch(allText(monitor), /IDLE|OFF|globally/);
  delegates[0].state = "future";
  await api.refreshAll();
  assert.match(allText(monitor), /\? active/);
  assert.doesNotMatch(allText(monitor), /Cancel/);
  assert.equal(findNode(monitor, n => n.type === "url"), input);
  assert.equal(input.value, "https://github.com/unfinished");
});

test("availability: setup hints for off/unconfigured services, retry, and last-known rows", async () => {
  let mode = "ok";
  const fail = code => ({ status: 503, body: { error: { code } } });
  const { monitor, api } = mountPanels(url => {
    if (mode === "empty") return { status: 200, body: { watches: [], delegates: [], harnesses: [] } };
    if (mode === "off") {
      if (url === "/v1/prs") return fail("pr_watch_unavailable");
      if (url === "/v1/delegates?limit=200") return fail("sessions_unavailable");
      if (url === "/v1/harnesses") return fail("harness_store_unavailable");
    }
    if (mode === "down") return { status: 502, body: { error: { code: "bad_gateway" } } };
    if (url === "/v1/prs") return { status: 200, body: { watches: [{ id: "pr_1", repository: "org/app", number: 5 }] } };
    if (url === "/v1/delegates?limit=200") return { status: 200, body: { delegates: [{ id: "del_9", provider: "claude", state: "running" }] } };
    if (url === "/v1/harnesses") return { status: 200, body: { harnesses: [{ harness: { id: "h1", name: "H", enabled: true } }] } };
    return { status: 404, body: { error: { code: "not_found" } } };
  });
  const text = id => allText(findNode(monitor, n => n.id === id));
  const tag = id => findNode(monitor, n => n.id === id + "Tag").textContent;

  mode = "empty";
  await api.refreshAll();
  assert.match(text("fwOpsPrs"), /ACTIVE · 0 watched.*No pull requests watched yet\. Paste a GitHub PR URL/);
  assert.match(text("fwOpsDelegates"), /0 active \/ 0.*No delegates yet\./);
  assert.match(text("fwOpsHarnesses"), /0 ready \/ 0.*No custom harnesses registered\. Add one in Settings/);

  mode = "off";
  await api.refreshAll();
  assert.equal(tag("fwOpsPrs"), "DISABLED");
  assert.equal(tag("fwOpsDelegates"), "UNCONFIGURED");
  assert.equal(tag("fwOpsHarnesses"), "STALE");
  assert.match(text("fwOpsDelegates"), /503: sessions_unavailable.*Retry.*session service/);
  assert.match(text("fwOpsHarnesses"), /harness_store_unavailable.*state directory/);

  mode = "ok";
  await api.refreshAll();
  assert.match(text("fwOpsPrs"), /ACTIVE · 1 watched.*org\/app #5/);
  assert.match(text("fwOpsHarnesses"), /\? ready \/ 1.*h1 · H.*enabled · Unknown/);
  assert.equal(findNode(monitor, n => n.id === "fwOpsPrsStatus").children.length, 0);

  mode = "down";
  await api.refreshAll();
  for (const id of ["fwOpsPrs", "fwOpsDelegates"]) {
    assert.equal(tag(id), "STALE");
    assert.match(text(id), /Unavailable \(HTTP 502: bad_gateway\) · showing last-known data.*Retry/);
  }
  assert.match(text("fwOpsPrs"), /org\/app #5/, "last-known PR rows survive a failed refresh");
  assert.match(text("fwOpsDelegates"), /del_9 · claude · running/, "last-known delegates survive a failed refresh");
  assert.ok(findNode(monitor, n => n.textContent === "CI logs"), "PR actions stay usable while stale");

  mode = "ok";
  await findNode(monitor, n => n.id === "fwOpsDelegatesRetry").click();
  assert.equal(tag("fwOpsDelegates"), "1 active / 1");
  assert.doesNotMatch(text("fwOpsDelegates"), /Retry|last-known/);
  assert.equal(tag("fwOpsPrs"), "STALE", "Retry only refreshes its own card");
});

test("privateRoute sends Review Receipts through fwPrivateFetch and guards empty IDs", async () => {
  const monitor = makeNode("section");
  monitor.id = "tab-monitor";
  const privateCalls = [];
  const publicCalls = [];
  const doc = {
    readyState: "complete",
    createElement: makeNode,
    getElementById(id) { return id === "tab-monitor" ? monitor : findNode(monitor, n => n.id === id); },
    addEventListener() {}
  };
  const reply = async () => ({
    ok: true, status: 200,
    json: async () => ({ review: {
      review_id: "0123456789abcdef0123456789abcdef", status: "recorded",
      head_sha: "abcd", coverage_complete: true, diff_sha256: "deadbeef"
    } })
  });
  const win = {
    fwPrivateFetch: async (url, opts) => { privateCalls.push([opts.method || "GET", url]); return reply(); }
  };
  vm.runInNewContext(source, {
    window: win, document: doc,
    fetch: async (url, opts) => { publicCalls.push([opts.method || "GET", url]); return reply(); },
    JSON, Number, Object, Set, String, Array, Promise, Error, encodeURIComponent
  });
  const api = win.fwOpsPanels.mount(monitor);
  privateCalls.length = 0;
  publicCalls.length = 0;
  await api.lookupReview("0123456789abcdef0123456789abcdef");
  await api.createReview({ base_ref: "dev", head_sha: "abcd" });
  assert.deepEqual(privateCalls, [
    ["GET", "/v1/reviews/0123456789abcdef0123456789abcdef"],
    ["POST", "/v1/reviews"]
  ]);
  assert.deepEqual(publicCalls, []);
  await api.lookupReview("   ");
  assert.match(allText(findNode(monitor, n => n.id === "fwOpsReviews")), /missing_review_id/);
});

test("Wake Router & Experiments use session GETs while keeping bearer auth for mutations", async () => {
  const monitor = makeNode("section");
  monitor.id = "tab-monitor";
  const privateCalls = [];
  const sessionCalls = [];
  const doc = {
    readyState: "complete",
    createElement: makeNode,
    getElementById(id) { return id === "tab-monitor" ? monitor : findNode(monitor, n => n.id === id); },
    addEventListener() {}
  };
  const replyFor = (url) => {
    if (url === "/v1/wake/status") {
      return {
        ok: true, status: 200,
        json: async () => ({
          running: true, latest_sequence: 2,
          delivery_holds: [{ target: "N", provider: "codex", reason: "cap" }]
        })
      };
    }
    if (url === "/v1/wake/inbox") {
      return { ok: true, status: 200, json: async () => ({ inbox: { latest_sequence: 2, events: [] } }) };
    }
    if (url === "/v1/experiments") {
      return {
        ok: true, status: 200,
        json: async () => ({
          settings: { enabled: true, revision: 5 },
          experiments: [{ id: "exp-1", enabled: true, history: [], spent_usd: 0 }]
        })
      };
    }
    if (url === "/v1/experiments/exp-1") {
      return { ok: true, status: 200, json: async () => ({ experiment: { id: "exp-1" } }) };
    }
    return { ok: true, status: 200, json: async () => ({ ok: true }) };
  };
  const win = {
    fwPrivateFetch: async (url, opts) => { privateCalls.push([opts.method || "GET", url]); return replyFor(url); }
  };
  vm.runInNewContext(source, {
    window: win, document: doc,
    fetch: async (url, opts) => { sessionCalls.push([opts.method || "GET", url]); return replyFor(url); },
    JSON, Number, Object, Set, String, Array, Promise, Error, encodeURIComponent
  });
  const api = win.fwOpsPanels.mount(monitor);
  privateCalls.length = 0;
  sessionCalls.length = 0;
  await api.loadWake();
  await api.loadExperiments();
  await findNode(monitor, n => n.textContent === "Inspect" && n.parent?.parent?.id === "fwOpsExperimentsBody").click();
  assert.deepEqual(sessionCalls, [
    ["GET", "/v1/wake/status"],
    ["GET", "/v1/wake/inbox"],
    ["GET", "/v1/experiments"],
    ["GET", "/v1/experiments/exp-1"]
  ]);
  assert.deepEqual(privateCalls, []);
  await findNode(monitor, n => n.textContent === "Poll now").click();
  await findNode(monitor, n => n.textContent === "Clear hold").click();
  await findNode(monitor, n => n.textContent === "Disable globally").click();
  assert.deepEqual(privateCalls, [
    ["POST", "/v1/wake/poll"],
    ["POST", "/v1/wake/delivery"],
    ["PUT", "/v1/experiments/settings"]
  ]);
});

test("BL-0084: more than 12 delegates shows a truncation note", async () => {
  // The list is paged, so the daemon's exact total wins over the rows it returned.
  for (const [count, total, noted] of [[12, 12, false], [15, undefined, true], [15, 340, true]]) {
    const delegates = Array.from({ length: count }, (_, i) => ({ id: "del_" + i, provider: "codex", state: "completed" }));
    const { monitor, api } = mountPanels(url => url === "/v1/delegates?limit=200"
      ? { status: 200, body: { delegates, total } }
      : { status: 404, body: {} });
    await api.refreshAll();
    const text = allText(findNode(monitor, n => n.id === "fwOpsDelegates"));
    assert.equal(text.includes("Showing 12 of " + (total ?? count) + " delegates."), noted);
    assert.equal(text.includes("del_12 "), false);
  }
});
