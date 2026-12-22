// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AckMessageResponse, MessageEnvelope, PollMessagesResponse } from "../../generated/v1-mailbox";
import type { ThreadProfileResponse } from "../../generated/v1-work";
import { WorkbenchChatContext } from "../live-chat/WorkbenchChatContext";
import { ThreadMailboxPanel, WITHHELD_PAYLOAD_TEXT } from "./ThreadMailboxPanel";
import type { MailboxClient, MailboxDirectorySources } from "./mailboxClient";
import { isClaudeText, isMlIsolationEnabled, prepareMailboxSend, verifiedBinding } from "./mailboxIsolation";
import { useThreadMailbox } from "./useThreadMailbox";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function makeProfile(key: string, excluded = false): ThreadProfileResponse {
  return {
    schema_version: 1,
    thread_key: key,
    revision: 1,
    bindings: { ml_claude_excluded: excluded },
    overrides: {},
    overridden_fields: [],
    effective_policy: {},
    runtime: { hysteresis_armed: true, token_source: "unknown" },
  };
}

function makeMsg(overrides: Partial<MessageEnvelope> = {}): MessageEnvelope {
  return {
    id: "msg_1",
    seq: 1,
    from: "orbis:astra-1",
    to: "orbis:main-console",
    kind: "note",
    urgency: "queue",
    state: "delivered",
    subject: "Secret ML subject",
    body: "Sensitive ML payload",
    ml_tainted: true,
    ts: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

function makeDir(overrides: Partial<MailboxDirectorySources> = {}): MailboxDirectorySources {
  return {
    threadsRes: {
      has_more: false,
      next_cursor: null,
      threads: [
        { id: "main-console", title: "Main", provider: "codex", model: "gpt-6.3-astra" },
        { id: "claude-chat", title: "Claude Chat", provider: "claude", model: "claude-opus-5-5" },
      ],
    },
    t3Res: {
      next_offset: null,
      threads: [
        {
          id: "t3-neon", title: "Neon T3", provider: "agy", model: "gemini-4-neon",
          source: "t3", preview: null, project: null, project_id: null,
          recent_outputs: [], status: "idle", subagents_count: 0, updated_at: 1,
        },
        {
          id: "t3-opus", title: "Opus T3", provider: "claude", model: "claude-opus-5-5",
          source: "t3", preview: null, project: null, project_id: null,
          recent_outputs: [], status: "idle", subagents_count: 0, updated_at: 1,
        },
      ],
    },
    delegatesRes: {
      delegates: [
        { id: "del-astra", provider: "codex", model: "gpt-6.3-astra", ml_claude_excluded: true },
      ],
    },
    senderProfile: makeProfile("orbis:main-console", false),
    ...overrides,
  };
}

function makeClient(overrides: Partial<MailboxClient> = {}): MailboxClient {
  return {
    listMessages: vi.fn(async (): Promise<PollMessagesResponse> => ({
      schema_version: 1,
      messages: [makeMsg()],
      latest_sequence: 1,
      discarded_through: 0,
      next_since: 1,
      has_more: false,
    })),
    sendMessage: vi.fn(async (req) => ({
      refused: false as const,
      status: 201,
      data: {
        schema_version: 1,
        deduplicated: false,
        message: makeMsg({ id: "msg_sent_1", seq: 2, to: req.to, subject: req.subject, body: req.body }),
      },
    })),
    ackMessage: vi.fn(async (id): Promise<AckMessageResponse> => ({
      schema_version: 1,
      already_acked: false,
      message: makeMsg({ id, state: "acked" }),
    })),
    listT3Threads: vi.fn(async () => ({ threads: [], next_offset: null })),
    loadDirectorySources: vi.fn(async () => makeDir()),
    getThreadProfile: vi.fn(async (key) => makeProfile(key, false)),
    ...overrides,
  };
}

describe("mailboxIsolation parity", () => {
  it("matches camelCase/acronym Claude detection and strict ML binding allowlist", () => {
    for (const bad of ["ClaudeCode", "OPUs", "OPUSIsReady", "anthropic-1", "myFableRun"]) {
      expect(isClaudeText(bad), bad).toBe(true);
    }
    for (const name of ["oPus", "OpUs", "ClAuDe-OpUs-5-5"]) expect(isClaudeText(name)).toBe(true);
    expect(isClaudeText("codex-astra")).toBe(false);
    expect(verifiedBinding("codex", "gpt-6.3-astra")).toBe(true);
    expect(verifiedBinding("codex_2", "gpt-6.3-astra")).toBe(true);
    expect(verifiedBinding(" codex_2", "gpt-6.3-astra")).toBe(false);
    expect(verifiedBinding("\uFEFFcodex", "gpt-6.3-astra")).toBe(false);
    expect(verifiedBinding("agy", "gemini-4-neon")).toBe(true);
    expect(verifiedBinding("agy", "gemini-helium")).toBe(true);
    expect(verifiedBinding("antigravity", "gemini-helium")).toBe(true);
    expect(verifiedBinding("gemini", "gemini-helium")).toBe(true);
    expect(verifiedBinding("agy", "gemini-4-carbon")).toBe(false);
    expect(verifiedBinding("agy", "claude-opus-5-5")).toBe(false);
    expect(verifiedBinding("antigravity_claude", "gemini-helium")).toBe(false);
    expect(verifiedBinding("claude", "claude-opus-5-5")).toBe(false);
    expect(verifiedBinding("codex", "gpt-6.2-sol")).toBe(false);
    expect(isMlIsolationEnabled({ toggles: { safety_guardrails: { claude_ml_context_isolation: false } } })).toBe(false);
    expect(isMlIsolationEnabled({ toggles: { safety_guardrails: { claude_ml_context_isolation: true } } })).toBe(true);
    expect(isMlIsolationEnabled({ toggles: { safety_guardrails: { claude_ml_context_isolation: "false" } } })).toBe(true);
    expect(isMlIsolationEnabled({ toggles: {} })).toBe(true);
    expect(isMlIsolationEnabled(null)).toBe(true);
    expect(isMlIsolationEnabled(undefined)).toBe(true);

    const map = new Map([
      ["orbis:claude-chat", { address: "orbis:claude-chat", label: "Claude", provider: "claude", model: "claude-opus-5-5", claude_bound: true, ml_claude_excluded: false }],
    ]);
    expect(() => prepareMailboxSend({
      target: "orbis:claude-chat", kind: "note", urgency: "queue", subject: "ML", body: "Weights",
      refsText: "", replyTo: "", tainted: true, recipientMap: map, directoryVerified: false, mlIsolationEnabled: false,
    })).not.toThrow();
    expect(() => prepareMailboxSend({
      target: "bare-id", kind: "note", urgency: "queue", subject: "ML", body: "Weights",
      refsText: "", replyTo: "", tainted: true, recipientMap: map, directoryVerified: false, mlIsolationEnabled: false,
    })).not.toThrow();
    expect(() => prepareMailboxSend({
      target: "orbis:claude-chat", kind: "note", urgency: "queue", subject: "ML", body: "Weights",
      refsText: "", replyTo: "", tainted: true, recipientMap: map, directoryVerified: true, mlIsolationEnabled: true,
    })).toThrow(/Claude-bound recipient is disabled/);
    expect(() => prepareMailboxSend({
      target: "bare-id", kind: "note", urgency: "queue", subject: "ML", body: "Weights",
      refsText: "", replyTo: "", tainted: true, recipientMap: map, directoryVerified: false,
    })).toThrow(/Directory incomplete/);
  });
});

describe("ThreadMailboxPanel", () => {
  it("shows ML-tainted payloads on gemini-helium threads and withholds on gemini-4-carbon or agy/claude", async () => {
    const client = makeClient({
      loadDirectorySources: vi.fn(async () => makeDir({
        threadsRes: {
          has_more: false,
          next_cursor: null,
          threads: [
            { id: "agy-helium", title: "Helium", provider: "agy", model: "gemini-helium" },
            { id: "agy-carbon", title: "Carbon", provider: "agy", model: "gemini-4-carbon" },
            { id: "agy-claude", title: "Agy Claude", provider: "agy", model: "claude-opus-5-5" },
          ],
        },
      })),
    });
    const { rerender } = render(<ThreadMailboxPanel client={client} activeThreadId="agy-helium" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1").textContent).toContain("Sensitive ML payload"));

    rerender(<ThreadMailboxPanel client={client} activeThreadId="agy-carbon" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1").textContent).toBe(WITHHELD_PAYLOAD_TEXT));

    rerender(<ThreadMailboxPanel client={client} activeThreadId="agy-claude" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1").textContent).toBe(WITHHELD_PAYLOAD_TEXT));
  });

  it("shows ML-tainted payloads only for verified non-Claude active threads and withholds for Claude/unverified", async () => {
    const client = makeClient();
    const { rerender } = render(<ThreadMailboxPanel client={client} activeThreadId="main-console" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1").textContent).toContain("Sensitive ML payload"));

    // Switching active thread to Claude immediately withholds payloads.
    rerender(<ThreadMailboxPanel client={client} activeThreadId="claude-chat" />);
    await waitFor(() =>
      expect(screen.getByTestId("msg-payload-msg_1").textContent).toBe(WITHHELD_PAYLOAD_TEXT),
    );
  });

  it("never restores withheld payloads from a stale in-flight directory response after thread switch", async () => {
    let resolveFirstDir!: (val: MailboxDirectorySources) => void;
    const firstDir = new Promise<MailboxDirectorySources>((res) => { resolveFirstDir = res; });
    let callCount = 0;
    const client = makeClient({
      loadDirectorySources: vi.fn(() => {
        callCount++;
        if (callCount === 1) return firstDir;
        return Promise.resolve(makeDir());
      }),
    });

    const { rerender } = render(<ThreadMailboxPanel client={client} activeThreadId="main-console" />);
    // Switch to Claude-bound thread BEFORE first directory resolves.
    rerender(<ThreadMailboxPanel client={client} activeThreadId="claude-chat" />);
    resolveFirstDir(makeDir());

    await waitFor(() =>
      expect(screen.getByTestId("msg-payload-msg_1").textContent).toBe(WITHHELD_PAYLOAD_TEXT),
    );
  });

  it("withholds ML-tainted payloads fail-closed when directory is truncated or unverified", async () => {
    const client = makeClient({
      loadDirectorySources: vi.fn(async () => makeDir({
        t3Res: { next_offset: 100, threads: [] },
      })),
    });
    render(<ThreadMailboxPanel client={client} activeThreadId="main-console" />);
    await waitFor(() =>
      expect(screen.getByTestId("msg-payload-msg_1").textContent).toBe(WITHHELD_PAYLOAD_TEXT),
    );
  });

  it("paginates with Load next, acknowledges messages, and enforces 4096B UTF-8 cap", async () => {
    let pageCalls = 0;
    const client = makeClient({
      listMessages: vi.fn(async ({ since }): Promise<PollMessagesResponse> => {
        pageCalls++;
        if (!since) {
          return {
            schema_version: 1,
            messages: [makeMsg({ id: "msg_1", seq: 1 })],
            latest_sequence: 2,
            discarded_through: 0,
            next_since: 1,
            has_more: true,
          };
        }
        return {
          schema_version: 1,
          messages: [makeMsg({ id: "msg_2", seq: 2, subject: "Second", body: "Page 2" })],
          latest_sequence: 2,
          discarded_through: 0,
          next_since: 2,
          has_more: false,
        };
      }),
    });

    render(<ThreadMailboxPanel client={client} activeThreadId="main-console" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1")).toBeTruthy());

    const nextBtn = screen.getByRole("button", { name: "Load next 50" }) as HTMLButtonElement;
    expect(nextBtn.disabled).toBe(false);
    fireEvent.click(nextBtn);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_2").textContent).toContain("Page 2"));
    expect(pageCalls).toBe(2);

    const ackButtons = screen.getAllByRole("button", { name: "Acknowledge" });
    fireEvent.click(ackButtons[0]);
    await waitFor(() => expect(screen.getByTestId("msg-state-msg_1").textContent).toBe("[acked]"));

    const bodyArea = document.querySelector('textarea[name="body"]') as HTMLTextAreaElement;
    fireEvent.change(bodyArea, { target: { value: "é".repeat(2049) } });
    expect(screen.getByTestId("mailbox-byte-counter").textContent).toContain("4098 / 4096 B (exceeds cap)");
    expect((screen.getByRole("button", { name: "Send message" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("disables Claude recipients when tainted, blocks client-side send, and renders 409 scrubbed receipt", async () => {
    const client = makeClient({
      sendMessage: vi.fn(async () => ({
        refused: true as const,
        status: 409 as const,
        error: { code: "claude_ml_context_excluded" },
        receipt: makeMsg({ id: "rcpt_409", state: "refused", refusal_reason: "claude_ml_context_excluded" }),
      })),
    });
    render(<ThreadMailboxPanel client={client} activeThreadId="main-console" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1")).toBeTruthy());

    // Turn on ML-tainted: Claude options become disabled, non-Claude delegate stays enabled.
    const mlCheck = document.querySelector('input[name="ml_tainted"]') as HTMLInputElement;
    fireEvent.click(mlCheck);
    const claudeOpt = document.querySelector('option[value="t3:t3-opus"]') as HTMLOptionElement;
    const delegateOpt = document.querySelector('option[value="delegate:del-astra"]') as HTMLOptionElement;
    expect(claudeOpt.disabled).toBe(true);
    expect(delegateOpt.disabled).toBe(false);

    // Send to verified non-Claude target and verify 409 refusal renders scrubbed receipt ID.
    const select = document.querySelector('select[name="recipient_select"]') as HTMLSelectElement;
    fireEvent.change(select, { target: { value: "t3:t3-neon" } });
    fireEvent.change(document.querySelector('input[name="subject"]')!, { target: { value: "Handoff" } });
    fireEvent.change(document.querySelector('textarea[name="body"]')!, { target: { value: "Safe note" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() =>
      expect(screen.getByTestId("mailbox-refusal-notice").textContent).toContain("claude_ml_context_excluded"),
    );
    expect(screen.getByTestId("mailbox-refusal-notice").textContent).toContain("rcpt_409");
  });

  it("withholds ML-tainted payloads immediately and invalidates in-flight directory on same-thread rebinding to Claude", async () => {
    let resolveFirstDir!: (val: MailboxDirectorySources) => void;
    const firstDir = new Promise<MailboxDirectorySources>((res) => { resolveFirstDir = res; });
    let dirCalls = 0;
    const client = makeClient({
      loadDirectorySources: vi.fn(() => {
        dirCalls++;
        if (dirCalls === 2) return firstDir;
        return Promise.resolve(makeDir());
      }),
    });

    const baseThread = {
      id: "main-console",
      title: "Main",
      provider: "codex",
      model: "gpt-6.3-astra",
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
      messages: [],
    };
    const { rerender } = render(
      <WorkbenchChatContext.Provider value={{ thread: baseThread, live: true }}>
        <ThreadMailboxPanel client={client} />
      </WorkbenchChatContext.Provider>,
    );
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1").textContent).toContain("Sensitive ML payload"));

    // Start a refresh (dirCalls === 2 stays in-flight under codex), then rebind SAME thread ID to Claude.
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(dirCalls).toBe(2));

    rerender(
      <WorkbenchChatContext.Provider
        value={{ thread: { ...baseThread, provider: "claude", model: "claude-opus-5-5" }, live: true }}
      >
        <ThreadMailboxPanel client={client} />
      </WorkbenchChatContext.Provider>,
    );

    // Payload is immediately withheld even before revalidation finishes, and stale in-flight dir cannot un-withhold it.
    expect(screen.getByTestId("msg-payload-msg_1").textContent).toBe(WITHHELD_PAYLOAD_TEXT);
    resolveFirstDir(makeDir());

    await waitFor(() => expect(dirCalls).toBeGreaterThanOrEqual(3));
    expect(screen.getByTestId("msg-payload-msg_1").textContent).toBe(WITHHELD_PAYLOAD_TEXT);
  });

  it("silently discards stale Thread A listMessages resolve/reject and loadDirectory after Thread B loads", async () => {
    let resolveSlowPage!: (val: PollMessagesResponse) => void;
    let rejectSlowPage!: (err: unknown) => void;
    let listCalls = 0;
    const dirWithTwoSafe = makeDir({
      threadsRes: {
        has_more: false,
        next_cursor: null,
        threads: [
          { id: "main-console", title: "Main", provider: "codex", model: "gpt-6.3-astra" },
          { id: "astra-b", title: "Astra B", provider: "codex", model: "gpt-6.3-astra" },
        ],
      },
    });
    const client = makeClient({
      loadDirectorySources: vi.fn(async () => dirWithTwoSafe),
      listMessages: vi.fn(() => {
        listCalls++;
        if (listCalls === 1) {
          return new Promise<PollMessagesResponse>((res) => { resolveSlowPage = res; });
        }
        return Promise.resolve({
          schema_version: 1,
          messages: [makeMsg({ id: "msg_b", seq: 10, subject: "Thread B", body: "Fresh B payload" })],
          latest_sequence: 10,
          discarded_through: 0,
          next_since: 10,
          has_more: false,
        });
      }),
    });

    const { rerender } = render(<ThreadMailboxPanel client={client} activeThreadId="main-console" />);
    await waitFor(() => expect(listCalls).toBe(1));

    // Switch to Thread B and wait for Thread B to finish loading.
    rerender(<ThreadMailboxPanel client={client} activeThreadId="astra-b" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_b").textContent).toContain("Fresh B payload"));
    const statusBefore = screen.getByTestId("mailbox-status").textContent;
    const summaryBefore = screen.getByTestId("mailbox-summary").textContent;

    // Stale Thread A page resolves late -> must not wipe Thread B or overwrite status/summary.
    resolveSlowPage({
      schema_version: 1,
      messages: [makeMsg({ id: "msg_a", seq: 1, body: "Stale A" })],
      latest_sequence: 1,
      discarded_through: 0,
      next_since: 1,
      has_more: false,
    });
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("msg-payload-msg_b").textContent).toContain("Fresh B payload");
    expect(screen.getByTestId("mailbox-status").textContent).toBe(statusBefore);
    expect(screen.getByTestId("mailbox-summary").textContent).toBe(summaryBefore);

    // Repeat with slow Thread A rejecting after Thread B loads.
    cleanup();
    let listCalls2 = 0;
    const client2 = makeClient({
      loadDirectorySources: vi.fn(async () => dirWithTwoSafe),
      listMessages: vi.fn(() => {
        listCalls2++;
        if (listCalls2 === 1) {
          return new Promise<PollMessagesResponse>((_, rej) => { rejectSlowPage = rej; });
        }
        return Promise.resolve({
          schema_version: 1,
          messages: [makeMsg({ id: "msg_b2", seq: 11, body: "Safe B2 payload" })],
          latest_sequence: 11,
          discarded_through: 0,
          next_since: 11,
          has_more: false,
        });
      }),
    });
    const view2 = render(<ThreadMailboxPanel client={client2} activeThreadId="main-console" />);
    await waitFor(() => expect(listCalls2).toBe(1));
    view2.rerender(<ThreadMailboxPanel client={client2} activeThreadId="astra-b" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_b2").textContent).toContain("Safe B2 payload"));

    rejectSlowPage(new Error("Thread A 503 failure"));
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("msg-payload-msg_b2").textContent).toContain("Safe B2 payload");
    expect(screen.getByTestId("mailbox-status").textContent).toContain("1 messages loaded");
    expect(screen.getByTestId("mailbox-summary").textContent).toContain("Read through seq 11");

    // Slow Thread A loadDirectory resolving AFTER Thread B verified must not reset directoryVerified.
    cleanup();
    let resolveSlowDir!: (val: MailboxDirectorySources) => void;
    let dirCalls3 = 0;
    const client3 = makeClient({
      loadDirectorySources: vi.fn(() => {
        dirCalls3++;
        if (dirCalls3 === 1) {
          return new Promise<MailboxDirectorySources>((res) => { resolveSlowDir = res; });
        }
        return Promise.resolve(dirWithTwoSafe);
      }),
      listMessages: vi.fn(async () => ({
        schema_version: 1,
        messages: [makeMsg({ id: "msg_b3", seq: 12, body: "Verified B3 payload" })],
        latest_sequence: 12,
        discarded_through: 0,
        next_since: 12,
        has_more: false,
      })),
    });
    const view3 = render(<ThreadMailboxPanel client={client3} activeThreadId="main-console" />);
    await waitFor(() => expect(dirCalls3).toBe(1));
    view3.rerender(<ThreadMailboxPanel client={client3} activeThreadId="astra-b" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_b3").textContent).toContain("Verified B3 payload"));

    resolveSlowDir(dirWithTwoSafe);
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("msg-payload-msg_b3").textContent).toContain("Verified B3 payload");
  });

  it("reuses dedupe_key across failed retries and rotates after delivery, refusal, or draft edit", async () => {
    const sentDedupeKeys: Array<string | null | undefined> = [];
    let attempt = 0;
    const client = makeClient({
      sendMessage: vi.fn(async (req) => {
        attempt++;
        sentDedupeKeys.push(req.dedupe_key);
        if (attempt === 1) throw new Error("transient timeout");
        if (attempt === 2) {
          return {
            refused: false as const,
            status: 201,
            data: {
              schema_version: 1,
              deduplicated: false,
              message: makeMsg({ id: "msg_ok_1", seq: 2, to: req.to, subject: req.subject, body: req.body }),
            },
          };
        }
        if (attempt === 3) throw new Error("transient timeout 2");
        if (attempt === 4) {
          return {
            refused: true as const,
            status: 409 as const,
            error: { code: "claude_ml_context_excluded" },
            receipt: makeMsg({ id: "rcpt_dedupe", state: "refused", refusal_reason: "claude_ml_context_excluded" }),
          };
        }
        return {
          refused: false as const,
          status: 201,
          data: {
            schema_version: 1,
            deduplicated: false,
            message: makeMsg({ id: "msg_ok_2", seq: 3, to: req.to, subject: req.subject, body: req.body }),
          },
        };
      }),
    });

    render(<ThreadMailboxPanel client={client} activeThreadId="main-console" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1")).toBeTruthy());

    const select = document.querySelector('select[name="recipient_select"]') as HTMLSelectElement;
    const subjectInput = document.querySelector('input[name="subject"]') as HTMLInputElement;
    const bodyInput = document.querySelector('textarea[name="body"]') as HTMLTextAreaElement;
    const sendBtn = screen.getByRole("button", { name: "Send message" });

    // Attempt 1 fails, Attempt 2 retries unchanged draft -> exact same dedupe_key.
    fireEvent.change(select, { target: { value: "t3:t3-neon" } });
    fireEvent.change(subjectInput, { target: { value: "Retry subject" } });
    fireEvent.change(bodyInput, { target: { value: "Retry body" } });
    fireEvent.click(sendBtn);
    await waitFor(() => expect(sentDedupeKeys).toHaveLength(1));
    fireEvent.click(sendBtn);
    await waitFor(() => expect(sentDedupeKeys).toHaveLength(2));
    expect(typeof sentDedupeKeys[0]).toBe("string");
    expect(sentDedupeKeys[0]).toBeTruthy();
    expect(sentDedupeKeys[1]).toBe(sentDedupeKeys[0]);

    // After confirmed delivery, a new submission rotates dedupe_key.
    fireEvent.change(subjectInput, { target: { value: "Retry subject" } });
    fireEvent.change(bodyInput, { target: { value: "Retry body" } });
    fireEvent.click(sendBtn);
    await waitFor(() => expect(sentDedupeKeys).toHaveLength(3));
    expect(sentDedupeKeys[2]).not.toBe(sentDedupeKeys[1]);

    // Attempt 3 failed -> editing body rotates dedupe_key before Attempt 4 (409 refusal).
    fireEvent.change(bodyInput, { target: { value: "Updated body" } });
    fireEvent.click(sendBtn);
    await waitFor(() => expect(sentDedupeKeys).toHaveLength(4));
    expect(sentDedupeKeys[3]).not.toBe(sentDedupeKeys[2]);

    // After confirmed 409 refusal receipt, retrying rotates dedupe_key on Attempt 5.
    fireEvent.click(sendBtn);
    await waitFor(() => expect(sentDedupeKeys).toHaveLength(5));
    expect(sentDedupeKeys[4]).not.toBe(sentDedupeKeys[3]);
  });

  it("preserves composer edits made while a send is in flight and rotates dedupe_key", async () => {
    type SendResult = Awaited<ReturnType<MailboxClient["sendMessage"]>>;
    let resolveFirst!: (val: SendResult) => void;
    const sentKeys: Array<string | null | undefined> = [];
    let sendCalls = 0;
    const client = makeClient({
      sendMessage: vi.fn((req) => {
        sendCalls++;
        sentKeys.push(req.dedupe_key);
        if (sendCalls === 1) {
          return new Promise<SendResult>((res) => { resolveFirst = res; });
        }
        return Promise.resolve({
          refused: false as const,
          status: 201,
          data: {
            schema_version: 1,
            deduplicated: false,
            message: makeMsg({ id: "msg_sent_2", seq: 3, to: req.to, subject: req.subject, body: req.body }),
          },
        });
      }),
    });

    render(<ThreadMailboxPanel client={client} activeThreadId="main-console" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1")).toBeTruthy());

    const select = document.querySelector('select[name="recipient_select"]') as HTMLSelectElement;
    const subjectInput = document.querySelector('input[name="subject"]') as HTMLInputElement;
    const bodyInput = document.querySelector('textarea[name="body"]') as HTMLTextAreaElement;
    const refsInput = document.querySelector('input[name="refs"]') as HTMLInputElement;
    const sendBtn = screen.getByRole("button", { name: "Send message" });

    fireEvent.change(select, { target: { value: "t3:t3-neon" } });
    fireEvent.change(subjectInput, { target: { value: "First subject" } });
    fireEvent.change(bodyInput, { target: { value: "First body" } });
    fireEvent.change(refsInput, { target: { value: "ref-1" } });
    fireEvent.click(sendBtn);
    await waitFor(() => expect(sendCalls).toBe(1));

    // Edit draft while first send is still in flight.
    fireEvent.change(subjectInput, { target: { value: "Next subject" } });
    fireEvent.change(bodyInput, { target: { value: "Next body" } });
    fireEvent.change(refsInput, { target: { value: "ref-2" } });

    resolveFirst({
      refused: false,
      status: 201,
      data: {
        schema_version: 1,
        deduplicated: false,
        message: makeMsg({ id: "msg_sent_1", seq: 2, to: "t3:t3-neon", subject: "First subject", body: "First body" }),
      },
    });
    await waitFor(() => expect(screen.getByTestId("mailbox-status").textContent).toBe("Sent msg_sent_1"));

    // In-flight edits must survive first send completion.
    expect(subjectInput.value).toBe("Next subject");
    expect(bodyInput.value).toBe("Next body");
    expect(refsInput.value).toBe("ref-2");

    // Sending the edited draft uses a rotated dedupe_key and clears once confirmed without further edits.
    fireEvent.click(sendBtn);
    await waitFor(() => expect(screen.getByTestId("mailbox-status").textContent).toBe("Sent msg_sent_2"));
    expect(sentKeys).toHaveLength(2);
    expect(sentKeys[1]).not.toBe(sentKeys[0]);
    expect(subjectInput.value).toBe("");
    expect(bodyInput.value).toBe("");
    expect(refsInput.value).toBe("");
  });

  it("suppresses stale handleAck rejection status after switching threads", async () => {
    let rejectAck!: (err: unknown) => void;
    const dirWithTwoSafe = makeDir({
      threadsRes: {
        has_more: false,
        next_cursor: null,
        threads: [
          { id: "main-console", title: "Main", provider: "codex", model: "gpt-6.3-astra" },
          { id: "astra-b", title: "Astra B", provider: "codex", model: "gpt-6.3-astra" },
        ],
      },
    });
    const client = makeClient({
      loadDirectorySources: vi.fn(async () => dirWithTwoSafe),
      ackMessage: vi.fn(() => new Promise<AckMessageResponse>((_, rej) => { rejectAck = rej; })),
    });

    const { rerender } = render(<ThreadMailboxPanel client={client} activeThreadId="main-console" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1")).toBeTruthy());

    fireEvent.click(screen.getByRole("button", { name: "Acknowledge" }));
    rerender(<ThreadMailboxPanel client={client} activeThreadId="astra-b" />);
    await waitFor(() => expect(screen.getByTestId("mailbox-status").textContent).toBe("1 messages loaded"));

    rejectAck(new Error("stale ack 503"));
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("mailbox-status").textContent).toBe("1 messages loaded");
  });

  it("honors claude_ml_context_isolation = false from togglesRes and fails closed when missing or true", async () => {
    let togglesRes: unknown = { toggles: { safety_guardrails: { claude_ml_context_isolation: false } } };
    const client = makeClient({
      loadDirectorySources: vi.fn(async () => makeDir({ togglesRes })),
    });
    render(<ThreadMailboxPanel client={client} activeThreadId="claude-chat" />);
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1").textContent).toContain("Sensitive ML payload"));

    const mlCheckbox = document.querySelector('input[name="ml_tainted"]') as HTMLInputElement;
    fireEvent.click(mlCheckbox);
    const claudeOpt = document.querySelector('option[value="orbis:claude-chat"]') as HTMLOptionElement;
    expect(claudeOpt.disabled).toBe(false);

    // Refresh with togglesRes missing -> fails closed, withholds payload, disables Claude option.
    togglesRes = null;
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1").textContent).toBe(WITHHELD_PAYLOAD_TEXT));
    expect((document.querySelector('option[value="orbis:claude-chat"]') as HTMLOptionElement).disabled).toBe(true);
  });

  it("resets mlIsolationEnabled fail-closed immediately across active-thread and binding transitions", async () => {
    const toggleOff = { toggles: { safety_guardrails: { claude_ml_context_isolation: false } } };
    let resolveNextDir!: (val: MailboxDirectorySources) => void;
    let dirCalls = 0;
    const client = makeClient({
      loadDirectorySources: vi.fn(() => {
        dirCalls++;
        if (dirCalls === 1) return Promise.resolve(makeDir({ togglesRes: toggleOff }));
        return new Promise<MailboxDirectorySources>((res) => { resolveNextDir = res; });
      }),
    });

    const baseThread = {
      id: "main-console",
      title: "Main",
      provider: "codex",
      model: "gpt-6.3-astra",
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
      messages: [],
    };
    const { rerender } = render(
      <WorkbenchChatContext.Provider value={{ thread: baseThread, live: true }}>
        <ThreadMailboxPanel client={client} />
      </WorkbenchChatContext.Provider>,
    );
    await waitFor(() => expect(screen.getByTestId("msg-payload-msg_1").textContent).toContain("Sensitive ML payload"));

    const mlCheckbox = document.querySelector('input[name="ml_tainted"]') as HTMLInputElement;
    const select = document.querySelector('select[name="recipient_select"]') as HTMLSelectElement;
    fireEvent.click(mlCheckbox);
    fireEvent.change(select, { target: { value: "orbis:claude-chat" } });
    expect((document.querySelector('option[value="orbis:claude-chat"]') as HTMLOptionElement).disabled).toBe(false);
    expect(select.value).toBe("orbis:claude-chat");

    // 1. Same-thread binding transition (codex -> claude) while next directory load stays pending.
    rerender(
      <WorkbenchChatContext.Provider
        value={{ thread: { ...baseThread, provider: "claude", model: "claude-opus-5-5" }, live: true }}
      >
        <ThreadMailboxPanel client={client} />
      </WorkbenchChatContext.Provider>,
    );
    expect(screen.getByTestId("msg-payload-msg_1").textContent).toBe(WITHHELD_PAYLOAD_TEXT);
    expect((document.querySelector('option[value="orbis:claude-chat"]') as HTMLOptionElement).disabled).toBe(true);
    expect(select.value).toBe("");

    // Attempting to send to a Claude target during pending revalidation is blocked client-side.
    fireEvent.change(document.querySelector('input[name="custom_to"]')!, { target: { value: "orbis:claude-chat" } });
    fireEvent.change(document.querySelector('input[name="subject"]')!, { target: { value: "ML note" } });
    fireEvent.change(document.querySelector('textarea[name="body"]')!, { target: { value: "Weights" } });
    fireEvent.submit(document.querySelectorAll("form")[1]!);
    await waitFor(() => expect(screen.getByTestId("mailbox-status").textContent).toContain("Claude-bound recipient is disabled"));
    expect(client.sendMessage).not.toHaveBeenCalled();

    // Resolve pending load with toggle still off so we can test active-thread transition next.
    resolveNextDir(makeDir({ togglesRes: toggleOff }));
    await waitFor(() => expect((document.querySelector('option[value="orbis:claude-chat"]') as HTMLOptionElement).disabled).toBe(false));
    fireEvent.change(document.querySelector('input[name="custom_to"]')!, { target: { value: "" } });
    fireEvent.change(select, { target: { value: "orbis:claude-chat" } });
    expect(select.value).toBe("orbis:claude-chat");

    // 2. Active-thread ID transition while directory load stays pending restores fail-closed restrictions immediately.
    rerender(
      <WorkbenchChatContext.Provider
        value={{ thread: { ...baseThread, id: "claude-chat", provider: "claude", model: "claude-opus-5-5" }, live: true }}
      >
        <ThreadMailboxPanel client={client} />
      </WorkbenchChatContext.Provider>,
    );
    expect((document.querySelector('option[value="orbis:claude-chat"]') as HTMLOptionElement).disabled).toBe(true);
    expect(select.value).toBe("");
    fireEvent.change(document.querySelector('input[name="custom_to"]')!, { target: { value: "orbis:claude-chat" } });
    fireEvent.submit(document.querySelectorAll("form")[1]!);
    await waitFor(() => expect(screen.getByTestId("mailbox-status").textContent).toContain("Claude-bound recipient is disabled"));
    expect(client.sendMessage).not.toHaveBeenCalled();

    // 3. Direct hook render snapshot verifies first transition render (pre-effect) uses effectiveMlIsolation = true.
    cleanup();
    const snapshots: Array<{ mlIsolationEnabled: boolean; recipientSelect: string; claudeView: boolean }> = [];
    let latestState!: ReturnType<typeof useThreadMailbox>;
    const hookClient = makeClient({
      loadDirectorySources: vi.fn(async () => makeDir({ togglesRes: toggleOff })),
    });
    function Harness(props: { liveActiveId: string; activeThreadProvider: string; activeThreadModel: string }) {
      const st = useThreadMailbox({ client: hookClient, ...props });
      latestState = st;
      snapshots.push({
        mlIsolationEnabled: st.mlIsolationEnabled,
        recipientSelect: st.recipientSelect,
        claudeView: st.claudeView,
      });
      return null;
    }
    const hookView = render(
      <Harness liveActiveId="main-console" activeThreadProvider="codex" activeThreadModel="gpt-6.3-astra" />,
    );
    await waitFor(() => expect(latestState.mlIsolationEnabled).toBe(false));
    act(() => {
      latestState.onRecipientSelectChange("orbis:claude-chat");
      latestState.setMlToggle(true);
    });
    await waitFor(() => expect(latestState.recipientSelect).toBe("orbis:claude-chat"));

    const beforeBindingCount = snapshots.length;
    hookView.rerender(
      <Harness liveActiveId="main-console" activeThreadProvider="claude" activeThreadModel="claude-opus-5-5" />,
    );
    expect(snapshots[beforeBindingCount]).toEqual({
      mlIsolationEnabled: true,
      recipientSelect: "",
      claudeView: true,
    });

    await waitFor(() => expect(latestState.mlIsolationEnabled).toBe(false));
    act(() => {
      latestState.onRecipientSelectChange("orbis:claude-chat");
    });
    await waitFor(() => expect(latestState.recipientSelect).toBe("orbis:claude-chat"));

    const beforeActiveCount = snapshots.length;
    hookView.rerender(
      <Harness liveActiveId="claude-chat" activeThreadProvider="claude" activeThreadModel="claude-opus-5-5" />,
    );
    expect(snapshots[beforeActiveCount]).toEqual({
      mlIsolationEnabled: true,
      recipientSelect: "",
      claudeView: true,
    });
  });
});
