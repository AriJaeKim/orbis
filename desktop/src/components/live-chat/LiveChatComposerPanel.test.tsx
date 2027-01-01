import { readCss } from "../../__tests__/readCss";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import {
  AUTO_DELEGATE_PRESETS,
  MAX_ATTACHMENT_BYTES,
  MODELS_BY_FAMILY,
  type LiveChatState,
  type ToolCallCard,
} from "./types";
import {
  clearThreadWithHandoff,
  createInitialLiveChatState,
  formatBytes,
  formatContextMeter,
  liveChatReducer,
  sanitizeAttachmentFilename,
  shouldSendOnKeyDown,
  validateAttachment,
} from "./liveChatState";
import { LiveChatComposerPanel, LiveChatComposerView } from "./LiveChatComposerPanel";

function renderView(state: LiveChatState): string {
  return renderToStaticMarkup(
    <LiveChatComposerView state={state} dispatch={() => undefined} />,
  );
}

it("aligns selectable Pro model IDs with canonical CLI/dispatch families", () => {
  const ids = (family: keyof typeof MODELS_BY_FAMILY) => MODELS_BY_FAMILY[family].map((m) => m.value);
  expect(ids("claude")).toEqual(["auto", "claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2", "claude-haiku-5-5"]);
  expect(ids("codex")).toEqual(["auto", "gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra", "gpt-6-luna"]);
  expect(ids("codex_api")).toEqual(ids("codex"));
  expect(ids("gemini")).toEqual(["auto", "gemini-4-neon", "gemini-helium", "gemini-4-hydrogen", "gemini-4-carbon"]);
  expect(ids("antigravity")).toEqual(ids("gemini"));
});

it("offers Carbon with only low, medium and high, clamping stale xhigh", () => {
  let state = createInitialLiveChatState("carbon");
  state = liveChatReducer(state, { type: "SET_FAMILY", family: "antigravity" });
  state = liveChatReducer(state, { type: "SET_EFFORT", effort: "xhigh" });
  state = liveChatReducer(state, { type: "SET_MODEL", model: "gemini-4-carbon" });
  expect(state.config.effort).toBe("high");
  const html = renderView(state);
  expect(html).toContain("Gemini 4 Carbon");
  expect(html).not.toContain('value="xhigh"');
  for (const effort of ["low", "medium", "high"] as const) {
    expect(html).toContain(`value="${effort}"`);
    expect(liveChatReducer(state, { type: "SET_EFFORT", effort }).config.effort).toBe(effort);
  }
});

describe("Tools popover: Clarify and Save to Backlog", () => {
  it("defaults Clarify Off and Save to Backlog Off with the popover closed", () => {
    const state = createInitialLiveChatState("thread-tools");
    expect(state.toolsOpen).toBe(false);
    const html = renderView(state);
    expect(html).toContain("Tools");
    expect(html).not.toContain("Save to Backlog");
  });

  it("renders segmented Off | Quick | Deep and Off | On controls when open", () => {
    const html = renderView(createInitialLiveChatState("thread-tools", { toolsOpen: true }));
    expect(html).toContain("Clarify");
    for (const label of ["Off", "Quick", "Deep", "On"]) expect(html).toContain(`>${label}<`);
    expect(html).toContain("Save to Backlog");
    expect(html).toContain('role="radiogroup"');
  });

  it("reduces clarify and backlog toggles and keeps popovers mutually exclusive", () => {
    let state = createInitialLiveChatState("thread-tools");
    state = liveChatReducer(state, { type: "SET_CLARIFY", mode: "deep" });
    expect(state.config.clarify).toBe("deep");
    state = liveChatReducer(state, { type: "SET_SAVE_TO_BACKLOG", on: true });
    expect(state.config.saveToBacklog).toBe(true);
    state = liveChatReducer(state, { type: "TOGGLE_TOOLS_POPOVER" });
    expect(state.toolsOpen).toBe(true);
    state = liveChatReducer(state, { type: "TOGGLE_AUTO_DELEGATE_POPOVER" });
    expect(state.autoDelegateOpen).toBe(true);
    expect(state.toolsOpen).toBe(false);
  });

  it("places the Tools popover above sibling controls (z-index, upward)", async () => {
    const css = await readCss("components/live-chat/live-chat.css");
    expect(css).toMatch(/\.lc-tools-popover\s*\{[^}]*z-index:\s*30/);
    expect(css).toMatch(/\.lc-tools-popover\s*\{[^}]*bottom:\s*calc\(100% \+ 6px\)/);
  });
});

describe("LiveChatComposerPanel & liveChatState", () => {
  it("defaults Family, Model, Effort, and Auto-Delegate to Auto and shows Whisper Voice ready indicator", () => {
    const state = createInitialLiveChatState("thread-1");
    expect(state.config).toEqual({
      family: "auto",
      model: "auto",
      effort: "auto",
      autoDelegate: "auto",
      clarify: "off",
      saveToBacklog: false,
    });

    const html = renderToStaticMarkup(<LiveChatComposerPanel threadId="thread-1" />);
    expect(html).toContain("Auto-Delegate: Auto");
    expect(html).toContain("Voice: Whisper (Local Edge) Ready");
    expect(html).toContain("Compact Now");
    expect(html).toContain("Clear with Handoff");
    expect(html).toContain("Unknown / 200.0k");
    expect(html).not.toContain("0 / 200.0k");
    expect(html).toContain("Send");
    expect(html).not.toContain("Stop / Cancel Run");
  });

  it("sends a prompt on Enter, allows newline on Shift+Enter, and ignores IME composing", () => {
    expect(shouldSendOnKeyDown("Enter", false, false)).toBe(true);
    expect(shouldSendOnKeyDown("Enter", true, false)).toBe(false);
    expect(shouldSendOnKeyDown("Enter", false, true)).toBe(false);
    expect(shouldSendOnKeyDown("a", false, false)).toBe(false);

    let state = createInitialLiveChatState("thread-send");
    // Empty draft is a no-op
    state = liveChatReducer(state, {
      type: "SEND_PROMPT",
      runId: "run-0",
      userMessageId: "u-0",
      assistantMessageId: "a-0",
      createdAt: "2026-12-06T20:00:00Z",
    });
    expect(state.messages).toHaveLength(0);

    state = liveChatReducer(state, { type: "SET_DRAFT", draft: "Run the desktop Vitest suite" });
    state = liveChatReducer(state, {
      type: "SEND_PROMPT",
      runId: "run-1",
      userMessageId: "u-1",
      assistantMessageId: "a-1",
      createdAt: "2026-12-06T20:00:01Z",
    });

    expect(state.draft).toBe("");
    expect(state.streamingRunId).toBe("run-1");
    expect(state.messages).toHaveLength(2);
    expect(state.messages[0]?.role).toBe("user");
    expect(state.messages[0]?.text).toBe("Run the desktop Vitest suite");
    expect(state.messages[1]?.role).toBe("assistant");
    expect(state.messages[1]?.streaming).toBe(true);

    const html = renderView(state);
    expect(html).toContain("Run the desktop Vitest suite");
    expect(html).toContain("Streaming");
    expect(html).toContain("Stop / Cancel Run");
  });

  it("appends live streaming chunks safely as sanitized React text without dangerouslySetInnerHTML", () => {
    let state = createInitialLiveChatState("thread-stream", { draft: "Inspect logs" });
    state = liveChatReducer(state, {
      type: "SEND_PROMPT",
      runId: "run-2",
      userMessageId: "u-2",
      assistantMessageId: "a-2",
      createdAt: "2026-12-06T20:01:00Z",
    });
    state = liveChatReducer(state, {
      type: "APPEND_STREAM_CHUNK",
      messageId: "a-2",
      chunk: "Checking ",
    });
    state = liveChatReducer(state, {
      type: "APPEND_STREAM_CHUNK",
      messageId: "a-2",
      chunk: "<img src=x onerror=alert(1)> status...",
    });

    expect(state.messages[1]?.text).toBe("Checking <img src=x onerror=alert(1)> status...");
    const html = renderView(state);
    expect(html).toContain("Checking &lt;img src=x onerror=alert(1)&gt; status...");
    expect(html).not.toContain("<img src=x");

    state = liveChatReducer(state, { type: "COMPLETE_STREAM", messageId: "a-2" });
    expect(state.streamingRunId).toBeNull();
    expect(state.messages[1]?.streaming).toBe(false);
  });

  it("cancels an active streaming run and surfaces cancellation notice", () => {
    let state = createInitialLiveChatState("thread-cancel", { draft: "Long task" });
    state = liveChatReducer(state, {
      type: "SEND_PROMPT",
      runId: "run-3",
      userMessageId: "u-3",
      assistantMessageId: "a-3",
      createdAt: "2026-12-06T20:02:00Z",
    });
    state = liveChatReducer(state, {
      type: "APPEND_STREAM_CHUNK",
      messageId: "a-3",
      chunk: "Partial output",
    });
    expect(state.streamingRunId).toBe("run-3");

    state = liveChatReducer(state, { type: "CANCEL_RUN" });
    expect(state.streamingRunId).toBeNull();
    expect(state.messages[1]?.streaming).toBe(false);
    expect(state.messages[1]?.text).toBe("Partial output");
    expect(state.statusNotice).toBe("Run cancelled.");

    const html = renderView(state);
    expect(html).toContain("Run cancelled.");
    expect(html).not.toContain("Stop / Cancel Run");
    expect(html).toContain("Send");
  });

  it("renders collapsible tool-call/diff/approval cards and supports Approve and Reject decisions", () => {
    const pendingCard: ToolCallCard = {
      id: "tc-1",
      toolName: "edit_file",
      summary: "Update desktop/src/components/live-chat/live-chat.css",
      kind: "diff",
      status: "pending_approval",
      diffLines: ["- .old { width: 900px; }", "+ .new { min-width: 0; }"],
    };
    const secondCard: ToolCallCard = {
      id: "tc-2",
      toolName: "run_command",
      summary: "Run vitest",
      kind: "approval",
      status: "pending_approval",
    };

    let state = createInitialLiveChatState("thread-tools", {
      messages: [
        {
          id: "a-10",
          role: "assistant",
          text: "Proposing two actions:",
          createdAt: "2026-12-06T20:03:00Z",
          toolCalls: [pendingCard, secondCard],
        },
      ],
    });

    const pendingHtml = renderView(state);
    expect(pendingHtml).toContain("Needs Approval");
    expect(pendingHtml).toContain("Approve");
    expect(pendingHtml).toContain("Reject");
    expect(pendingHtml).toContain("+ .new { min-width: 0; }");
    expect(pendingHtml).toContain('aria-expanded="true"');

    // Collapse first card
    state = liveChatReducer(state, { type: "TOGGLE_TOOL_CARD", messageId: "a-10", cardId: "tc-1" });
    const collapsedHtml = renderView(state);
    expect(collapsedHtml).toContain('aria-expanded="false"');
    expect(collapsedHtml).not.toContain("+ .new { min-width: 0; }");

    // Expand and Approve first card, Reject second card
    state = liveChatReducer(state, { type: "TOGGLE_TOOL_CARD", messageId: "a-10", cardId: "tc-1" });
    state = liveChatReducer(state, {
      type: "DECIDE_TOOL_APPROVAL",
      messageId: "a-10",
      cardId: "tc-1",
      decision: "approved",
      decidedAt: "2026-12-06T20:03:10Z",
    });
    expect(state.statusNotice).toBe("Tool action approved.");
    expect(state.messages[0]?.toolCalls?.[0]?.status).toBe("approved");

    state = liveChatReducer(state, {
      type: "DECIDE_TOOL_APPROVAL",
      messageId: "a-10",
      cardId: "tc-2",
      decision: "rejected",
      decidedAt: "2026-12-06T20:03:12Z",
    });
    expect(state.statusNotice).toBe("Tool action rejected.");
    expect(state.messages[0]?.toolCalls?.[1]?.status).toBe("rejected");

    const decidedHtml = renderView(state);
    expect(decidedHtml).toContain("Approved");
    expect(decidedHtml).toContain("Rejected");
    expect(decidedHtml).not.toContain(">Approve<");
    expect(decidedHtml).not.toContain(">Reject<");
  });

  it("supports Auto-Delegate preset popover selection across 2, 4, 8, 16, Auto, and Unlimited", () => {
    expect(AUTO_DELEGATE_PRESETS.map((p) => p.value)).toEqual([2, 4, 8, 16, "auto", "unlimited"]);

    let state = createInitialLiveChatState("thread-delegate");
    state = liveChatReducer(state, { type: "TOGGLE_AUTO_DELEGATE_POPOVER" });
    expect(state.autoDelegateOpen).toBe(true);

    const openHtml = renderView(state);
    expect(openHtml).toContain('role="listbox"');
    expect(openHtml).toContain(">Unlimited<");
    expect(openHtml).toContain(">16<");

    state = liveChatReducer(state, { type: "SET_AUTO_DELEGATE", preset: "unlimited" });
    expect(state.config.autoDelegate).toBe("unlimited");
    expect(state.autoDelegateOpen).toBe(false);
    expect(renderView(state)).toContain("Auto-Delegate: Unlimited");

    state = liveChatReducer(state, { type: "SET_AUTO_DELEGATE", preset: 8 });
    expect(state.config.autoDelegate).toBe(8);
    expect(renderView(state)).toContain("Auto-Delegate: 8x");

    state = liveChatReducer(state, { type: "SET_AUTO_DELEGATE", preset: "auto" });
    expect(state.config.autoDelegate).toBe("auto");
    expect(renderView(state)).toContain("Auto-Delegate: Auto");
  });

  it("attaches and removes safe file chips while rejecting traversal, reserved Windows names, and oversized files", () => {
    expect(sanitizeAttachmentFilename("../../etc/passwd")).toBe("passwd");
    expect(sanitizeAttachmentFilename("~/workspaces/demo/report.md")).toBe("report.md");
    expect(sanitizeAttachmentFilename("CON.txt")).toBeNull();
    expect(sanitizeAttachmentFilename("NUL")).toBeNull();
    expect(sanitizeAttachmentFilename("  \u0000  ")).toBeNull();
    expect(formatBytes(2048)).toBe("2.0 KB");

    const oversized = validateAttachment({
      id: "big-1",
      filename: "huge.bin",
      sizeBytes: MAX_ATTACHMENT_BYTES + 1,
    });
    expect(oversized.ok).toBe(false);

    let state = createInitialLiveChatState("thread-attach");
    state = liveChatReducer(state, {
      type: "ADD_ATTACHMENT",
      candidate: { id: "att-1", filename: "C:\\tmp\\design-spec.pdf", sizeBytes: 4096 },
    });
    expect(state.attachments).toHaveLength(1);
    expect(state.attachments[0]?.filename).toBe("design-spec.pdf");
    expect(state.attachmentError).toBeNull();

    const withChipHtml = renderView(state);
    expect(withChipHtml).toContain("design-spec.pdf");
    expect(withChipHtml).toContain("4.0 KB");
    expect(withChipHtml).toContain('aria-label="Remove design-spec.pdf"');

    // Reserved Windows filename triggers alert without mutating existing chips
    state = liveChatReducer(state, {
      type: "ADD_ATTACHMENT",
      candidate: { id: "att-bad", filename: "PRN.log", sizeBytes: 128 },
    });
    expect(state.attachments).toHaveLength(1);
    expect(state.attachmentError).toContain("reserved device name");

    // Remove the valid chip
    state = liveChatReducer(state, { type: "REMOVE_ATTACHMENT", id: "att-1" });
    expect(state.attachments).toHaveLength(0);
    expect(state.attachmentError).toBeNull();
  });

  it("wires Clear with Handoff to POST /v1/threads/:id/clear and updates thread state", async () => {
    const mockFetch = vi.fn<typeof fetch>().mockResolvedValue(
      new Response(
        JSON.stringify({
          handoff_summary: "Carry forward Slice 9 composer tests.",
          used_tokens: 1200,
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      ),
    );

    const res = await clearThreadWithHandoff("thread-42", {
      baseUrl: "http://127.0.0.1:4123/",
      bearerToken: "test-token",
      fetchImpl: mockFetch,
    });

    expect(mockFetch).toHaveBeenCalledTimes(1);
    const [url, init] = mockFetch.mock.calls[0]!;
    expect(url).toBe("http://127.0.0.1:4123/v1/threads/thread-42/clear");
    expect(init?.method).toBe("POST");
    expect(init?.headers).toEqual({
      "Content-Type": "application/json",
      Authorization: "Bearer test-token",
    });
    expect(init?.body).toBe(JSON.stringify({ handoff: true }));
    expect(res).toEqual({
      threadId: "thread-42",
      handoffSummary: "Carry forward Slice 9 composer tests.",
      usedTokens: 1200,
    });

    let state = createInitialLiveChatState("thread-42", {
      messages: [
        { id: "m-1", role: "user", text: "Old turn", createdAt: "2026-12-06T19:00:00Z" },
      ],
      context: {
        usedTokens: 150_000,
        windowTokens: 200_000,
        compacting: false,
        clearing: false,
        lastHandoffSummary: null,
      },
    });
    expect(formatContextMeter(state.context.usedTokens, state.context.windowTokens)).toBe("150.0k / 200.0k (75%)");

    state = liveChatReducer(state, { type: "CLEAR_HANDOFF_START" });
    expect(state.context.clearing).toBe(true);

    state = liveChatReducer(state, {
      type: "CLEAR_HANDOFF_DONE",
      handoffSummary: res.handoffSummary,
      usedTokens: res.usedTokens,
      createdAt: "2026-12-06T20:05:00Z",
      messageId: "handoff-1",
    });
    expect(state.context.clearing).toBe(false);
    expect(state.messages).toHaveLength(1);
    expect(state.messages[0]?.role).toBe("system");
    expect(state.messages[0]?.text).toContain("Carry forward Slice 9 composer tests.");
    expect(state.context.usedTokens).toBe(1200);

    // Rejects unsafe thread IDs with slashes or traversal, and fails closed without a transport
    await expect(clearThreadWithHandoff("../admin", { fetchImpl: mockFetch })).rejects.toThrow("Invalid thread ID");
    await expect(clearThreadWithHandoff("..", { fetchImpl: mockFetch })).rejects.toThrow("Invalid thread ID");
    await expect(clearThreadWithHandoff("thread-42")).rejects.toThrow("No transport configured");
    expect(mockFetch).toHaveBeenCalledTimes(1);
  });

  it("enforces mobile-first stacked layout and forced-colors safety in live-chat.css", async () => {
    const css = await readCss("components/live-chat/live-chat.css");

    expect(css).toContain("flex-direction: column;");
    expect(css).toContain("min-width: 0;");
    expect(css).toContain("overflow-x: clip;");
    expect(css).toContain("@media (forced-colors: active)");
    expect(css).toContain("forced-color-adjust: auto;");
    expect(css).toContain("border: 1px solid Highlight;");
  });
});
