import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  LiveChatComposerPanel,
  LiveChatComposerView,
  type LiveChatComposerPanelProps,
  type LiveChatComposerViewProps,
} from "./LiveChatComposerPanel";
import type {
  ChatSendRequest,
  ClearHandoffResponse,
  ToolCallCard,
  ToolDecisionHandler,
} from "./types";
import { useLiveChatComposer } from "./useLiveChatComposer";

let root: Root | undefined;

afterEach(async () => {
  await act(() => root?.unmount());
  root = undefined;
  vi.unstubAllGlobals();
});

function mountComposer() {
  // The probe renders no DOM nodes. React still runs the real reducer, effects, and keyed updates.
  const document = new EventTarget();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("document", document);
  vi.stubGlobal("window", { document, HTMLIFrameElement: class {} });
  const container = Object.assign(new EventTarget(), {
    nodeType: 1,
    tagName: "DIV",
    namespaceURI: "http://www.w3.org/1999/xhtml",
    ownerDocument: document,
  });
  root = createRoot(container as unknown as Element);
  let view: LiveChatComposerViewProps;

  function Probe(props: LiveChatComposerPanelProps) {
    view = useLiveChatComposer(props);
    return null;
  }

  return {
    render: (props: LiveChatComposerPanelProps) => act(() => {
      root!.render(<Probe key={LiveChatComposerPanel(props).key} {...props} />);
    }),
    unmount: () => act(() => {
      root!.unmount();
      root = undefined;
    }),
    get view() { return view; },
    button: (label: string) => {
      const html = renderToStaticMarkup(<LiveChatComposerView {...view} />);
      const button = html.match(new RegExp(`<button[^>]*>${label}</button>`))?.[0];
      expect(button).toBeDefined();
      return button;
    },
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

function streamHost() {
  const requests: ChatSendRequest[] = [];
  const unsubscribe = vi.fn();
  const onSend = vi.fn((request: ChatSendRequest) => new Promise<void>((resolve) => {
    requests.push(request);
    request.signal.addEventListener("abort", () => {
      unsubscribe(request.runId);
      resolve();
    }, { once: true });
  }));
  return { requests, onSend, unsubscribe };
}

const pendingTool: ToolCallCard = {
  id: "tool-1",
  toolName: "edit_file",
  summary: "Edit a draft",
  kind: "approval",
  status: "pending_approval",
};

describe("Live chat host lifecycle", () => {
  it("accepts events only for the active thread, run and message, and cleans up on completion", async () => {
    const composer = mountComposer();
    const host = streamHost();
    await composer.render({ threadId: "thread-1", initialState: { draft: "A prompt" }, onSend: host.onSend });
    await act(async () => { composer.view.onSend!(); });
    const run = host.requests[0]!;
    expect(run.prompt).toBe("A prompt");
    expect(composer.view.state.streamingRunId).toBe(run.runId);
    expect(composer.view.state.messages[1]?.id).toBe(run.messageId);

    await act(async () => {
      run.onStreamEvent({ ...run, threadId: "other", type: "chunk", chunk: "wrong thread" });
      run.onStreamEvent({ ...run, runId: "older-run", type: "chunk", chunk: "wrong run" });
      run.onStreamEvent({ ...run, messageId: "other-message", type: "complete" });
      run.onStreamEvent({ ...run, type: "chunk", chunk: "actual chunk" });
    });
    expect(composer.view.state.streamingRunId).toBe(run.runId);
    expect(composer.view.state.messages[1]?.text).toBe("actual chunk");

    await act(async () => {
      run.onStreamEvent({ ...run, type: "complete" });
      run.onStreamEvent({ ...run, type: "chunk", chunk: " too late" });
    });
    expect(composer.view.state.streamingRunId).toBeNull();
    expect(composer.view.state.messages[1]).toMatchObject({ text: "actual chunk", streaming: false });
    expect(host.unsubscribe.mock.calls).toEqual([[run.runId]]);
  });

  it("aborts on cancel, thread switch, and unmount and ignores events from disposed runs", async () => {
    const composer = mountComposer();
    const host = streamHost();
    const onCancelRun = vi.fn();
    const props = { threadId: "first", initialState: { draft: "First prompt" }, onSend: host.onSend, onCancelRun };
    await composer.render(props);
    await act(async () => { composer.view.onSend!(); });
    const cancelled = host.requests[0]!;
    await act(async () => { composer.view.onCancelRun!(); });
    expect(cancelled.signal.aborted).toBe(true);
    expect(onCancelRun.mock.calls).toEqual([[cancelled.runId]]);
    expect(composer.view.state.streamingRunId).toBeNull();

    await act(() => composer.view.dispatch({ type: "SET_DRAFT", draft: "Second prompt" }));
    await act(async () => { composer.view.onSend!(); });
    const oldThread = host.requests[1]!;
    await act(async () => {
      cancelled.onStreamEvent({ ...oldThread, type: "error", error: "late error" });
    });
    expect(composer.view.state.streamingRunId).toBe(oldThread.runId);
    expect(composer.view.state.error).toBeNull();

    await composer.render({ ...props, threadId: "second", initialState: { draft: "New thread draft" } });
    expect(oldThread.signal.aborted).toBe(true);
    expect(composer.view.state).toMatchObject({
      threadId: "second", streamingRunId: null, messages: [], draft: "New thread draft",
    });
    await act(async () => { composer.view.onSend!(); });
    const newThread = host.requests[2]!;
    await act(async () => { oldThread.onStreamEvent({ ...newThread, type: "complete" }); });
    expect(composer.view.state.streamingRunId).toBe(newThread.runId);
    await composer.unmount();
    expect(newThread.signal.aborted).toBe(true);
    expect(host.unsubscribe.mock.calls).toEqual([[cancelled.runId], [oldThread.runId], [newThread.runId]]);
  });

  it("keeps drafts without transport and handles EOF, transport rejection, and scoped errors", async () => {
    const composer = mountComposer();
    const props = { threadId: "draft-thread", initialState: { draft: "Keep this draft" } };
    await composer.render(props);
    expect(composer.button("Send")).toContain("disabled");
    expect(composer.view.onSend).toBeUndefined();
    expect(composer.view.state).toMatchObject({ draft: "Keep this draft", streamingRunId: null, messages: [] });
    expect(renderToStaticMarkup(<LiveChatComposerView {...composer.view} />)).toContain("Live sending is unavailable");

    const onSend = vi.fn<(request: ChatSendRequest) => Promise<void>>()
      .mockResolvedValueOnce(undefined)
      .mockRejectedValueOnce(new Error("Host unavailable"))
      .mockImplementationOnce(async (run) => {
        run.onStreamEvent({ ...run, type: "error", error: "Run failed" });
      });
    await composer.render({ ...props, onSend });
    await act(async () => { composer.view.onSend!(); });
    expect(composer.view.state.streamingRunId).toBeNull();
    expect(onSend.mock.calls[0]?.[0].signal.aborted).toBe(true);

    await act(() => composer.view.dispatch({ type: "SET_DRAFT", draft: "Retry" }));
    await act(async () => { composer.view.onSend!(); });
    expect(composer.view.state).toMatchObject({ streamingRunId: null, error: "Host unavailable" });
    await act(() => composer.view.dispatch({ type: "SET_DRAFT", draft: "Retry again" }));
    await act(async () => { composer.view.onSend!(); });
    expect(composer.view.state).toMatchObject({ streamingRunId: null, error: "Run failed" });
  });

  it.each(["approved", "rejected"] as const)("waits for one host acknowledgment before showing %s", async (decision) => {
    const composer = mountComposer();
    const host = streamHost();
    const ack = deferred<{ acknowledged: true }>();
    const decide = vi.fn<ToolDecisionHandler>(() => ack.promise);
    const props = {
      threadId: "decision-thread",
      initialState: { draft: "Review proposed tool calls" },
      onSend: host.onSend,
      onApproveTool: decide,
      onRejectTool: decide,
    };
    await composer.render(props);
    await act(async () => { composer.view.onSend!(); });
    const run = host.requests[0]!;
    await act(async () => { run.onStreamEvent({ ...run, type: "tool_call", card: pendingTool }); });
    const requestDecision = decision === "approved" ? composer.view.onApproveTool! : composer.view.onRejectTool!;
    await act(async () => {
      requestDecision(run.messageId, pendingTool.id);
      composer.view.onRejectTool!(run.messageId, pendingTool.id);
    });
    expect(decide.mock.calls).toEqual([[{ threadId: run.threadId, runId: run.runId, toolCallId: pendingTool.id }]]);
    expect(composer.button("Approve")).toContain("disabled");
    expect(composer.button("Reject")).toContain("disabled");
    expect(composer.view.state.messages[1]?.toolCalls?.[0]?.status).toBe("pending_approval");
    await act(async () => {
      run.onStreamEvent({ ...run, type: "tool_call", card: { ...pendingTool, status: decision } });
    });
    expect(composer.view.state.messages[1]?.toolCalls?.[0]?.status).toBe("pending_approval");

    await act(async () => { ack.resolve({ acknowledged: true }); });
    expect(composer.view.state.messages[1]?.toolCalls?.[0]?.status).toBe(decision);
    await act(async () => {
      run.onStreamEvent({ ...run, type: "tool_call", card: pendingTool });
      requestDecision(run.messageId, pendingTool.id);
    });
    expect(decide).toHaveBeenCalledTimes(1);
    expect(composer.view.state.messages[1]?.toolCalls?.[0]?.status).toBe(decision);
  });

  it("fails closed without a decision handler or if the host rejects the request", async () => {
    const composer = mountComposer();
    const host = streamHost();
    const props = { threadId: "tools", initialState: { draft: "Inspect tool request" }, onSend: host.onSend };
    await composer.render(props);
    await act(async () => { composer.view.onSend!(); });
    const run = host.requests[0]!;
    await act(async () => { run.onStreamEvent({ ...run, type: "tool_call", card: pendingTool }); });
    expect(composer.button("Approve")).toContain("disabled");
    expect(composer.button("Reject")).toContain("disabled");
    expect(composer.view.onApproveTool).toBeUndefined();
    expect(composer.view.onRejectTool).toBeUndefined();

    const approve = vi.fn<ToolDecisionHandler>().mockRejectedValue(new Error("Host denied authorization"));
    await composer.render({ ...props, onApproveTool: approve });
    await act(async () => { composer.view.onApproveTool!(run.messageId, pendingTool.id); });
    expect(composer.view.state.messages[1]?.toolCalls?.[0]?.status).toBe("pending_approval");
    expect(composer.view.state.error).toBe("Host denied authorization");
    expect(renderToStaticMarkup(<LiveChatComposerView {...composer.view} />)).toMatch(
      /role="alert"[^>]*>Host denied authorization/,
    );
    expect(composer.button("Approve")).not.toContain("disabled");
    expect(composer.button("Reject")).toContain("disabled");
  });

  it("ignores decisions resolving after cancellation and applies acknowledgments after normal completion", async () => {
    const composer = mountComposer();
    const host = streamHost();
    const cancelledAck = deferred<{ acknowledged: true }>();
    const completedAck = deferred<{ acknowledged: true }>();
    const approve = vi.fn<ToolDecisionHandler>()
      .mockReturnValueOnce(cancelledAck.promise)
      .mockReturnValueOnce(completedAck.promise);
    await composer.render({
      threadId: "tools", initialState: { draft: "First run" }, onSend: host.onSend, onApproveTool: approve,
    });
    for (const terminal of ["cancel", "complete"] as const) {
      await act(async () => { composer.view.onSend!(); });
      const run = host.requests[host.requests.length - 1]!;
      await act(async () => { run.onStreamEvent({ ...run, type: "tool_call", card: pendingTool }); });
      await act(async () => { composer.view.onApproveTool!(run.messageId, pendingTool.id); });
      await act(async () => {
        if (terminal === "cancel") composer.view.onCancelRun!();
        else run.onStreamEvent({ ...run, type: "complete" });
      });
      const ack = terminal === "cancel" ? cancelledAck : completedAck;
      await act(async () => { ack.resolve({ acknowledged: true }); });
      const message = composer.view.state.messages.find(({ id }) => id === run.messageId);
      expect(message?.toolCalls?.[0]?.status).toBe(terminal === "cancel" ? "pending_approval" : "approved");
      await act(() => composer.view.dispatch({ type: "SET_DRAFT", draft: "Second run" }));
    }
  });

  it("enables Clear only with a host route and an idle run, and clears the current thread", async () => {
    const composer = mountComposer();
    const host = streamHost();
    const first = { threadId: "old-thread", initialState: { draft: "Old draft" }, onSend: host.onSend };
    await composer.render(first);
    expect(composer.button("Clear with Handoff")).toContain("disabled");
    expect(composer.view.onClearWithHandoff).toBeUndefined();

    const fetchImpl = vi.fn<typeof fetch>().mockImplementation(async () => new Response(
      JSON.stringify({ handoff_summary: "Current thread handoff" }), { status: 200 },
    ));
    await composer.render({ ...first, apiOptions: { fetchImpl } });
    expect(composer.button("Clear with Handoff")).not.toContain("disabled");
    await act(async () => { composer.view.onSend!(); });
    expect(composer.button("Clear with Handoff")).toContain("disabled");
    await act(async () => { composer.view.onClearWithHandoff!(); });
    expect(fetchImpl).not.toHaveBeenCalled();

    await composer.render({ threadId: "new-thread", apiOptions: { fetchImpl } });
    expect(composer.button("Clear with Handoff")).not.toContain("disabled");
    expect(composer.view.state).toMatchObject({
      threadId: "new-thread", draft: "", messages: [], streamingRunId: null,
    });
    await act(async () => { composer.view.onClearWithHandoff!(); });
    expect(fetchImpl).toHaveBeenCalledExactlyOnceWith("/v1/threads/new-thread/clear", expect.objectContaining({ method: "POST" }));
    expect(composer.view.state.messages[0]?.text).toContain("Current thread handoff");
  });

  it("keeps stale clear responses out of the newly selected thread", async () => {
    const composer = mountComposer();
    const oldClear = deferred<ClearHandoffResponse>();
    const clear = vi.fn(() => oldClear.promise);
    await composer.render({ threadId: "old", onClearWithHandoff: clear });
    await act(async () => { composer.view.onClearWithHandoff!(); });
    expect(clear).toHaveBeenCalledExactlyOnceWith("old");
    expect(composer.button("Clearing…")).toContain("disabled");
    await composer.render({ threadId: "new", initialState: { draft: "New draft" } });
    await act(async () => { oldClear.resolve({ threadId: "old", handoffSummary: "Old summary" }); });
    expect(composer.view.state).toMatchObject({ threadId: "new", draft: "New draft", messages: [] });
    expect(composer.button("Clear with Handoff")).toContain("disabled");
  });

  it("keeps run active and Clear disabled during pending cancellation and after failed cancellation, enabling Clear only after host confirms idle", async () => {
    const composer = mountComposer();
    const host = streamHost();
    const firstCancel = deferred<void>();
    const secondCancel = deferred<void>();
    const onCancelRun = vi.fn<(runId: string) => Promise<void>>()
      .mockReturnValueOnce(firstCancel.promise)
      .mockReturnValueOnce(secondCancel.promise);
    const onClearWithHandoff = vi.fn(async (threadId: string): Promise<ClearHandoffResponse> => ({
      threadId,
      handoffSummary: "Cleared after host-confirmed stop",
      usedTokens: 0,
    }));

    await composer.render({
      threadId: "cancel-thread",
      initialState: { draft: "Long running task" },
      onSend: host.onSend,
      onCancelRun,
      onClearWithHandoff,
    });

    await act(async () => { composer.view.onSend!(); });
    const run = host.requests[0]!;
    expect(composer.view.state.streamingRunId).toBe(run.runId);
    expect(composer.button("Clear with Handoff")).toContain("disabled");

    // 1. Trigger stop -> cancellation is pending; run must NOT be marked idle yet and Clear stays disabled
    await act(async () => { composer.view.onCancelRun!(); });
    expect(onCancelRun).toHaveBeenCalledTimes(1);
    expect(onCancelRun).toHaveBeenCalledWith(run.runId);
    expect(composer.view.state.streamingRunId).toBe(run.runId);
    expect(composer.view.cancellingRun).toBe(true);
    expect(run.signal.aborted).toBe(false);
    expect(composer.button("Stopping…")).toContain("disabled");
    expect(composer.button("Clear with Handoff")).toContain("disabled");
    await act(async () => { composer.view.onClearWithHandoff!(); });
    expect(onClearWithHandoff).not.toHaveBeenCalled();

    // 2. Host cancellation fails -> run STILL active, Clear STILL disabled, Stop re-enables for retry
    await act(async () => { firstCancel.reject(new Error("Host failed to stop run")); });
    expect(composer.view.state.streamingRunId).toBe(run.runId);
    expect(composer.view.cancellingRun).toBe(false);
    expect(composer.view.state.error).toBe("Host failed to stop run");
    expect(run.signal.aborted).toBe(false);
    expect(composer.button("Stop / Cancel Run")).not.toContain("disabled");
    expect(composer.button("Clear with Handoff")).toContain("disabled");
    await act(async () => { composer.view.onClearWithHandoff!(); });
    expect(onClearWithHandoff).not.toHaveBeenCalled();

    // 3. Retry cancellation -> still disabled while pending, then enables Clear once host confirms idle
    await act(async () => { composer.view.onCancelRun!(); });
    expect(onCancelRun).toHaveBeenCalledTimes(2);
    expect(composer.view.state.streamingRunId).toBe(run.runId);
    expect(composer.button("Clear with Handoff")).toContain("disabled");

    await act(async () => { secondCancel.resolve(); });
    expect(composer.view.state.streamingRunId).toBeNull();
    expect(composer.view.cancellingRun).toBe(false);
    expect(run.signal.aborted).toBe(true);
    expect(composer.button("Clear with Handoff")).not.toContain("disabled");

    await act(async () => { composer.view.onClearWithHandoff!(); });
    expect(onClearWithHandoff).toHaveBeenCalledExactlyOnceWith("cancel-thread");
    expect(composer.view.state.messages[0]?.text).toContain("Cleared after host-confirmed stop");
  });

  it("enables Clear after a failed cancel only if the host stream itself confirms completion", async () => {
    const composer = mountComposer();
    const host = streamHost();
    const failedCancel = deferred<void>();
    const onCancelRun = vi.fn(() => failedCancel.promise);
    const onClearWithHandoff = vi.fn(async (threadId: string): Promise<ClearHandoffResponse> => ({
      threadId,
      handoffSummary: "Cleared after stream complete",
    }));

    await composer.render({
      threadId: "cancel-then-complete",
      initialState: { draft: "Streaming job" },
      onSend: host.onSend,
      onCancelRun,
      onClearWithHandoff,
    });

    await act(async () => { composer.view.onSend!(); });
    const run = host.requests[0]!;
    await act(async () => { composer.view.onCancelRun!(); });
    await act(async () => { failedCancel.reject(new Error("Cancel RPC timed out")); });

    // Still active after failed cancel -> Clear disabled
    expect(composer.view.state.streamingRunId).toBe(run.runId);
    expect(composer.button("Clear with Handoff")).toContain("disabled");

    // Host stream confirms completion -> thread is now idle and Clear enables
    await act(async () => { run.onStreamEvent({ ...run, type: "complete" }); });
    expect(composer.view.state.streamingRunId).toBeNull();
    expect(composer.button("Clear with Handoff")).not.toContain("disabled");

    await act(async () => { composer.view.onClearWithHandoff!(); });
    expect(onClearWithHandoff).toHaveBeenCalledExactlyOnceWith("cancel-then-complete");
  });
});
