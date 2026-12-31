import { V1_ROUTES } from "./generated/v1-client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { autoTaskRoutingClient } from "./components/auto-task-routing/autoTaskRoutingClient";
import { api, OFFLINE } from "./api";
import {
  BROWSER_AUTH_REFRESH_MAX_RETRIES,
  BROWSER_FETCH_TIMEOUT_MS,
  browserCreateSchedule,
  browserDaemonFetchJson,
  browserDeleteSchedule,
  browserGetDashboardSnapshot,
  browserGetHealth,
  browserGetThread,
  browserGetThreadPage,
  browserListSchedules,
  browserListThreads,
  browserPatchSchedule,
  browserSendMailboxMessage,
  browserSendWebPrompt,
  browserTranscribeAudio,
  browserUploadAttachment,
  isBrowserDaemonActive,
  isBrowserHostedOrigin,
  probeBrowserDaemon,
  resetBrowserDaemonProbeCache,
  ROUTE_COOKIE_REFRESH,
  ROUTE_DASHBOARD_SNAPSHOT,
  ROUTE_HEALTH,
  ROUTE_PROVIDERS,
  ROUTE_SCHEDULES,
  ROUTE_THREADS,
  ROUTE_WEB_PROMPT,
} from "./browserDaemonTransport";
import { scheduleClient } from "./components/scheduled-tasks/scheduleClient";
import { connectionOutcome, fetchSourcedDashboard, getDaemonThread, listDaemonThreads } from "./daemonApi";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

const timestamp = "2026-12-19T00:00:00Z";
const detail = {
  id: "thr_1", title: "Main", provider: "codex", model: "test",
  created_at: timestamp, updated_at: timestamp, messages: [],
};

function setBrowserLocation(protocol: string | null) {
  if (protocol === null) {
    vi.unstubAllGlobals();
    return;
  }
  vi.stubGlobal("window", { location: { protocol } });
}

describe("browserDaemonTransport", () => {
  const fetchMock = vi.fn<typeof fetch>();

  beforeEach(() => {
    resetBrowserDaemonProbeCache();
    tauriMocks.isTauri.mockReset();
    tauriMocks.isTauri.mockReturnValue(false);
    tauriMocks.invoke.mockReset();
    fetchMock.mockReset();
    setBrowserLocation("http:");
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    resetBrowserDaemonProbeCache();
    vi.unstubAllGlobals();
  });

  it("validates full and paginated details before exposing a transcript", async () => {
    const message = { id: "m", role: "user", content: "one", created_at: timestamp };
    const thread = { ...detail, messages: [message] };
    const page = { schema_version: 1, thread, older_cursor: "aa22", has_more: true };
    fetchMock.mockResolvedValueOnce(jsonResponse(page));
    expect(await browserGetThreadPage(detail.id)).toEqual({ thread, older_cursor: "aa22", has_more: true });
    for (const change of [
      { id: "another" }, { messages: undefined }, { messages: {} }, { messages: [message, message] },
      { messages: [{ ...message, role: "invalid" }] }, { messages: [{ ...message, content: [] }] },
      { messages: [{ ...message, partial: 1 }] }, { messages: [{ ...message, metadata: { upload_ids: 2 } }] },
      { messages: [{ ...message, id: "" }] }, { messages: [{ ...message, created_at: null }] },
      { title: {} }, { model: undefined }, { provider: null }, { updated_at: 1 }, { pinned: "true" },
      { clear_events: [{}] },
    ]) {
      const bad = { ...thread, ...change };
      fetchMock.mockResolvedValueOnce(jsonResponse({ ...page, thread: bad }))
        .mockResolvedValueOnce(jsonResponse({ schema_version: 1, thread: bad }));
      await expect(browserGetThreadPage(detail.id)).rejects.toMatchObject({ code: "malformed_response" });
      await expect(browserGetThread(detail.id)).rejects.toMatchObject({ code: "malformed_response" });
    }
    for (const change of [
      { older_cursor: null }, { older_cursor: "AA00" }, { older_cursor: "" }, { older_cursor: "12z5" },
      { older_cursor: "abc" }, { older_cursor: undefined }, { has_more: false }, { thread: detail },
    ]) {
      fetchMock.mockResolvedValueOnce(jsonResponse({ ...page, ...change }));
      await expect(browserGetThreadPage(detail.id, "aa00")).rejects.toMatchObject({ code: "malformed_response" });
    }
  });

  it("detects http:/https: origins and verifies live fw-daemon via GET /v1/health", async () => {
    expect(isBrowserHostedOrigin()).toBe(true);
    fetchMock.mockResolvedValueOnce(
      jsonResponse({ schema_version: 1, ok: true, service: "fw-daemon", version: "0.4.0" }),
    );

    const reachable = await probeBrowserDaemon();
    expect(reachable).toBe(true);
    expect(isBrowserDaemonActive()).toBe(true);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(ROUTE_HEALTH);
    expect(init?.credentials).toBe("same-origin");
    expect(init?.method).toBe("GET");

    // Subsequent call within TTL uses cache instead of re-probing.
    expect(await probeBrowserDaemon()).toBe(true);
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("reads and patches routing rules via the generated toggle routes", async () => {
    const settings = {
      schema_version: 1,
      toggles: { auto_routing_rules: [] },
      auto_routing_models: { light: [], standard: [], complex: [] },
    };
    fetchMock.mockResolvedValueOnce(jsonResponse(settings)).mockResolvedValueOnce(jsonResponse(settings));
    await autoTaskRoutingClient.load();
    await autoTaskRoutingClient.save([]);
    expect(fetchMock.mock.calls.map(([url, init]) => [url, init?.method, init?.body])).toEqual([
      [V1_ROUTES.getToggles, "GET", undefined],
      [V1_ROUTES.patchToggles, "PATCH", JSON.stringify(settings.toggles)],
    ]);
  });

  it("uploads attachments and transcribes audio via same-origin POST routes", async () => {
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ ok: true, schema_version: 1, upload_id: "att-abc.png", name: "a.png", mime: "image/png", bytes: 3 }))
      .mockResolvedValueOnce(jsonResponse({ ok: true, text: "hello world" }));
    const up = await browserUploadAttachment("data:image/png;base64,AAAA", "a.png");
    expect(up).toEqual({ upload_id: "att-abc.png", name: "a.png", mime: "image/png", bytes: 3 });
    expect(fetchMock.mock.calls[0][1]).toMatchObject({
      body: JSON.stringify({ data_url: "data:image/png;base64,AAAA", name: "a.png" }),
      credentials: "same-origin", redirect: "error", mode: "same-origin",
    });
    expect(await browserTranscribeAudio("data:audio/webm;base64,AAAA")).toBe("hello world");
    expect(fetchMock.mock.calls.map(([url, init]) => [url, init?.method])).toEqual([
      [V1_ROUTES.postAttachments, "POST"],
      [V1_ROUTES.postTranscribe, "POST"],
    ]);
  });

  it("surfaces a clear error when no transcription backend is configured", async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ ok: false, error: "transcribe_backend_unconfigured" }, 503));
    await expect(browserTranscribeAudio("data:audio/webm;base64,AAAA")).rejects.toBeTruthy();
  });

  it("uses same-origin credentials for snapshot, threads, prompt, and schedule endpoints", async () => {
    fetchMock
      .mockResolvedValueOnce(
        jsonResponse({
          schema_version: 1,
          captured_at: "2026-12-10T10:00:00Z",
          status: { health: "running", weekly_pct: 42 },
          pacing: { weekly_pct: 42 },
          providers: { claude: { ok: true } },
        }),
      )
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, threads: [{ id: "thr_1", title: "Main" }] }))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, thread: detail }))
      .mockResolvedValueOnce(jsonResponse({ ok: true, reply: "pong" }))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, schedules: [] }))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, schedule: { id: "sched_1" } }, 201))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, schedule: { id: "sched_1", status: "paused" } }))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, deleted: true }));

    const snap = await browserGetDashboardSnapshot();
    expect(snap.status).toEqual({ health: "running", weekly_pct: 42 });

    const threads = await browserListThreads();
    expect(threads).toHaveLength(1);
    expect(threads[0].id).toBe("thr_1");

    const thread = await browserGetThread("thr_1");
    expect(thread.id).toBe("thr_1");

    const promptRes = await browserSendWebPrompt({ prompt: "ping", thread_id: "thr_1" });
    expect(promptRes).toEqual({ ok: true, reply: "pong" });

    await browserListSchedules();
    await browserCreateSchedule({ name: "Daily", prompt: "check", cadence: { kind: "interval", interval_secs: 3600 } });
    await browserPatchSchedule("sched_1", { status: "paused" });
    await browserDeleteSchedule("sched_1");

    const calls = fetchMock.mock.calls.map(([url, init]) => ({
      url,
      method: init?.method,
      credentials: init?.credentials,
    }));
    expect(calls).toEqual([
      { url: ROUTE_DASHBOARD_SNAPSHOT, method: "GET", credentials: "same-origin" },
      { url: ROUTE_THREADS, method: "GET", credentials: "same-origin" },
      { url: `${ROUTE_THREADS}/thr_1`, method: "GET", credentials: "same-origin" },
      { url: ROUTE_WEB_PROMPT, method: "POST", credentials: "same-origin" },
      { url: ROUTE_SCHEDULES, method: "GET", credentials: "same-origin" },
      { url: ROUTE_SCHEDULES, method: "POST", credentials: "same-origin" },
      { url: `${ROUTE_SCHEDULES}/sched_1`, method: "PATCH", credentials: "same-origin" },
      { url: `${ROUTE_SCHEDULES}/sched_1`, method: "DELETE", credentials: "same-origin" },
    ]);
  });

  it("defaults web prompt provider to auto when omitted and honors explicit overrides", async () => {
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ ok: true, reply: "auto reply" }))
      .mockResolvedValueOnce(jsonResponse({ ok: true, reply: "explicit reply" }));

    await browserSendWebPrompt({ prompt: "generate summary", thread_id: "thr_1" });
    await browserSendWebPrompt({ prompt: "explicit request", provider: "codex" });

    const calls = fetchMock.mock.calls.filter(([url]) => url === ROUTE_WEB_PROMPT);
    expect(calls).toHaveLength(2);
    expect(JSON.parse(String(calls[0]?.[1]?.body ?? "{}"))).toMatchObject({
      prompt: "generate summary",
      thread_id: "thr_1",
      provider: "auto",
    });
    expect(JSON.parse(String(calls[1]?.[1]?.body ?? "{}"))).toMatchObject({
      prompt: "explicit request",
      provider: "codex",
    });
  });

  it("retries once after a 401 by refreshing cookies via GET / with credentials same-origin", async () => {
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ error: { code: "unauthorized" } }, 401))
      .mockResolvedValueOnce(new Response("<html>ok</html>", { status: 200 }))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, threads: [{ id: "thr_ok" }] }, 200));

    const threads = await browserListThreads();
    expect(threads).toHaveLength(1);
    expect(threads[0].id).toBe("thr_ok");
    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(fetchMock.mock.calls[0][0]).toBe(ROUTE_THREADS);
    expect(fetchMock.mock.calls[1][0]).toBe(ROUTE_COOKIE_REFRESH);
    expect(fetchMock.mock.calls[1][1]?.credentials).toBe("same-origin");
    expect(fetchMock.mock.calls[2][0]).toBe(ROUTE_THREADS);
    expect(fetchMock.mock.calls[2][1]?.credentials).toBe("same-origin");
  });

  it("bounds 401 retry strictly to 1 attempt and never loops on persistent 401", async () => {
    expect(BROWSER_AUTH_REFRESH_MAX_RETRIES).toBe(1);
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ error: { code: "unauthorized" } }, 401))
      .mockResolvedValueOnce(new Response("<html>ok</html>", { status: 200 }))
      .mockResolvedValueOnce(jsonResponse({ error: { code: "unauthorized" } }, 401));

    await expect(browserListThreads()).rejects.toMatchObject({
      code: "unauthorized",
      next_action: "configure",
    });

    // 1 initial + 1 cookie refresh + 1 retry = 3 total calls, never looping.
    expect(fetchMock).toHaveBeenCalledTimes(3);
  });

  it("fails closed to OFFLINE (preserving Demo mode) when /v1/health is unreachable or non-daemon", async () => {
    fetchMock.mockRejectedValueOnce(new TypeError("Failed to fetch"));
    expect(await probeBrowserDaemon()).toBe(false);
    expect(isBrowserDaemonActive()).toBe(false);
    await expect(api.liveView()).rejects.toBe(OFFLINE);
    expect(tauriMocks.invoke).not.toHaveBeenCalled();

    resetBrowserDaemonProbeCache();
    fetchMock.mockResolvedValueOnce(
      jsonResponse({ schema_version: 1, ok: true, service: "other-service" }),
    );
    expect(await probeBrowserDaemon()).toBe(false);
    await expect(api.liveView()).rejects.toBe(OFFLINE);
  });

  it("wires api.liveView, daemonApi, and scheduleClient to same-origin HTTP when hosted outside Tauri", async () => {
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, ok: true, service: "fw-daemon" }))
      .mockResolvedValueOnce(
        jsonResponse({
          schema_version: 1,
          status: { health: "running" },
          pacing: { session_pct: 15 },
          providers: {},
        }),
      )
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, threads: [{ id: "thr_web" }] }))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, thread: { ...detail, id: "thr_web" } }))
      .mockResolvedValueOnce(
        jsonResponse({
          schema_version: 1,
          schedules: [
            {
              id: "sched-web",
              name: "Morning",
              prompt: "Check fleet",
              status: "active",
              cadence: { kind: "interval", interval_secs: 600 },
              next_run_at_ms: 2000,
              run_count: 0,
            },
          ],
        }),
      );

    const view = await api.liveView();
    expect(view.source).toBe("live");
    expect(view.pacing).toEqual({ session_pct: 15 });

    const threads = await listDaemonThreads();
    expect(threads[0].id).toBe("thr_web");

    const thread = await getDaemonThread("thr_web");
    expect(thread.id).toBe("thr_web");

    const schedules = await scheduleClient.list();
    expect(schedules.snapshot.tasks).toHaveLength(1);
    expect(schedules.snapshot.tasks[0].id).toBe("sched-web");

    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("fails closed on unreachable network error, invalid IDs, and schema mismatch", async () => {
    fetchMock.mockRejectedValueOnce(new TypeError("network down"));
    await expect(browserGetHealth()).rejects.toMatchObject({ code: "unreachable" });

    await expect(browserGetThread("../etc/passwd")).rejects.toMatchObject({ code: "invalid_input" });
    await expect(browserDeleteSchedule("preview")).rejects.toMatchObject({ code: "invalid_input" });
    expect(fetchMock).toHaveBeenCalledTimes(1);

    fetchMock.mockResolvedValueOnce(jsonResponse({ schema_version: 99, threads: [] }));
    await expect(browserListThreads()).rejects.toMatchObject({ code: "schema_mismatch" });
  });

  it("routes api.providers and api.providersPacing over GET /v1/providers when browser daemon is active", async () => {
    const liveProvidersPayload = {
      schema_version: 1,
      providers: {
        anthropic: {
          id: "anthropic",
          schema_version: 1,
          enabled: true,
          display_name: "Anthropic Live",
          auth_mode: "subscription",
          protocol: "anthropic",
          base_url: null,
          api_key_env: null,
          api_key_present: false,
          unmetered: false,
          models: ["claude-sonnet-4-6"],
          burn_mode: true,
          burn_model_policy: "highest",
          caps: { weekly_pct: 90, five_hour_pct: 80, monthly_usd: null },
        },
      },
    };
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, ok: true, service: "fw-daemon" }))
      .mockResolvedValueOnce(jsonResponse(liveProvidersPayload))
      .mockResolvedValueOnce(jsonResponse(liveProvidersPayload))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, status: { provider_pacing_modes: { anthropic: "hold" } } }));

    expect(await probeBrowserDaemon()).toBe(true);
    expect(isBrowserDaemonActive()).toBe(true);

    const cfg = await api.providers();
    expect(cfg.config_found).toBe(true);
    expect(cfg.meters).toEqual(["claude"]);
    expect(cfg.providers).toEqual([
      {
        id: "anthropic",
        name: "Anthropic Live",
        meter_source: "claude",
        metered: true,
        auth_mode: "subscription",
        key_env_names: [],
        burn_policy: "highest",
      },
    ]);

    const pacing = await api.providersPacing();
    expect(pacing.registry.ok).toBe(true);
    expect(pacing.registry.providers.anthropic.display_name).toBe("Anthropic Live");
    expect(pacing.pacing).toEqual([
      {
        provider_id: "anthropic",
        configured_mode: "burn",
        // The daemon's persisted mode (GET /v1/status provider_pacing_modes) wins over config.json's burn flag.
        mode: "hold",
        session_override: true,
        meter_source: "claude",
        unmetered: false,
      },
    ]);
    expect(pacing.overrides_persisted).toBe(true);

    expect(fetchMock.mock.calls[1][0]).toBe(ROUTE_PROVIDERS);
    expect(fetchMock.mock.calls[2][0]).toBe(ROUTE_PROVIDERS);
    expect(fetchMock.mock.calls[3][0]).toBe("/v1/status");
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("surfaces 401 unauthorized from fetchSourcedDashboard instead of falling through to OFFLINE", async () => {
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, ok: true, service: "fw-daemon" }))
      .mockResolvedValueOnce(jsonResponse({ error: { code: "unauthorized" } }, 401))
      .mockResolvedValueOnce(new Response("<html>ok</html>", { status: 200 }))
      .mockResolvedValueOnce(jsonResponse({ error: { code: "unauthorized" } }, 401));

    const settled = await Promise.allSettled([fetchSourcedDashboard(api.liveView, api.dashboard)]);
    expect(settled[0].status).toBe("rejected");
    if (settled[0].status === "rejected") {
      expect(settled[0].reason).toMatchObject({
        code: "unauthorized",
        next_action: "configure",
      });
    }
    expect(connectionOutcome(settled[0], Date.now())).toEqual({ ok: false, kind: "blocked" });
  });

  it("routes browserSendMailboxMessage through authenticatedRequest with 401 refresh, 409 receipt validation, and error scrubbing", async () => {
    const req = {
      to: "orbis:main-console",
      kind: "note" as const,
      urgency: "queue" as const,
      subject: "Hi",
      body: "Body",
      dedupe_key: "mb-1",
    };

    // 401 -> GET / cookie refresh -> 201 Created
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ error: { code: "unauthorized" } }, 401))
      .mockResolvedValueOnce(new Response("<html>ok</html>", { status: 200 }))
      .mockResolvedValueOnce(
        jsonResponse({
          schema_version: 1,
          deduplicated: false,
          message: { id: "msg_1", seq: 1, from: "orbis:main-console", to: "orbis:main-console", kind: "note", state: "delivered", subject: "Hi", body: "Body", ts: timestamp },
        }, 201),
      );
    const ok = await browserSendMailboxMessage(req);
    expect(ok.refused).toBe(false);
    expect(ok.status).toBe(201);
    expect(fetchMock.mock.calls.map(([u, init]) => [u, init?.method, init?.credentials])).toEqual([
      [V1_ROUTES.postMessages, "POST", "same-origin"],
      [ROUTE_COOKIE_REFRESH, "GET", "same-origin"],
      [V1_ROUTES.postMessages, "POST", "same-origin"],
    ]);

    // Valid 409 claude_ml_context_excluded returns scrubbed receipt (omits raw upstream error.message).
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        schema_version: 1,
        error: { code: "claude_ml_context_excluded", message: "raw /secret/path" },
        receipt: { id: "rcpt_1", seq: 2, state: "refused", refusal_reason: "claude_ml_context_excluded" },
      }, 409),
    );
    const refused = await browserSendMailboxMessage(req);
    expect(refused).toMatchObject({
      refused: true,
      status: 409,
      error: { code: "claude_ml_context_excluded" },
      receipt: { id: "rcpt_1", state: "refused" },
    });
    expect(refused.refused).toBe(true);
    if (refused.refused) {
      expect("message" in refused.error).toBe(false);
    }

    // 409 with invalid schema_version or missing receipt fails closed with scrubbed error.
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        schema_version: 2,
        error: { code: "claude_ml_context_excluded", message: "raw /secret/path" },
        receipt: { id: "rcpt_bad" },
      }, 409),
    );
    await expect(browserSendMailboxMessage(req)).rejects.toMatchObject({
      code: "http_error",
      daemon_code: "claude_ml_context_excluded",
      http_status: 409,
      message: "The Fleet Watch daemon reported HTTP 409.",
    });

    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        schema_version: 1,
        error: { code: "claude_ml_context_excluded", message: "raw /secret/path" },
        receipt: null,
      }, 409),
    );
    await expect(browserSendMailboxMessage(req)).rejects.toMatchObject({
      code: "http_error",
      daemon_code: "claude_ml_context_excluded",
      http_status: 409,
      message: "The Fleet Watch daemon reported HTTP 409.",
    });

    // Non-409 daemon error scrubs raw upstream error.message while preserving daemon_code and http_status.
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        schema_version: 1,
        error: { code: "send_forbidden", message: "internal secret detail" },
      }, 403),
    );
    await expect(browserSendMailboxMessage(req)).rejects.toMatchObject({
      code: "http_error",
      daemon_code: "send_forbidden",
      http_status: 403,
      message: "The Fleet Watch daemon reported HTTP 403.",
    });
  });

  it("enforces bounded timeout and aborts when a response body stalls after headers resolve", async () => {
    vi.useFakeTimers();
    try {
      const signals: Array<AbortSignal | null | undefined> = [];
      const stalledResponse = () =>
        new Response(new ReadableStream({ start() {} }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });

      fetchMock.mockImplementationOnce(async (_url, init) => {
        signals.push(init?.signal);
        return stalledResponse();
      });

      const sendPromise = browserSendMailboxMessage({
        to: "orbis:main-console",
        kind: "note",
        urgency: "queue",
        subject: "Stalled",
        body: "Body",
        dedupe_key: "mb-stalled-1",
      });
      const sendCheck = expect(sendPromise).rejects.toMatchObject({
        code: "unreachable",
        next_action: "verify_outcome",
      });
      await vi.advanceTimersByTimeAsync(BROWSER_FETCH_TIMEOUT_MS);
      await sendCheck;
      expect(signals[0]?.aborted).toBe(true);

      fetchMock.mockImplementationOnce(async (_url, init) => {
        signals.push(init?.signal);
        return stalledResponse();
      });
      const getPromise = browserDaemonFetchJson({
        method: "GET",
        path: ROUTE_THREADS,
      });
      const getCheck = expect(getPromise).rejects.toMatchObject({
        code: "unreachable",
        next_action: "check_status",
      });
      await vi.advanceTimersByTimeAsync(BROWSER_FETCH_TIMEOUT_MS);
      await getCheck;
      expect(signals[1]?.aborted).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("forwards a caller abort until the body is read and then removes its listener", async () => {
    const caller = new AbortController();
    const add = vi.spyOn(caller.signal, "addEventListener");
    const remove = vi.spyOn(caller.signal, "removeEventListener");
    const read = () => browserDaemonFetchJson({ method: "GET", path: ROUTE_THREADS, signal: caller.signal });
    fetchMock.mockResolvedValueOnce(jsonResponse({ schema_version: 1 }));
    await read();
    fetchMock.mockRejectedValueOnce(new TypeError("offline"));
    await expect(read()).rejects.toMatchObject({ code: "unreachable" });
    expect(add).toHaveBeenCalledTimes(2);
    for (const [index, call] of add.mock.calls.entries()) {
      expect(remove.mock.calls[index]).toEqual(["abort", call[1]]);
    }

    let forwarded: AbortSignal | null | undefined;
    fetchMock.mockImplementationOnce(async (_url, init) => {
      forwarded = init?.signal;
      return new Response(new ReadableStream({
        start(stream) {
          init?.signal?.addEventListener("abort", () => stream.error(new Error("aborted")));
        },
      }), { status: 200 });
    });
    const pending = expect(read()).rejects.toMatchObject({ code: "malformed_response" });
    await vi.waitFor(() => expect(forwarded).toBeDefined());
    expect(forwarded?.aborted).toBe(false);
    caller.abort();
    await pending;
    expect(forwarded?.aborted).toBe(true);
  });
});
