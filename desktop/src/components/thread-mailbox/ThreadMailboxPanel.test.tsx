// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AckMessageResponse, MessageEnvelope, PollMessagesResponse } from "../../generated/v1-mailbox";
import type { ThreadProfileResponse } from "../../generated/v1-work";
import { ThreadMailboxPanel, WITHHELD_PAYLOAD_TEXT } from "./ThreadMailboxPanel";
import type { MailboxClient, MailboxDirectorySources } from "./mailboxClient";
import { isClaudeText, verifiedBinding } from "./mailboxIsolation";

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
    expect(isClaudeText("oPus")).toBe(false);
    expect(isClaudeText("codex-astra")).toBe(false);
    expect(verifiedBinding("codex", "gpt-6.3-astra")).toBe(true);
    expect(verifiedBinding("codex_2", "gpt-6.3-astra")).toBe(true);
    expect(verifiedBinding(" codex_2", "gpt-6.3-astra")).toBe(false);
    expect(verifiedBinding("\uFEFFcodex", "gpt-6.3-astra")).toBe(false);
    expect(verifiedBinding("agy", "gemini-4-neon")).toBe(true);
    expect(verifiedBinding("claude", "claude-opus-5-5")).toBe(false);
    expect(verifiedBinding("codex", "gpt-6.2-sol")).toBe(false);
  });
});

describe("ThreadMailboxPanel", () => {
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
});
