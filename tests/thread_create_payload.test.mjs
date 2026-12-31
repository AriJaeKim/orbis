import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import vm from "node:vm";
import chatThreadSelection from "./chat_thread_selection.cjs";
import { dashboardPage } from "./support/web_page.cjs";

const INDEX_HTML_PATH = path.resolve(import.meta.dirname, "../web/index.html");

function extractEnsureConversationThreadSource() {
  const html = dashboardPage();
  const start = html.indexOf("async function ensureConversationThread(");
  assert.notEqual(start, -1, "ensureConversationThread must exist in web/index.html");
  const end = html.indexOf("window.__fwEnsureConversationThread = ensureConversationThread;", start);
  assert.notEqual(end, -1, "window.__fwEnsureConversationThread assignment must follow ensureConversationThread");
  return chatThreadSelection(html) + html.slice(start, end);
}

test("ensureConversationThread posts CreateThreadBody-compatible payload without unknown source field", async () => {
  const fnSource = extractEnsureConversationThreadSource();
  let capturedUrl = null;
  let capturedBody = null;
  const elements = {
    composerFamily: { value: "Auto" },
    composerModel: { value: "" }
  };

  const sandbox = {
    fwPanelReadsInvalidate: () => {},
    window: {
      innerWidth: 412,
      __fwActiveChatThreadId: "main-console",
      __fwPromptRouting: { projectMode: "none" }
    },
    document: {
      getElementById: (id) => elements[id] || null
    },
    AbortSignal: { timeout: (ms) => ({ timeoutMs: ms }) },
    MAIN_CONSOLE_ID: "main-console",
    activeThreadId: "main-console",
    orchTitleEl: { textContent: "" },
    titleEl: { textContent: "" },
    srcTagEl: { textContent: "" },
    isDockedOrch: false,
    orchStream: { querySelectorAll: () => [], querySelector: () => null },
    localThreadsCache: new Map(),
    allThreads: [],
    setDrawerOpen: () => {},
    withMainConsole: (list) => list,
    renderThreadList: () => {},
    renderSideChatsBar: () => {},
    formatThreadSource: () => "Native",
    saveLocalThreads: () => {},
    fetch: async (url, init) => {
      capturedUrl = url;
      capturedBody = JSON.parse(init.body);
      return {
        ok: true,
        json: async () => ({
          schema_version: 1,
          thread: {
            id: "thr_test123",
            title: capturedBody.title,
            provider: capturedBody.provider,
            model: capturedBody.model
          }
        })
      };
    }
  };

  vm.runInNewContext(`${fnSource}\nglobalThis.__fn = ensureConversationThread;`, sandbox);
  const pendingRow = { isConnected: true };
  const result = await sandbox.__fn("Continue work across all projects", pendingRow);

  assert.equal(capturedUrl, "/v1/threads");
  assert.deepEqual(Object.keys(capturedBody).sort(), ["initial_message", "model", "provider", "title"]);
  assert.equal(capturedBody.initial_message, "Continue work across all projects");
  assert.equal(capturedBody.title, "Continue work across all projects");
  assert.equal(capturedBody.provider, "auto");
  assert.equal(capturedBody.model, "auto");
  assert.equal("source" in capturedBody, false);
  assert.equal(result.threadId, "thr_test123");
  assert.equal(result.created, true);
  for (const [selection, expected] of [["", "auto"], ["Bonsai (Local)", "bonsai"], ["Codex API Key", "codex"]]) {
    elements.composerFamily.value = selection;
    sandbox.window.__fwActiveChatThreadId = sandbox.activeThreadId = "main-console";
    await sandbox.__fn("New thread with " + selection, pendingRow);
    assert.equal(capturedBody.provider, expected);
  }
});

test("ensureConversationThread maps provider aliases and includes project_id only when selected", async () => {
  const fnSource = extractEnsureConversationThreadSource();
  let capturedBody = null;
  const elements = {
    composerFamily: { value: "Gemini" },
    composerModel: { value: "gemini-4-neon" }
  };

  const sandbox = {
    fwPanelReadsInvalidate: () => {},
    window: {
      innerWidth: 1280,
      __fwActiveChatThreadId: "main-console",
      __fwPromptRouting: { projectMode: "existing", existingProject: "proj-fleet-watch" }
    },
    document: {
      getElementById: (id) => elements[id] || null
    },
    AbortSignal: { timeout: (ms) => ({ timeoutMs: ms }) },
    MAIN_CONSOLE_ID: "main-console",
    activeThreadId: "main-console",
    orchTitleEl: { textContent: "" },
    titleEl: { textContent: "" },
    srcTagEl: { textContent: "" },
    isDockedOrch: false,
    orchStream: { querySelectorAll: () => [], querySelector: () => null },
    localThreadsCache: new Map(),
    allThreads: [],
    setDrawerOpen: () => {},
    withMainConsole: (list) => list,
    renderThreadList: () => {},
    renderSideChatsBar: () => {},
    formatThreadSource: () => "Native",
    saveLocalThreads: () => {},
    fetch: async (_url, init) => {
      capturedBody = JSON.parse(init.body);
      return {
        ok: true,
        json: async () => ({
          thread: { id: "thr_alias456", title: capturedBody.title }
        })
      };
    }
  };

  vm.runInNewContext(`${fnSource}\nglobalThis.__fn = ensureConversationThread;`, sandbox);
  await sandbox.__fn("Ship fix", { isConnected: true });

  assert.deepEqual(capturedBody, {
    title: "Ship fix",
    provider: "agy",
    model: "gemini-4-neon",
    project_id: "proj-fleet-watch",
    initial_message: "Ship fix"
  });
});
