// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ThreadLifecycleEvaluation } from "../../generated/v1-lifecycle";
import type {
  BookmarkRestoreBundle,
  ThreadBookmarkResponse,
  ThreadBookmarkSaveResponse,
  ThreadClearResponse,
} from "../../generated/v1-threads";
import type { ThreadHealthResponse, ThreadProfileResponse } from "../../generated/v1-work";
import { ContextLifecyclePanel } from "./ContextLifecyclePanel";
import { isPolicyConflictError, parseThreadKey, type LifecycleClient } from "./lifecycleClient";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function makeProfile(key: string, extra: Partial<ThreadProfileResponse> = {}): ThreadProfileResponse {
  return {
    schema_version: 1,
    thread_key: key,
    revision: 1,
    bindings: { ml_claude_excluded: false },
    overrides: {},
    overridden_fields: [],
    effective_policy: {
      auto_compact_enabled: true,
      auto_compact_threshold_pct: 75,
      compact_rearm_pct: 60,
      auto_clear_threshold_pct: 90,
    },
    runtime: {
      hysteresis_armed: true,
      token_source: "unknown",
      observed_context_pct: null,
      prior_compactions: 0,
      generation: 1,
      last_bookmark_sha: null,
    },
    ...extra,
  };
}

function makeHealth(key: string, extra: Partial<ThreadHealthResponse> = {}): ThreadHealthResponse {
  return {
    schema_version: 1,
    thread_key: key,
    revision: 1,
    effective_policy: {},
    runtime: {
      hysteresis_armed: true,
      token_source: "unknown",
      observed_context_pct: null,
      prior_compactions: 1,
      generation: 2,
      last_clear_blocked_reason: null,
      last_bookmark_sha: null,
    },
    warnings: [],
    ...extra,
  };
}

function makeBookmark(key: string, sha: string | null = null): ThreadBookmarkResponse {
  if (!sha) {
    return {
      schema_version: 1,
      thread_key: key,
      bookmark: null,
      content_sha256: null,
      restore_state: { generation: 0, needs_restore: false },
    };
  }
  return {
    schema_version: 1,
    thread_key: key,
    content_sha256: sha,
    markdown_path: "/tmp/bm.md",
    markdown_preview: "Saved preview",
    bookmark: {
      schema_version: 1,
      thread_key: key,
      generation: 2,
      revision: 1,
      saved_at: "2026-01-01T00:00:00Z",
      source: "manual",
      summary: "Saved summary",
      content_sha256: sha,
    },
    restore_state: { generation: 2, needs_restore: true, last_bookmark_sha: sha },
  };
}

function makeClient(overrides: Partial<LifecycleClient> = {}): LifecycleClient {
  return {
    getProfile: vi.fn(async (key) => makeProfile(key)),
    patchProfile: vi.fn(async (key, patch) =>
      makeProfile(key, {
        overrides: patch.overrides ?? {},
        overridden_fields: patch.overrides ? Object.keys(patch.overrides) : [],
      }),
    ),
    getHealth: vi.fn(async (key) => makeHealth(key)),
    getBookmark: vi.fn(async (key) => makeBookmark(key)),
    saveBookmark: vi.fn(async (key, req): Promise<ThreadBookmarkSaveResponse> => ({
      schema_version: 1,
      thread_key: key,
      content_sha256: "sha-new-1234567890",
      markdown_sha256: "md-1",
      markdown_preview: req.summary,
      paths: { json_path: "/tmp/bm.json", markdown_path: "/tmp/bm.md" },
      bookmark: {
        schema_version: 1,
        thread_key: key,
        generation: 3,
        revision: 1,
        saved_at: "2026-01-01T00:00:00Z",
        source: "manual",
        summary: req.summary,
        content_sha256: "sha-new-1234567890",
      },
    })),
    clearThread: vi.fn(async (nativeId, body): Promise<ThreadClearResponse> => ({
      schema_version: 1,
      thread: {
        id: nativeId,
        title: "Main",
        provider: "codex",
        model: "gpt-6.3-astra",
        created_at: "2026-01-01T00:00:00Z",
        updated_at: "2026-01-01T00:01:00Z",
        messages: [{ id: "m_handoff", role: "system", content: body.handoff_summary, created_at: "2026-01-01T00:01:00Z" }],
        clear_events: [{ cleared_at: "2026-01-01T00:01:00Z", cleared_count: 5, handoff_message_id: "m_handoff" }],
      },
    })),
    restoreBookmark: vi.fn(async (key): Promise<BookmarkRestoreBundle> => ({
      schema_version: 1,
      thread_key: key,
      generation: 2,
      content_sha256: "sha-bm-1234567890",
      markdown_sha256: "md-1",
      paths: { json_path: "/tmp/bm.json", markdown_path: "/tmp/bm.md" },
      restore_prompt: "Resume from bookmark gen 2",
      bookmark: {
        schema_version: 1,
        thread_key: key,
        generation: 2,
        revision: 1,
        saved_at: "2026-01-01T00:00:00Z",
        source: "manual",
        summary: "Saved summary",
        content_sha256: "sha-bm-1234567890",
      },
    })),
    evaluateLifecycle: vi.fn(async (): Promise<ThreadLifecycleEvaluation> => ({
      decision: "compact",
      trigger_hit: true,
      next_armed: false,
      rearm_tokens: 120000,
      hard_clear_tokens: 190000,
      ideal_trigger_tokens: 150000,
      require_bookmark_verified: false,
      reason_codes: ["threshold_reached"],
      cost_comparison: {
        compact_effective_tokens: 40000,
        clear_restore_effective_tokens: 25000,
        estimated_savings_tokens: 15000,
        estimated_savings_pct: 37.5,
        drift_score: 0.1,
        cache_impact: { cold_rebuild_tokens: 1000, prefix_bust_tokens: 500, read_multiplier: 0.1, write_multiplier: 1.25 },
      },
    })),
    getNativeThread: vi.fn(async (nativeId) => ({
      id: nativeId,
      messages: [{ id: "m_last_1", role: "assistant", content: "Done" }],
    })),
    ...overrides,
  };
}

describe("ContextLifecyclePanel", () => {
  it("parses valid orbis/t3 keys and rejects unsafe keys", () => {
    expect(parseThreadKey("main-console")).toEqual({ key: "orbis:main-console", kind: "orbis", nativeId: "main-console" });
    expect(parseThreadKey("t3:mcp:launch:1")).toEqual({ key: "t3:mcp:launch:1", kind: "t3", nativeId: null });
    expect(() => parseThreadKey("t3:a%3Ab")).toThrow();
    expect(() => parseThreadKey("../bad")).toThrow();
  });

  it("renders unknown observed context as em-dash, ML badge, warnings, and overridden markers", async () => {
    const client = makeClient({
      getProfile: vi.fn(async (k) =>
        makeProfile(k, {
          bindings: { ml_claude_excluded: true },
          overrides: { auto_compact_threshold_pct: 70 },
          overridden_fields: ["auto_compact_threshold_pct"],
        }),
      ),
      getHealth: vi.fn(async (k) => makeHealth(k, { warnings: ["worktree_missing"] })),
    });
    render(<ContextLifecyclePanel client={client} />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("Loaded lifecycle state"));
    expect(screen.getByTestId("lifecycle-ml-badge").textContent).toContain("ML-Isolated");
    expect(screen.getByTestId("lifecycle-health-summary").textContent).toContain("Observed context: —");
    expect(screen.getByTestId("lifecycle-health-warnings").textContent).toContain("worktree_missing");
    const row = document.querySelector('[data-field="auto_compact_threshold_pct"]');
    expect(row?.getAttribute("data-overridden")).toBe("true");
  });

  it("preserves dirty profile drafts across refresh and PATCHes only edited fields", async () => {
    const client = makeClient();
    render(<ContextLifecyclePanel client={client} />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("Loaded lifecycle state"));

    const pctInput = document.querySelector('input[name="auto_compact_threshold_pct"]') as HTMLInputElement;
    fireEvent.change(pctInput, { target: { value: "72" } });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(client.getProfile).toHaveBeenCalledTimes(2));
    expect(pctInput.value).toBe("72");

    fireEvent.click(screen.getByRole("button", { name: "Save profile" }));
    await waitFor(() => expect(client.patchProfile).toHaveBeenCalledTimes(1));
    expect(client.patchProfile).toHaveBeenCalledWith("orbis:main-console", {
      overrides: { auto_compact_threshold_pct: 72 },
    });
  });

  it("keeps Reset overrides enabled on 409 invalid_effective_policy while preserving unsaved draft", async () => {
    let conflict = true;
    const client = makeClient({
      getProfile: vi.fn(async (k) => {
        if (conflict) {
          throw { code: "http_error", daemon_code: "invalid_effective_policy", http_status: 409, message: "invalid" };
        }
        return makeProfile(k);
      }),
      patchProfile: vi.fn(async (k, patch) => {
        if (patch.overrides === null) conflict = false;
        return makeProfile(k);
      }),
    });
    render(<ContextLifecyclePanel client={client} />);
    await waitFor(() =>
      expect(screen.getByTestId("lifecycle-profile-error").textContent).toContain("409 invalid_effective_policy"),
    );

    const saveBtn = screen.getByRole("button", { name: "Save profile" }) as HTMLButtonElement;
    const resetBtn = screen.getByRole("button", { name: "Reset overrides" }) as HTMLButtonElement;
    expect(saveBtn.disabled).toBe(true);
    expect(resetBtn.disabled).toBe(false);

    fireEvent.click(resetBtn);
    await waitFor(() => expect(client.patchProfile).toHaveBeenCalledWith("orbis:main-console", { overrides: null }));
    await waitFor(() => expect(saveBtn.disabled).toBe(false));
  });

  it("evaluates lifecycle, disables clear for t3 threads, and handles restore + conflict invalidation", async () => {
    const sha = "sha-bm-1234567890";
    const rt = {
      hysteresis_armed: true,
      token_source: "reported" as const,
      observed_context_pct: 64,
      prior_compactions: 1,
      generation: 2,
      last_bookmark_sha: sha,
    };
    const client = makeClient({
      getProfile: vi.fn(async (k) => makeProfile(k, { runtime: rt })),
      getBookmark: vi.fn(async (k) => makeBookmark(k, sha)),
      getHealth: vi.fn(async (k) => makeHealth(k, { runtime: rt })),
    });
    const copied: string[] = [];
    render(
      <ContextLifecyclePanel
        client={client}
        confirmAction={() => true}
        copyToClipboard={async (text) => { copied.push(text); }}
      />,
    );
    await waitFor(() => expect(screen.getByTestId("lifecycle-bookmark-info").textContent).toContain("Needs restore"));

    fireEvent.click(screen.getByRole("button", { name: "Evaluate lifecycle" }));
    await waitFor(() => expect(screen.getByTestId("lifecycle-eval-output").textContent).toContain("decision: compact"));
    expect(client.evaluateLifecycle).toHaveBeenCalledWith(
      "orbis:main-console",
      expect.objectContaining({ provider: "codex", model: "gpt-6.3-astra", context_window: 200000, current_tokens: 150000 }),
    );

    fireEvent.click(screen.getByRole("button", { name: "Restore bookmark" }));
    await waitFor(() => expect(screen.getByTestId("lifecycle-restore-prompt").textContent).toContain("Resume from bookmark"));
    expect(screen.getByTestId("lifecycle-bookmark-info").textContent).toContain("Restored/current");
    fireEvent.click(screen.getByRole("button", { name: "Copy restore prompt" }));
    await waitFor(() => expect(copied).toEqual(["Resume from bookmark gen 2"]));

    // Switch to t3:* thread: clears restore prompt and disables native clear.
    const keyInput = document.querySelector('input[name="thread_key"]') as HTMLInputElement;
    fireEvent.change(keyInput, { target: { value: "t3:mcp:thread-1" } });
    expect(screen.queryByTestId("lifecycle-restore-prompt")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Load thread" }));
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("t3:mcp:thread-1"));
    expect((screen.getByRole("button", { name: "Clear native thread" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("clears native thread after confirmation and handles 409 restore_already_in_flight", async () => {
    const sha = "sha-bm-1234567890";
    const client = makeClient({
      getBookmark: vi.fn(async (k) => makeBookmark(k, sha)),
      restoreBookmark: vi.fn(async () => {
        throw { code: "http_error", daemon_code: "restore_already_in_flight", http_status: 409, message: "in flight" };
      }),
    });
    render(<ContextLifecyclePanel client={client} confirmAction={() => true} />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("Loaded lifecycle state"));

    fireEvent.click(screen.getByRole("button", { name: "Restore bookmark" }));
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("restore_already_in_flight"));

    const handoff = document.querySelector('textarea[name="clear_handoff"]') as HTMLTextAreaElement;
    fireEvent.change(handoff, { target: { value: "Carry forward state" } });
    fireEvent.click(screen.getByRole("button", { name: "Clear native thread" }));
    await waitFor(() => expect(client.clearThread).toHaveBeenCalledWith("main-console", {
      expected_last_message_id: "m_last_1",
      handoff_summary: "Carry forward state",
    }));
  });

  it("classifies 409 policy conflict strictly by daemon_code when present", () => {
    expect(isPolicyConflictError({ http_status: 409, daemon_code: "invalid_effective_policy" })).toBe(true);
    expect(isPolicyConflictError({ http_status: 409, daemon_code: "conflict" })).toBe(false);
    expect(isPolicyConflictError({ http_status: 409, daemon_code: "restore_already_in_flight" })).toBe(false);
    expect(isPolicyConflictError({ http_status: 409, message: "conflict" })).toBe(true);
    expect(isPolicyConflictError(new Error("HTTP 409"))).toBe(true);
  });

  it("locks mutation controls on PATCH 409 and preserves unsaved draft across Reset -> 503 -> keyInput edit -> 200 refresh", async () => {
    let profileCalls = 0;
    let shouldFail503 = false;
    const client = makeClient({
      getProfile: vi.fn(async (k) => {
        profileCalls++;
        if (shouldFail503) {
          throw { code: "http_error", http_status: 503, message: "daemon busy" };
        }
        return makeProfile(k);
      }),
      patchProfile: vi.fn(async (k, patch) => {
        if (patch.overrides === null) {
          shouldFail503 = true;
          return makeProfile(k);
        }
        if (profileCalls === 1) {
          throw { code: "http_error", daemon_code: "invalid_effective_policy", http_status: 409, message: "bad policy" };
        }
        return makeProfile(k, {
          overrides: patch.overrides ?? {},
          overridden_fields: patch.overrides ? Object.keys(patch.overrides) : [],
        });
      }),
    });

    render(<ContextLifecyclePanel client={client} />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("Loaded lifecycle state"));

    const pctInput = document.querySelector('input[name="auto_compact_threshold_pct"]') as HTMLInputElement;
    const saveBtn = screen.getByRole("button", { name: "Save profile" }) as HTMLButtonElement;
    const resetBtn = screen.getByRole("button", { name: "Reset overrides" }) as HTMLButtonElement;
    const evalBtn = screen.getByRole("button", { name: "Evaluate lifecycle" }) as HTMLButtonElement;
    const keyInput = document.querySelector('input[name="thread_key"]') as HTMLInputElement;

    fireEvent.change(pctInput, { target: { value: "72" } });
    fireEvent.click(saveBtn);

    // PATCH 409 locks mutation/evaluate controls, keeps draft, enables Reset overrides.
    await waitFor(() =>
      expect(screen.getByTestId("lifecycle-profile-error").textContent).toContain("409 invalid_effective_policy"),
    );
    expect(saveBtn.disabled).toBe(true);
    expect(evalBtn.disabled).toBe(true);
    expect(pctInput.disabled).toBe(true);
    expect(pctInput.value).toBe("72");
    expect(resetBtn.disabled).toBe(false);

    // Reset overrides succeeds -> reload hits 503 -> draft still preserved.
    fireEvent.click(resetBtn);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("reload failed"));
    expect(pctInput.value).toBe("72");
    expect(saveBtn.disabled).toBe(true);

    // Intervening keyInput edit and revert before 200 refresh still preserves draft.
    fireEvent.change(keyInput, { target: { value: "orbis:other" } });
    fireEvent.change(keyInput, { target: { value: "orbis:main-console" } });
    shouldFail503 = false;
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(saveBtn.disabled).toBe(false));
    expect(pctInput.value).toBe("72");

    // Subsequent Save profile sends preserved dirty field.
    fireEvent.click(saveBtn);
    await waitFor(() => expect(client.patchProfile).toHaveBeenLastCalledWith("orbis:main-console", {
      overrides: { auto_compact_threshold_pct: 72 },
    }));
  });

  it("does not render restorePrompt or Restored/current if keyInput changes or refreshHealth hits 409 mid-flight", async () => {
    const sha = "sha-bm-1234567890";
    const rt = {
      hysteresis_armed: true,
      token_source: "reported" as const,
      observed_context_pct: 64,
      prior_compactions: 1,
      generation: 2,
      last_bookmark_sha: sha,
    };
    let resolveHealth!: (v: ThreadHealthResponse) => void;
    let healthCalls = 0;
    const client = makeClient({
      getProfile: vi.fn(async (k) => makeProfile(k, { runtime: rt })),
      getBookmark: vi.fn(async (k) => makeBookmark(k, sha)),
      getHealth: vi.fn((k) => {
        healthCalls++;
        if (healthCalls === 2) {
          return new Promise<ThreadHealthResponse>((res) => { resolveHealth = res; });
        }
        return Promise.resolve(makeHealth(k, { runtime: rt }));
      }),
    });

    render(<ContextLifecyclePanel client={client} />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-bookmark-info").textContent).toContain("Needs restore"));

    fireEvent.click(screen.getByRole("button", { name: "Restore bookmark" }));
    await waitFor(() => expect(healthCalls).toBe(2));

    // Edit keyInput mid-flight before refreshHealth completes.
    const keyInput = document.querySelector('input[name="thread_key"]') as HTMLInputElement;
    fireEvent.change(keyInput, { target: { value: "orbis:other-thread" } });
    resolveHealth(makeHealth("orbis:main-console", { runtime: rt }));

    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("Restored bookmark"));
    expect(screen.queryByTestId("lifecycle-restore-prompt")).toBeNull();
    expect(screen.getByTestId("lifecycle-bookmark-info").textContent).not.toContain("Restored/current");

    // Now test 409 conflict during refreshHealth on restore.
    cleanup();
    let health2Calls = 0;
    const conflictClient = makeClient({
      getProfile: vi.fn(async (k) => makeProfile(k, { runtime: rt })),
      getBookmark: vi.fn(async (k) => makeBookmark(k, sha)),
      getHealth: vi.fn(async (k) => {
        health2Calls++;
        if (health2Calls === 2) {
          throw { code: "http_error", daemon_code: "invalid_effective_policy", http_status: 409, message: "conflict" };
        }
        return makeHealth(k, { runtime: rt });
      }),
    });
    render(<ContextLifecyclePanel client={conflictClient} />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-bookmark-info").textContent).toContain("Needs restore"));

    fireEvent.click(screen.getByRole("button", { name: "Restore bookmark" }));
    await waitFor(() =>
      expect(screen.getByTestId("lifecycle-profile-error").textContent).toContain("409 invalid_effective_policy"),
    );
    expect(screen.queryByTestId("lifecycle-restore-prompt")).toBeNull();
    expect(screen.getByTestId("lifecycle-bookmark-info").textContent).not.toContain("Restored/current");
    expect((screen.getByRole("button", { name: "Save profile" }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: "Reset overrides" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("refcounts busy across overlapping loads and does not let superseded Thread A overwrite Thread B status", async () => {
    let resolveSlowA!: (v: ThreadProfileResponse) => void;
    let resolveB!: (v: ThreadProfileResponse) => void;
    const client = makeClient({
      getProfile: vi.fn((k) => {
        if (k === "orbis:thread-a") {
          return new Promise<ThreadProfileResponse>((res) => { resolveSlowA = res; });
        }
        return new Promise<ThreadProfileResponse>((res) => { resolveB = res; });
      }),
    });

    const { rerender } = render(<ContextLifecyclePanel client={client} activeThreadId="thread-a" />);
    const refreshBtn = screen.getByRole("button", { name: "Refresh" }) as HTMLButtonElement;
    expect(refreshBtn.disabled).toBe(true);

    rerender(<ContextLifecyclePanel client={client} activeThreadId="thread-b" />);
    resolveSlowA(makeProfile("orbis:thread-a"));
    await new Promise((r) => setTimeout(r, 20));
    // Thread B is still in flight so busy stays true and Thread A does not overwrite status.
    expect(refreshBtn.disabled).toBe(true);
    expect(screen.getByTestId("lifecycle-status").textContent).not.toContain("Superseded");

    resolveB(makeProfile("orbis:thread-b"));
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("Loaded lifecycle state for orbis:thread-b"));
    expect(refreshBtn.disabled).toBe(false);
  });

  it("suppresses superseded status from nested reloads in reset, clear, restore, and save bookmark", async () => {
    // 1. Superseded Reset overrides nested reload.
    let resetReloadResolve!: (v: ThreadProfileResponse) => void;
    let aCalls = 0;
    const resetClient = makeClient({
      getProfile: vi.fn((k) => {
        if (k === "orbis:thread-a") {
          aCalls++;
          if (aCalls === 1) {
            return Promise.reject({ code: "http_error", daemon_code: "invalid_effective_policy", http_status: 409, message: "bad" });
          }
          return new Promise<ThreadProfileResponse>((res) => { resetReloadResolve = res; });
        }
        return Promise.resolve(makeProfile(k));
      }),
    });
    const view1 = render(<ContextLifecyclePanel client={resetClient} activeThreadId="thread-a" />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-profile-error").textContent).toContain("409"));
    fireEvent.click(screen.getByRole("button", { name: "Reset overrides" }));
    await waitFor(() => expect(aCalls).toBe(2));

    view1.rerender(<ContextLifecyclePanel client={resetClient} activeThreadId="thread-b" />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toBe("Loaded lifecycle state for orbis:thread-b"));
    resetReloadResolve(makeProfile("orbis:thread-a"));
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("lifecycle-status").textContent).toBe("Loaded lifecycle state for orbis:thread-b");
    cleanup();

    // 2. Superseded Clear nested reload.
    let clearReloadResolve!: (v: ThreadProfileResponse) => void;
    let clearACalls = 0;
    const clearClient = makeClient({
      getProfile: vi.fn((k) => {
        if (k === "orbis:thread-a") {
          clearACalls++;
          if (clearACalls === 2) {
            return new Promise<ThreadProfileResponse>((res) => { clearReloadResolve = res; });
          }
        }
        return Promise.resolve(makeProfile(k));
      }),
    });
    const view2 = render(<ContextLifecyclePanel client={clearClient} activeThreadId="thread-a" confirmAction={() => true} />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("orbis:thread-a"));
    fireEvent.change(document.querySelector('textarea[name="clear_handoff"]')!, { target: { value: "Handoff" } });
    fireEvent.click(screen.getByRole("button", { name: "Clear native thread" }));
    await waitFor(() => expect(clearACalls).toBe(2));

    view2.rerender(<ContextLifecyclePanel client={clearClient} activeThreadId="thread-b" confirmAction={() => true} />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toBe("Loaded lifecycle state for orbis:thread-b"));
    clearReloadResolve(makeProfile("orbis:thread-a"));
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("lifecycle-status").textContent).toBe("Loaded lifecycle state for orbis:thread-b");
    cleanup();

    // 3. Superseded Restore nested reload (bookmark changed mid-restore).
    const shaA = "sha-bm-1234567890";
    let restoreReloadResolve!: (v: ThreadProfileResponse) => void;
    let restoreACalls = 0;
    let restoreHealthCalls = 0;
    const restoreClient = makeClient({
      getProfile: vi.fn((k) => {
        if (k === "orbis:thread-a") {
          restoreACalls++;
          if (restoreACalls === 2) {
            return new Promise<ThreadProfileResponse>((res) => { restoreReloadResolve = res; });
          }
        }
        return Promise.resolve(makeProfile(k));
      }),
      getBookmark: vi.fn(async (k) => makeBookmark(k, k === "orbis:thread-a" ? shaA : null)),
      getHealth: vi.fn(async (k) => {
        if (k === "orbis:thread-a") {
          restoreHealthCalls++;
          if (restoreHealthCalls === 2) {
            return makeHealth(k, {
              runtime: {
                hysteresis_armed: true,
                token_source: "reported",
                observed_context_pct: 50,
                prior_compactions: 1,
                generation: 3,
                last_clear_blocked_reason: null,
                last_bookmark_sha: "sha-drifted-9999",
              },
            });
          }
        }
        return makeHealth(k);
      }),
    });
    const view3 = render(<ContextLifecyclePanel client={restoreClient} activeThreadId="thread-a" />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-bookmark-info").textContent).toContain("Needs restore"));
    fireEvent.click(screen.getByRole("button", { name: "Restore bookmark" }));
    await waitFor(() => expect(restoreACalls).toBe(2));

    view3.rerender(<ContextLifecyclePanel client={restoreClient} activeThreadId="thread-b" />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toBe("Loaded lifecycle state for orbis:thread-b"));
    restoreReloadResolve(makeProfile("orbis:thread-a"));
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("lifecycle-status").textContent).toBe("Loaded lifecycle state for orbis:thread-b");
    cleanup();

    // 4. Superseded Save bookmark health refresh.
    let saveHealthResolve!: (v: ThreadHealthResponse) => void;
    let saveHealthCalls = 0;
    const saveClient = makeClient({
      getHealth: vi.fn((k) => {
        if (k === "orbis:thread-a") {
          saveHealthCalls++;
          if (saveHealthCalls === 2) {
            return new Promise<ThreadHealthResponse>((res) => { saveHealthResolve = res; });
          }
        }
        return Promise.resolve(makeHealth(k));
      }),
    });
    const view4 = render(<ContextLifecyclePanel client={saveClient} activeThreadId="thread-a" />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toContain("orbis:thread-a"));
    fireEvent.change(document.querySelector('textarea[name="bookmark_summary"]')!, { target: { value: "Checkpoint" } });
    fireEvent.click(screen.getByRole("button", { name: "Save bookmark" }));
    await waitFor(() => expect(saveHealthCalls).toBe(2));

    view4.rerender(<ContextLifecyclePanel client={saveClient} activeThreadId="thread-b" />);
    await waitFor(() => expect(screen.getByTestId("lifecycle-status").textContent).toBe("Loaded lifecycle state for orbis:thread-b"));
    saveHealthResolve(makeHealth("orbis:thread-a"));
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("lifecycle-status").textContent).toBe("Loaded lifecycle state for orbis:thread-b");
  });
});
