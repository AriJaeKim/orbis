// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";

const promptPath = "/v1/prompt";
let html: string;
beforeAll(async () => {
  const fsMod = "node:fs";
  const fs = await import(/* @vite-ignore */ fsMod);
  html = fs.readFileSync("../web/index.html", "utf8").replace(/\r\n/g, "\n");
});
afterEach(() => document.body.replaceChildren());

function section(start: string, end: string) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  if (i < 0 || j < 0) throw new Error(start);
  return html.slice(i, j);
}

function setup(width: number, overview: boolean, initialPrompt = "hello", initialAttachments: object[] = []) {
  document.body.innerHTML = `
    <textarea id="composerTextarea"></textarea><button id="composerSendBtn"></button>
    <div id="composerOutput"><div id="composerOutputBody"></div></div>
    <div id="composerOutputMeta"></div><input id="composerEnv">
    <aside id="sidebar" class="is-open"></aside><section id="tab-overview" class="tab-panel">
    <section id="orchPage" class="is-docked-main">
      <h2 id="orchPageTitle"></h2><div id="orchStream"></div>
      <form id="orchCompose"><textarea id="orchDraft"></textarea></form>
    </section>`;
  const $ = (id: string) => document.getElementById(id)!;
  const page = $("orchPage");
  const panel = $("tab-overview");
  panel.classList.toggle("is-active", !overview);
  const stream = $("orchStream");
  const measure = vi.fn(() => 800);
  Object.defineProperty(stream, "scrollHeight", { get: measure });
  const append = vi.spyOn(stream, "append");
  const frames: FrameRequestCallback[] = [];
  const composerState = { attachments: initialAttachments };
  const win = Object.assign(new EventTarget(), {
    composerState,
    requestAnimationFrame: (cb: FrameRequestCallback) => frames.push(cb), innerWidth: width, __fwActiveChatThreadId: overview ? "main" : "existing",
    __fwCloseLeftDrawer: () => $("sidebar").classList.remove("is-open"),
    fwReplySettings: { projectFor: vi.fn(), notify: vi.fn() },
    __fwRecordLocalThreadMessage: vi.fn(),
  });
  const requests: { url: string; body: Record<string, string>; resolve: (data: object) => void; reject: (e: Error) => void }[] = [];
  const fetch = (url: string, init: RequestInit) => new Promise((resolve, reject) => {
    requests.push({ url, body: JSON.parse(String(init.body)), reject,
      resolve: data => resolve({ ok: true, json: async () => data }) });
  });
  // Execute both production event handlers, navigation, stream renderer and requests.
  new Function("window", "$", "fetch", [
    `const pageEl = $("orchPage"), stream = $("orchStream"), orchStream = stream, chip = {};
    const inline = $("composerTextarea"), draft = $("orchDraft"), form = $("orchCompose");
    const demo = false, demoRunning = false, isDockedOrch = true, MAIN_CONSOLE_ID = "main";
    const orchTitleEl = $("orchPageTitle"), titleEl = null, srcTagEl = null;
    let activeThreadId = window.__fwActiveChatThreadId, allThreads = [], activePromptAbort;
    let activeLivePromptId, latestWorkSnapshot, chatPromptId, liveRunning, hasNew;
    const state = window.composerState, apiProfiles = new Map(), localThreadsCache = new Map();
    const ORCH_PAGE = { streamLimit: 100, bottomGap: 20 }, isOrchVisible = () => pageEl.parentElement.classList.contains("is-active");
    const noop = () => {}, renderOptions = noop, refreshOrchLiveStatus = noop, updateGoalClarity = noop;
    const showToast = noop, openPromptConsoleForSubmission = noop, getAskClarify = noop, renderAttachments = noop;
    const getDelegationSummary = noop, resolveComposerSelection = () => ({ provider: "Auto" });
    const setStatus = noop, setOrchSendRunning = noop, createReplyActivityDetails = noop;
    const withMainConsole = rows => rows, renderThreadList = noop, renderSideChatsBar = noop;
    const sidebar = $("sidebar"), backdrop = null, orbitEngine = null, liveData = null;
    const invalidateLiveRenderFingerprints = noop, saveLivePrefs = noop, fwPanelReadsInvalidate = noop;`,
    section("window.switchTab = switchTab;", "function updateOrbitLauncherSummary("),
    section("function setDrawerOpen(open) {", "if (toggleBtn) toggleBtn.addEventListener"),
    section("const FW_PROVIDER_LABELS =", "// --- end Resolved route label"),
    section("function afterSendPaint(work) {", "function setStatus(label, tone"),
    section("function openPage(sending = false) {", "function closePage()"),
    section("function isAdhocRoutingActive()", "const STEER_STATE_WAITING"),
    section('form.addEventListener("submit", async (event) => {\n      event.preventDefault();\n      let message', 'clarify.addEventListener'),
    "const mainConsoleBtn = document.createElement('button');",
    section("function setActiveChatThread(", "mainConsoleBtn.addEventListener("),
    section("async function ensureConversationThread(", "window.__fwEnsureConversationThread = ensureConversationThread;"),
    "window.__fwEnsureConversationThread = ensureConversationThread;",
    section("function stopActivePrompt(", "const onboardingDraft ="),
    section("function removeAttachments(", "function renderAttachments("),
    section('$("composerSendBtn").addEventListener("click"', '$("composerTextarea").addEventListener("input"'),
  ].join("\n"))(win, $, fetch);
  const input = $(overview ? "composerTextarea" : "orchDraft") as HTMLTextAreaElement;
  input.value = initialPrompt;
  const start = performance.now();
  if (overview) $("composerSendBtn").click();
  else $("orchCompose").dispatchEvent(new Event("submit", { cancelable: true }));
  return { input, page, stream, win, requests, measure, append, elapsed: performance.now() - start };
}

for (const width of [390, 1280]) {
  for (const overview of [true, false]) {
    for (const retry of [false, true]) {
      it(`${width}px ${overview ? "Overview" : "Full Chat"} sends immediately, retry=${retry}`, async () => {
        const { input, page, stream, win, requests } = setup(width, overview);
        expect(page.parentElement?.classList.contains("is-active")).toBe(true);
        expect(document.querySelector("#sidebar.is-open") !== null).toBe(width >= 1024);
        expect(input.value).toBe("");
        const row = stream.querySelector('[data-kind="user"]')!;
        expect(row.querySelector(".fw-md")?.textContent).toBe("hello");
        expect(row.textContent).toContain("Working");
        expect(stream.scrollTop).toBe(800);
        input.value = "next draft";
        await vi.waitFor(() => expect(requests[requests.length - 1]?.url).toBe(promptPath));
        const first = requests[requests.length - 1];
        // A new chat's first prompt also creates its thread.
        expect(requests).toHaveLength(1);
        expect(first.body.thread_id).toBe(overview ? undefined : "existing");
        expect(first.body.create_thread).toEqual(overview ? expect.objectContaining({ id: expect.stringMatching(/^thr_/) }) : undefined);
        expect(first.body.prompt).toBe("hello");
        if (retry) {
          first.reject(new Error("unavailable"));
          await vi.waitFor(() => expect(row.textContent).toContain("Send failed"));
          row.querySelector<HTMLButtonElement>(".orch-send-state button")!.click();
          expect(row.textContent).toContain("Working");
          await vi.waitFor(() => expect(requests[requests.length - 1]).not.toBe(first));
          expect(requests[requests.length - 1]?.body.prompt_id).toBe(first.body.prompt_id);
          expect(requests[requests.length - 1]?.body.create_thread).toEqual(first.body.create_thread);
        }
        requests[requests.length - 1].resolve({ ok: true, reply: "done", message_id: "reply" });
        await vi.waitFor(() => expect(row.textContent).toContain("Sent"));
        expect(stream.querySelectorAll('[data-kind="user"]')).toHaveLength(1);
        expect(stream.querySelector('[data-kind="user"]')).toBe(row);
        expect(stream.querySelector('[data-kind="assistant"] .fw-md')?.textContent).toBe("done");
        expect(win.__fwRecordLocalThreadMessage).toHaveBeenCalledTimes(2);
        expect(input.value).toBe("next draft");
      });
    }
  }
}

it("sends a photo without a caption and retries the original upload", async () => {
  const photo = { name: "screen.png", type: "image/png", upload_id: "att-screen.png" };
  const { requests, stream, win } = setup(390, false, "", [photo]);
  await vi.waitFor(() => expect(requests[0]?.url).toBe(promptPath));
  expect(requests[0].body.prompt).toBe("Review the attached files.");
  expect(requests[0].body.attachments).toEqual([expect.objectContaining(photo)]);
  expect(win.composerState.attachments).toEqual([]);
  const nextPhoto = { name: "next.png", type: "image/png", upload_id: "att-next.png" };
  win.composerState.attachments.push(nextPhoto);
  requests[0].reject(new Error("unavailable"));
  const row = stream.querySelector('[data-kind="user"]')!;
  await vi.waitFor(() => expect(row.textContent).toContain("Send failed"));
  row.querySelector<HTMLButtonElement>(".orch-send-state button")!.click();
  await vi.waitFor(() => expect(requests[1]?.url).toBe(promptPath));
  expect(requests[1].body.attachments).toEqual([expect.objectContaining(photo)]);
  requests[1].resolve({ ok: true, reply: "done" });
  await vi.waitFor(() => expect(row.textContent).toContain("Sent"));
  expect(win.composerState.attachments).toEqual([nextPhoto]);
});

it("retries a new chat without losing the prompt or sending to the console", async () => {
  const { stream, requests } = setup(390, true);
  const row = stream.querySelector('[data-kind="user"]')!;
  await vi.waitFor(() => expect(requests[0]?.url).toBe(promptPath));
  requests[0].reject(new Error("unavailable"));
  await vi.waitFor(() => expect(row.textContent).toContain("Send failed"));
  row.querySelector<HTMLButtonElement>(".orch-send-state button")!.click();
  await vi.waitFor(() => expect(requests[1]?.url).toBe(promptPath));
  expect(requests[1].body.prompt).toBe("hello");
  expect(requests[1].body.prompt_id).toBe(requests[0].body.prompt_id);
  expect(requests[1].body.create_thread).toEqual(requests[0].body.create_thread);
  expect(requests[1].body.thread_id).toBeUndefined();
  requests[1].resolve({ ok: true, reply: "done" });
  await vi.waitFor(() => expect(row.textContent).toContain("Sent"));
  expect(stream.querySelectorAll('[data-kind="user"]')).toHaveLength(1);
});

for (const overview of [true, false]) {
  it(`commits one row before network completion in ${overview ? "Overview" : "Full Chat"}`, () => {
    const samples = Array.from({ length: 15 }, () => setup(390, overview));
    const times = samples.map(s => s.elapsed).sort((a, b) => a - b);
    console.info("Synchronous send median (ms)", times[7], "scroll measurements", samples[0].measure.mock.calls.length);
    expect(times[7]).toBeLessThan(16);
    for (const { append, measure, requests } of samples) {
      expect(append).toHaveBeenCalledTimes(1);
      expect(measure).toHaveBeenCalledTimes(1);
      expect(requests).toEqual([]);
    }
  });
}

