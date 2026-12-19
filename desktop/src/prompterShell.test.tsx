import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

import { App } from "./App";
import { OrchestratorPage } from "./components/orchestrator-page";
import { escapeAction, formatStatusPill } from "./components/orchestrator-page/orchestratorPageModel";
import { DEMO_SNAPSHOT } from "./demo";
import {
  PROMPTER_CLOSED, PROMPTER_MODEL_UNKNOWN, closePrompter, formatDaemonError, openPrompter, prompterLive,
  prompterSendHandler, prompterStateFromSnapshot, selectViewClosingPrompter, sendPromptToDaemonThread,
  createStreamSelector, threadMessagesToStreamEntries, togglePrompter,
  type DaemonClientDeps,
} from "./prompterShell";
import type { AppendThreadMessageRequest, DaemonThreadRecord, HarnessPromptResponse } from "./daemonApi";

describe("prompter shell state", () => {
  it("reuses unchanged stream rows across parent renders and replaces deltas and completed replies", () => {
    const select = createStreamSelector();
    const thread: DaemonThreadRecord = {
      id: "thr-1", title: "Chat", provider: "claude", model: "sonnet",
      created_at: "2026-12-07T18:00:00Z", updated_at: "2026-12-07T18:01:00Z",
      messages: [
        { id: "a", role: "assistant", content: "Done", created_at: "2026-12-07T18:00:00Z", rag_trace: { engine: "local" } },
        { id: "b", role: "assistant", content: "B", created_at: "2026-12-07T18:01:00Z" },
      ],
    };
    const first = select(thread, [], { b: "Be", c: "Other" });
    const next = select({ ...thread }, [], { b: "Better", c: "Other" });
    expect(next[0]).toBe(first[0]);
    expect(next[1]).not.toBe(first[1]);
    expect(next[1]).toMatchObject({ text: "Better", streaming: true });
    expect(next[2]).toBe(first[2]);
    const completed = { ...thread.messages[1], content: "Better", finish_reason: "stop" };
    const final = select({ ...thread, messages: [thread.messages[0], completed] }, [], { c: "Other" });
    expect(final[0]).toBe(first[0]);
    expect(final[1]).not.toBe(next[1]);
    expect(final[1]).toMatchObject({ text: "Better", streaming: false, finishReason: "stop" });
    expect(select({ ...thread, id: "another" }, [])[0]).not.toBe(first[0]);
  });

  it("opens and closes, preserving the underlying view (separate state)", () => {
    const o = openPrompter();
    expect(o.open).toBe(true);
    expect(closePrompter().open).toBe(false);
    expect(togglePrompter(PROMPTER_CLOSED).open).toBe(true);
    expect(togglePrompter(o).open).toBe(false);
  });

  it("unknown model/context render as n/a, never 0", () => {
    const st = prompterStateFromSnapshot(DEMO_SNAPSHOT, true);
    expect(st.model).toBe(PROMPTER_MODEL_UNKNOWN);
    expect(st.ctxPct).toBeUndefined();
    const pill = formatStatusPill(st);
    expect(pill).toContain("ctx n/a");
    expect(pill).not.toMatch(/ctx 0%/);
    expect(prompterStateFromSnapshot(null, true).status).toBe("idle");
  });

  it("never shows running when not live", () => {
    const run = { ...DEMO_SNAPSHOT, level: "OK" } as typeof DEMO_SNAPSHOT;
    expect(prompterStateFromSnapshot(run, true).status).toBe("running");
    expect(prompterStateFromSnapshot(run, false).status).toBe("idle");
    expect(formatStatusPill(prompterStateFromSnapshot(run, false))).not.toContain("running");
  });

  it("is read-only when disconnected or when no handler is wired", () => {
    const h = vi.fn(async () => ({ accepted: true }));
    expect(prompterSendHandler(h, false)).toBeUndefined();
    expect(prompterSendHandler(undefined, true)).toBeUndefined();
    expect(prompterSendHandler(h, true)).toBe(h);
  });

  it("live->disconnected fails closed even with sticky live source and non-null conn", () => {
    const h = vi.fn(async () => ({ accepted: true }));
    const source = { kind: "live" };
    expect(prompterSendHandler(h, prompterLive(source, { live: true }))).toBe(h);
    expect(prompterSendHandler(h, prompterLive(source, { live: false }))).toBeUndefined();
    expect(prompterSendHandler(h, prompterLive(source, null))).toBeUndefined();
    expect(prompterSendHandler(h, prompterLive({ kind: "demo" }, { live: true }))).toBeUndefined();
    expect(prompterSendHandler(h, prompterLive(null, { live: true }))).toBeUndefined();
  });

  it("selecting a nav tab closes the Prompter and sets the view", () => {
    const r = selectViewClosingPrompter(openPrompter(), "providers");
    expect(r.prompter.open).toBe(false);
    expect(r.view).toBe("providers");
  });

  it("read-only menu state never makes Escape close a menu", () => {
    expect(escapeAction(true && !true)).toBe("back");
    expect(escapeAction(true && !false)).toBe("close-menu");
  });

  it("renders read-only page (no handler) with Send disabled and a back control", () => {
    const html = renderToStaticMarkup(
      <OrchestratorPage state={prompterStateFromSnapshot(null, false)} entries={[]} onSendPrompt={prompterSendHandler(undefined, false)} onBack={() => {}} disableEscape viewportWidthPx={1000} />,
    );
    expect(html).toContain("ctx n/a");
    expect(html).toContain("← Back");
    expect(html).toMatch(/<button[^>]*class="orch-send"[^>]*disabled/);
  });

  it("real <App /> renders the Prompter toggle closed (aria-pressed=false) with the underlying view visible", () => {
    const html = renderToStaticMarkup(<App />);
    expect(html).toMatch(/class="nav-item prompter-open"[^>]*aria-pressed="false"/);
    expect(html).not.toContain("prompter-host");
  });

  it("formatDaemonError returns safe next-action guidance and never leaks raw upstream text", () => {
    const rawUpstream = "UPSTREAM_502_HTML_SECRET_TOKEN";
    expect(
      formatDaemonError(
        { code: "http_error", daemon_code: "harness_busy", next_action: "wait", message: rawUpstream },
        "Fallback.",
      ),
    ).toContain("Wait a moment");
    expect(
      formatDaemonError(
        { code: "http_error", daemon_code: "missing_credential", next_action: "configure", message: rawUpstream },
        "Fallback.",
      ),
    ).toContain("Settings");
    expect(
      formatDaemonError(
        { code: "http_error", daemon_code: "upstream_timeout", next_action: "verify_outcome", message: rawUpstream },
        "Fallback.",
      ),
    ).toContain("avoid duplicates");
    const unknownMsg = formatDaemonError(
      { code: "http_error", daemon_code: rawUpstream, next_action: "check_status", message: rawUpstream },
      "Prompt failed; check daemon connection.",
    );
    expect(unknownMsg).not.toContain(rawUpstream);
    expect(unknownMsg).toContain("Check");
  });

  it("sendPromptToDaemonThread performs zero automatic duplicate submissions on prompt failure", async () => {
    const thread: DaemonThreadRecord = {
      id: "thr_1",
      title: "T",
      provider: "claude",
      model: "claude-sonnet-4-6",
      created_at: "2026-12-07T00:00:00Z",
      updated_at: "2026-12-07T00:00:00Z",
      messages: [],
    };
    const harnessPrompt = vi.fn().mockRejectedValue({
      code: "http_error",
      daemon_code: "upstream_timeout",
      next_action: "verify_outcome",
      message: "timed out",
    });
    const deps: DaemonClientDeps = {
      listThreads: vi.fn(),
      listDelegates: vi.fn(),
      createThread: vi.fn(),
      getThread: vi.fn(),
      appendMessage: vi.fn().mockResolvedValue({
        message: { id: "m1", role: "user", content: "hi", created_at: "2026-12-07T00:00:01Z" },
        thread,
      }),
      createDelegate: vi.fn(),
      getDelegate: vi.fn(),
      cancelDelegate: vi.fn(),
      harnessPrompt,
    };

    await expect(
      sendPromptToDaemonThread(
        { thread, request: { text: "hi", clarify: false, delegate: { mode: "off", streams: "auto" } } },
        deps,
      ),
    ).rejects.toMatchObject({ next_action: "verify_outcome", daemon_code: "upstream_timeout" });
    expect(harnessPrompt).toHaveBeenCalledTimes(1);
  });

  it("length-stopped reply persists one durable partial marker, exact text after reload, unchanged usage, zero repeats; stop control has none", async () => {
    const makeStoreDeps = (reply: HarnessPromptResponse) => {
      const persisted: DaemonThreadRecord = {
        id: "thr_partial",
        title: "Partial test",
        provider: "bonsai",
        model: "qwen",
        created_at: "2026-12-07T19:30:00Z",
        updated_at: "2026-12-07T19:30:00Z",
        messages: [],
      };
      const appendCalls: AppendThreadMessageRequest[] = [];
      const harnessPrompt = vi.fn(async () => reply);
      const deps: DaemonClientDeps = {
        listThreads: vi.fn(async () => [structuredClone(persisted)]),
        listDelegates: vi.fn(async () => []),
        createThread: vi.fn(),
        getThread: vi.fn(async () => structuredClone(persisted)),
        appendMessage: vi.fn(async (_id, payload) => {
          appendCalls.push(payload);
          const msg = {
            id: `msg_${persisted.messages.length + 1}`,
            role: payload.role,
            content: payload.content,
            created_at: "2026-12-07T19:30:01Z",
            ...(payload.finish_reason !== undefined ? { finish_reason: payload.finish_reason } : {}),
            ...(payload.partial !== undefined ? { partial: payload.partial } : {}),
          };
          persisted.messages.push(msg);
          return { message: structuredClone(msg), thread: structuredClone(persisted) };
        }),
        createDelegate: vi.fn(),
        getDelegate: vi.fn(),
        cancelDelegate: vi.fn(),
        harnessPrompt,
      };
      return { deps, harnessPrompt, appendCalls };
    };

    const lengthUsage = { prompt_tokens: 12, completion_tokens: 50, total_tokens: 62 };
    const lengthFixture: HarnessPromptResponse = {
      request_id: "req-len",
      target: "bonsai",
      model: "qwen",
      content: "Cut off mid-sentence",
      finish_reason: "length",
      usage: lengthUsage,
      elapsed_ms: 42,
    };
    const partialRun = makeStoreDeps(lengthFixture);
    const partialRes = await sendPromptToDaemonThread(
      {
        thread: await partialRun.deps.getThread("thr_partial"),
        request: { text: "Write a long story", clarify: false, delegate: { mode: "off", streams: "auto" } },
      },
      partialRun.deps,
    );

    expect(partialRun.harnessPrompt).toHaveBeenCalledTimes(1);
    expect(partialRes.reply?.usage).toEqual(lengthUsage);
    expect(partialRun.appendCalls[1]).toEqual({
      role: "assistant",
      content: "Cut off mid-sentence",
      finish_reason: "length",
      partial: true,
    });

    const reloadedPartial = await partialRun.deps.getThread("thr_partial");
    const partialEntries = threadMessagesToStreamEntries(reloadedPartial);
    const assistantPartialEntry = partialEntries.find((e) => e.kind === "orchestrator");
    expect(assistantPartialEntry?.text).toBe("Cut off mid-sentence");
    expect(assistantPartialEntry?.partial).toBe(true);
    expect(assistantPartialEntry?.finishReason).toBe("length");

    const partialHtml = renderToStaticMarkup(
      <OrchestratorPage
        state={prompterStateFromSnapshot(DEMO_SNAPSHOT, true)}
        entries={partialEntries}
        onSendPrompt={async () => ({ accepted: true })}
        viewportWidthPx={1200}
      />,
    );
    expect(partialHtml).toContain("Cut off mid-sentence");
    expect(partialHtml.match(/Partial \(token limit reached\)/g)).toHaveLength(1);

    // Ordinary stop control has no partial marker.
    const stopFixture: HarnessPromptResponse = {
      request_id: "req-stop",
      target: "bonsai",
      model: "qwen",
      content: "Complete reply.",
      finish_reason: "stop",
      usage: { prompt_tokens: 10, completion_tokens: 4, total_tokens: 14 },
      elapsed_ms: 15,
    };
    const stopRun = makeStoreDeps(stopFixture);
    await sendPromptToDaemonThread(
      {
        thread: await stopRun.deps.getThread("thr_partial"),
        request: { text: "Say hi", clarify: false, delegate: { mode: "off", streams: "auto" } },
      },
      stopRun.deps,
    );

    expect(stopRun.harnessPrompt).toHaveBeenCalledTimes(1);
    expect(stopRun.appendCalls[1]).toEqual({
      role: "assistant",
      content: "Complete reply.",
      finish_reason: "stop",
    });

    const reloadedStop = await stopRun.deps.getThread("thr_partial");
    const stopEntries = threadMessagesToStreamEntries(reloadedStop);
    const assistantStopEntry = stopEntries.find((e) => e.kind === "orchestrator");
    expect(assistantStopEntry?.partial).toBeUndefined();

    const stopHtml = renderToStaticMarkup(
      <OrchestratorPage
        state={prompterStateFromSnapshot(DEMO_SNAPSHOT, true)}
        entries={stopEntries}
        onSendPrompt={async () => ({ accepted: true })}
        viewportWidthPx={1200}
      />,
    );
    expect(stopHtml).toContain("Complete reply.");
    expect(stopHtml).not.toContain("Partial (token limit reached)");
  });
});

it("honors a thread pin despite stale always and reuses the daemon key on receipt failure", async () => {
  const thread = { id: "parent", title: "Main", provider: "codex", model: "auto",
    created_at: "", updated_at: "", messages: [] };
  const webPrompt = vi.fn().mockResolvedValue({ ok: true, replayed: true, run_id: "worker", reply: "Run worker" });
  const appendMessage = vi.fn().mockResolvedValue({ thread });
  const deps: DaemonClientDeps = {
    listThreads: vi.fn(), listDelegates: vi.fn(), createThread: vi.fn(), getThread: vi.fn().mockResolvedValue(thread),
    appendMessage, getDelegate: vi.fn(), cancelDelegate: vi.fn(), webPrompt, createDelegate: vi.fn(),
    harnessPrompt: vi.fn().mockResolvedValue({ content: "inline" }),
  };
  const request = { text: "Summarize", clarify: false, delegate: { mode: "smart", streams: "auto", always: true } } as const;
  await sendPromptToDaemonThread({ thread, request }, deps);
  expect(deps.harnessPrompt).toHaveBeenCalledWith(expect.objectContaining({ target: "codex" }));
  expect(webPrompt).not.toHaveBeenCalled();
  thread.provider = "auto";
  appendMessage.mockRejectedValueOnce(new Error("receipt failed"));
  const send = () => sendPromptToDaemonThread({ thread, request: { ...request,
    delegate: { ...request.delegate, always: false } } }, deps);
  await expect(send()).rejects.toThrow("receipt failed");
  await send();
  const first = webPrompt.mock.calls[0][0];
  expect(first).toMatchObject({ thread_id: "parent", record_in_thread: true, client_request_id: expect.any(String) });
  expect(first).not.toHaveProperty("provider");
  expect(webPrompt.mock.calls[1][0]).toEqual(first);
  expect(appendMessage).toHaveBeenLastCalledWith(thread.id, {
    id: first.client_request_id, role: "assistant", content: "Run worker",
  });
  expect(deps.createDelegate).not.toHaveBeenCalled();
  await send();
  expect(webPrompt.mock.calls[2][0].client_request_id).not.toBe(first.client_request_id);
});

it.each(["auto", "unavailable"])("keeps the harness send when default effort is %s", async (mode) => {
  const thread = { id: "pinned", title: "Pinned", provider: "codex", model: "auto",
    created_at: "", updated_at: "", messages: [] };
  const deps: DaemonClientDeps = {
    listThreads: vi.fn(), listDelegates: vi.fn(), createThread: vi.fn(), getThread: vi.fn(),
    appendMessage: vi.fn().mockResolvedValue({ thread }), getDelegate: vi.fn(), cancelDelegate: vi.fn(),
    webPrompt: vi.fn(), createDelegate: vi.fn(), harnessPrompt: vi.fn().mockResolvedValue({ content: "ok" }),
    providerDefaults: mode === "auto" ? vi.fn().mockResolvedValue({ model: "gpt-6-luna", effort: "auto" })
      : vi.fn().mockRejectedValue(new Error("toggles unavailable")),
  };
  const request = { text: "Review", clarify: false, delegate: { mode: "off", streams: "auto" } } as const;
  await sendPromptToDaemonThread({ thread, request }, deps);
  expect(deps.providerDefaults).toHaveBeenCalledWith("codex");
  expect(deps.harnessPrompt).toHaveBeenCalledWith(expect.objectContaining({
    target: "codex", ...(mode === "auto" && { model: "gpt-6-luna" }),
  }));
  expect(deps.webPrompt).not.toHaveBeenCalled();
});

it("sends daemon defaults and prioritizes thread model and effort on recorded turns", async () => {
  const thread = { id: "pinned", title: "Pinned", provider: "codex", model: "auto",
    created_at: "", updated_at: "", messages: [] };
  const webPrompt = vi.fn().mockResolvedValue({ ok: true });
  const deps: DaemonClientDeps = {
    listThreads: vi.fn(), listDelegates: vi.fn(), createThread: vi.fn(), getThread: vi.fn().mockResolvedValue(thread),
    appendMessage: vi.fn(), getDelegate: vi.fn(), cancelDelegate: vi.fn(), webPrompt, createDelegate: vi.fn(),
    harnessPrompt: vi.fn(), providerDefaults: vi.fn().mockResolvedValue({ model: "gpt-6-luna", effort: "medium" }),
  };
  const request = { text: "Review", clarify: false, delegate: { mode: "off", streams: "auto" } } as const;
  await sendPromptToDaemonThread({ thread, request }, deps);
  expect(deps.providerDefaults).toHaveBeenCalledWith("codex");
  expect(webPrompt.mock.calls[0][0]).toMatchObject({ thread_id: "pinned", model: "gpt-6-luna", effort: "medium" });
  await sendPromptToDaemonThread({ thread: { ...thread, model: "gpt-6.2-sol", effort: "high" }, request }, deps);
  expect(webPrompt.mock.calls[1][0]).toMatchObject({ model: "gpt-6.2-sol", effort: "high" });
  expect(deps.harnessPrompt).not.toHaveBeenCalled();
});
