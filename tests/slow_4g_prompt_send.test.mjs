import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import vm from "node:vm";
import chatThreadSelection from "./chat_thread_selection.cjs";
import { dashboardPage } from "./support/web_page.cjs";

const INDEX_HTML_PATH = path.resolve(import.meta.dirname, "..", "web", "index.html");
const html = dashboardPage();

test("all 401 cookie refresh and ETag root fetches use HEAD / instead of downloading index.html", () => {
  const rootFetchMatches = [...html.matchAll(/(?:fetch|origFetch)\(\s*["']\/["']/g)];
  assert.equal(rootFetchMatches.length, 2, "only shared auth recovery and ETag checks should fetch the root");
  for (const match of rootFetchMatches) {
    const options = html.slice(match.index + match[0].length, match.index + 200);
    assert.match(options, /^\s*,\s*\{[^}]*\bmethod:\s*["']HEAD["']/, "root fetch must use HEAD");
  }
});

test("online reconnect listener probes lightweight /v1/health instead of heavy /v1/live", () => {
  const idx = html.indexOf("const HEALTH_PROBE_TIMEOUT_MS = 4000;");
  assert.notEqual(idx, -1, "HEALTH_PROBE_TIMEOUT_MS must be defined for online reconnect probe");
  const slice = html.slice(idx, idx + 700);
  assert.match(slice, /fetch\("\/v1\/health",\s*probeInit\)/);
  assert.doesNotMatch(slice, /fetch\("\/v1\/live"/);
});

test("ensureConversationThread does not block POST /v1/prompt on slow links and persists under the same id", async () => {
  const start = html.indexOf("async function ensureConversationThread(");
  assert.notEqual(start, -1, "ensureConversationThread must exist");
  const end = html.indexOf("window.__fwEnsureConversationThread = ensureConversationThread;", start);
  assert.notEqual(end, -1, "window.__fwEnsureConversationThread assignment must follow");
  const fnSource = chatThreadSelection(html) + html.slice(start, end);

  let resolveSlowFetch;
  const fetchCalls = [];
  const sandbox = {
    fwPanelReadsInvalidate: () => {},
    window: {
      innerWidth: 412,
      __fwActiveChatThreadId: "main-console",
      __fwIsSlowConnection: () => true,
      __fwPromptRouting: { projectMode: "auto_rag", existingProject: "" },
      chatContext: { select() {} },
    },
    document: {
      getElementById() {
        return null;
      },
    },
    AbortSignal: { timeout: () => undefined },
    MAIN_CONSOLE_ID: "main-console",
    activeThreadId: "main-console",
    orchTitleEl: null,
    orchStream: null,
    titleEl: null,
    srcTagEl: null,
    isDockedOrch: false,
    allThreads: [],
    localThreadsCache: new Map(),
    setDrawerOpen() {},
    withMainConsole(list) {
      return list;
    },
    formatThreadSource() {
      return "Native";
    },
    renderThreadList() {},
    renderSideChatsBar() {},
    fetch(url, init) {
      fetchCalls.push({ url, init });
      return new Promise((resolve) => {
        resolveSlowFetch = resolve;
      });
    },
  };

  vm.runInNewContext(`${fnSource}\nglobalThis.__fn = ensureConversationThread;`, sandbox);
  const pendingRow = { isConnected: true };

  // Must resolve immediately without waiting for the hanging POST /v1/threads fetch.
  const result = await sandbox.__fn("Hello on slow 4G", pendingRow, null);
  assert.equal(fetchCalls.length, 1);
  assert.equal(fetchCalls[0].url, "/v1/threads");
  const posted = JSON.parse(fetchCalls[0].init.body);
  assert.equal(posted.id, result.threadId, "background POST /v1/threads must reuse the same thread id");
  assert.equal(result.created, true);
  assert.equal(sandbox.allThreads[0].persisted, false);

  // Once background POST /v1/threads resolves ok, the thread is marked persisted without creating a duplicate.
  resolveSlowFetch({ ok: true, status: 201 });
  await new Promise((r) => setImmediate(r));
  assert.equal(sandbox.allThreads[0].id, result.threadId);
  assert.equal(sandbox.allThreads[0].persisted, true);
});

test("isSlowNetworkConnection evaluates cellular effectiveType, saveData, low downlink, and slow fetch latency", () => {
  const start = html.indexOf("function isSlowNetworkConnection()");
  assert.notEqual(start, -1, "isSlowNetworkConnection must exist");
  const end = html.indexOf("window.__fwIsSlowConnection = isSlowNetworkConnection;", start);
  assert.notEqual(end, -1);
  const fnSource = html.slice(start, end);

  const runCase = (liveLastDurationMs, connection) => {
    const sandbox = {
      LIVE_FETCH_SLOW_THRESHOLD_MS: 2500,
      LIVE_SLOW_DOWNLINK_MBPS: 2,
      liveLastDurationMs,
      navigator: connection ? { connection } : {},
    };
    vm.runInNewContext(`${fnSource}\nglobalThis.__slow = isSlowNetworkConnection();`, sandbox);
    return sandbox.__slow;
  };

  assert.equal(runCase(100, { effectiveType: "4g", downlink: 10, saveData: false }), false);
  assert.equal(runCase(2600, { effectiveType: "4g", downlink: 10, saveData: false }), true);
  assert.equal(runCase(100, { effectiveType: "3g", downlink: 10, saveData: false }), true);
  assert.equal(runCase(100, { effectiveType: "4g", downlink: 10, saveData: true }), true);
  assert.equal(runCase(100, { type: "cellular", effectiveType: "4g", downlink: 1.2, saveData: false }), true);
});
