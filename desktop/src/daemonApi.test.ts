import { describe, expect, it, vi } from "vitest";
import {
  appendDaemonThreadMessage,
  cancelDaemonDelegate,
  createDaemonDelegate,
  createDaemonThread,
  fetchBurnModeModels,
  fetchFleetPeers,
  getDaemonDelegate,
  getDaemonThread,
  getDaemonThreadPage,
  listDaemonDelegates,
  listDaemonThreads,
  livePacingNumber,
  liveSourceText,
  liveViewToSnapshot,
  parseDaemonSseFrame,
  parseSseWireChunk,
  patchBurnModeModels,
  pollDaemonEvents,
  sendDaemonHarnessPrompt,
  startDaemonEventStream,
  subscribeDaemonEvents,
  triageDaemonError,
  type DaemonLiveView,
  type ParsedSseEvent,
} from "./daemonApi";
import { type DaemonStreamMessage } from "./daemonEvents";
import { processSseBatch, startDaemonEventChannelStream } from "./daemonEventChannel";

const { invokeMock, isTauriMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  isTauriMock: vi.fn(() => false),
}));

vi.mock("@tauri-apps/api/core", () => ({
  Channel: class {},
  invoke: invokeMock,
  isTauri: isTauriMock,
}));

const live: DaemonLiveView = {
  source: "live",
  fallback_reason: null,
  status: { ok: true },
  pacing: { weekly_pct: null, session_pct: 12.5, bad: "7" },
  providers: {},
  snapshot: null,
};

describe("daemonApi", () => {
  it("labels live and fallback sources", () => {
    expect(liveSourceText(live)).toBe("Live from the local daemon.");
    expect(liveSourceText({ source: "snapshot", fallback_reason: "absent" })).toMatch(/not running/);
    expect(liveSourceText({ source: "snapshot", fallback_reason: "unauthorized" })).toMatch(/refused/);
    expect(liveSourceText({ source: "snapshot", fallback_reason: null })).toMatch(/snapshot/);
  });

  it("never turns an unknown pacing value into 0", () => {
    expect(livePacingNumber(live, "weekly_pct")).toBeNull();
    expect(livePacingNumber(live, "missing")).toBeNull();
    expect(livePacingNumber(live, "bad")).toBeNull();
    expect(livePacingNumber(live, "session_pct")).toBe(12.5);
    expect(livePacingNumber({ ...live, pacing: null }, "session_pct")).toBeNull();
  });

  describe("reset epoch isolation", () => {
    const NOW = Date.UTC(2026, 11, 6, 12, 0, 0);
    const nowS = NOW / 1000;
    const win = (pct: number, reset: number) => ({ pct, resets_at_epoch: reset });
    const view = (meters: unknown): DaemonLiveView => ({ ...live, status: { ok: true, meters }, providers: {} });
    const rows = (meters: unknown) => liveViewToSnapshot(view(meters), NOW).meters ?? [];

    it("keeps valid windows, other providers and all rows when one epoch is oversized", () => {
      const meters = {
        claude: { ok: true, stale: false, five_hour: win(40, 1e300), seven_day: win(55, nowS + 3600) },
        gemini: { ok: true, stale: false, five_hour: win(10, nowS + 600) },
      };
      let out: ReturnType<typeof rows> = [];
      expect(() => { out = rows(meters); }).not.toThrow();
      expect(out).toHaveLength(2);
      const claude = out.find((r) => r.source === "claude")!;
      expect(claude.five_hour).toBeNull();
      expect(claude.resets_at).toBeNull();
      expect(claude.week).toBe(55);
      expect(claude.live).toBe(true);
      const codexRow = out.find((r) => r.source === "gemini")!;
      expect(codexRow.five_hour).toBe(10);
      expect(codexRow.resets_at).toBe(new Date((nowS + 600) * 1000).toISOString());
    });

    it("treats expired and non-finite epochs as unknown, never 0", () => {
      const out = rows({
        claude: { ok: true, stale: false, five_hour: win(40, nowS - 5), seven_day: win(55, nowS + 3600) },
        other: { ok: true, stale: false, five_hour: win(20, Infinity), seven_day: win(30, 253_402_300_800) },
      });
      expect(out.find((r) => r.source === "claude")!.five_hour).toBeNull();
      expect(out.find((r) => r.source === "claude")!.week).toBe(55);
      const other = out.find((r) => r.source === "other")!;
      expect(other.five_hour).toBeNull();
      expect(other.week).toBeNull();
    });

    it("accepts a valid epoch at the upper bound", () => {
      const out = rows({ claude: { ok: true, stale: false, five_hour: win(5, 253_402_300_799) } });
      expect(out[0].five_hour).toBe(5);
      expect(out[0].resets_at).toBe("9999-12-31T23:59:59.000Z");
    });
  });

  describe("v1 routes and SSE client", () => {
    it("invokes thread, delegate, harness, and event commands with expected payloads", async () => {
      invokeMock.mockReset();
      invokeMock.mockResolvedValue([]);
      await listDaemonThreads();
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_list_threads");

      await listDaemonDelegates();
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_list_delegates");

      invokeMock.mockResolvedValue({ id: "thr_1" });
      await createDaemonThread({ title: "New", provider: "claude", model: "opus" });
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_create_thread", {
        payload: { title: "New", provider: "claude", model: "opus" },
      });

      await getDaemonThread("thr_1");
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_get_thread", { id: "thr_1" });

      await getDaemonThreadPage("thr_1", "aabb");
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_get_thread_page", { id: "thr_1", cursor: "aabb" });

      await appendDaemonThreadMessage("thr_1", { role: "user", content: "hi" });
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_append_thread_message", {
        id: "thr_1",
        payload: { role: "user", content: "hi" },
      });

      await createDaemonDelegate({
        parent_thread_id: "thr_1",
        provider: "claude",
        model: "opus",
        prompt: "run",
      });
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_create_delegate", {
        payload: { parent_thread_id: "thr_1", provider: "claude", model: "opus", prompt: "run" },
      });

      await getDaemonDelegate("del_1");
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_get_delegate", { id: "del_1" });

      await cancelDaemonDelegate("del_1", "user_cancelled");
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_cancel_delegate", {
        id: "del_1",
        reason: "user_cancelled",
      });

      await sendDaemonHarnessPrompt({ target: "bonsai", model: "qwen", prompt: "hello" });
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_harness_prompt", {
        payload: { target: "bonsai", model: "qwen", prompt: "hello" },
      });

      await pollDaemonEvents({ lastEventId: "ep1-2", maxEvents: 10, timeoutMs: 300 });
      expect(invokeMock).toHaveBeenLastCalledWith("daemon_poll_events", {
        lastEventId: "ep1-2",
        maxEvents: 10,
        timeoutMs: 300,
      });
    });

    it("parses SSE wire chunks and decodes typed DaemonLiveEvent payloads", () => {
      const raw =
        ": comment\r\n\r\n" +
        'id: ep1-10\r\nevent: thread_message_delta\r\ndata: {"type":"thread_message_delta","thread_id":"thr_1","message_id":"msg_1","delta":"hello","done":false}\r\n\r\n' +
        'event: stream_reset\ndata: {"reason":"epoch_mismatch"}\n\n' +
        "id: ep1-11\ndata: {incomplete";

      const { frames, rest } = parseSseWireChunk(raw);
      expect(frames).toHaveLength(2);
      expect(rest).toBe("id: ep1-11\ndata: {incomplete");

      const first = parseDaemonSseFrame(frames[0]);
      expect(first).toEqual({
        id: "ep1-10",
        eventName: "thread_message_delta",
        event: {
          type: "thread_message_delta",
          thread_id: "thr_1",
          message_id: "msg_1",
          delta: "hello",
          done: false,
        },
      });

      const reset = parseDaemonSseFrame(frames[1]);
      expect(reset).toEqual({
        id: null,
        eventName: "stream_reset",
        event: { type: "stream_reset", reason: "epoch_mismatch" },
      });

      expect(parseDaemonSseFrame({ id: null, event: null, data: "not json" })).toBeNull();
      expect(parseDaemonSseFrame({ id: null, event: null, data: '{"type":"unknown"}' })).toBeNull();
    });

    it("backs off errors and empty EOF, resumes the cursor and resets after delivery", async () => {
      vi.useFakeTimers();
      const random = vi.spyOn(Math, "random").mockReturnValue(1);
      const poll = vi.fn()
        .mockRejectedValueOnce(new Error("offline"))
        .mockResolvedValueOnce({ frames: [], last_event_id: null, eof: true })
        .mockResolvedValueOnce({
          frames: [{ id: "2", event: "stream_reset", data: '{"type":"stream_reset","reason":"epoch_mismatch"}' }],
          last_event_id: "2", eof: false,
        })
        .mockRejectedValue(new Error("offline"));
      const onEvent = vi.fn();
      const handle = startDaemonEventStream({ lastEventId: "1", poll, onEvent });
      try {
        await vi.advanceTimersByTimeAsync(1999);
        expect(poll).toHaveBeenCalledTimes(1);
        await vi.advanceTimersByTimeAsync(4000);
        expect(poll).toHaveBeenCalledTimes(2);
        await vi.advanceTimersByTimeAsync(1);
        expect(poll.mock.calls[2][0].lastEventId).toBe("1");
        expect(onEvent).toHaveBeenCalledOnce();
        expect(poll).toHaveBeenCalledTimes(4);
        await vi.advanceTimersByTimeAsync(2000);
        expect(poll.mock.calls[4][0].lastEventId).toBe("2");
        handle.stop();
        await vi.advanceTimersByTimeAsync(60000);
        expect(poll).toHaveBeenCalledTimes(5);
      } finally {
        handle.stop();
        random.mockRestore();
        vi.useRealTimers();
      }
    });

    it("uses one native stream for over 64 idle reads and releases it after the last read", async () => {
      vi.useFakeTimers();
      invokeMock.mockReset().mockImplementation(async (command: string) => {
        if (command === "daemon_close_events") return;
        await new Promise(resolve => setTimeout(resolve, 5_000));
        return { frames: [], last_event_id: "ep1-2", eof: false };
      });
      const onError = vi.fn();
      const handle = startDaemonEventStream({ lastEventId: "ep1-2", onEvent: vi.fn(), onError });
      try {
        await vi.advanceTimersByTimeAsync(65 * 5_000);
        const streamId = invokeMock.mock.calls[0][1].streamId;
        expect(streamId).toBeTruthy();
        expect(invokeMock).toHaveBeenCalledTimes(66);
        for (const [command, args] of invokeMock.mock.calls) {
          expect(command).toBe("daemon_poll_events");
          expect(args).toMatchObject({ streamId, timeoutMs: 5_000, lastEventId: "ep1-2" });
        }
        handle.stop();
        await vi.advanceTimersByTimeAsync(10_000);
        expect(invokeMock).toHaveBeenCalledTimes(67);
        expect(invokeMock).toHaveBeenLastCalledWith("daemon_close_events", { streamId });
        expect(onError).not.toHaveBeenCalled();
      } finally {
        handle.stop();
        invokeMock.mockReset();
        vi.useRealTimers();
      }
    });

    it("tracks Last-Event-ID across loopback stream polls and surfaces errors", async () => {
      const received: ParsedSseEvent[] = [];
      let calls = 0;
      let resolveDone: (() => void) | null = null;
      const done = new Promise<void>((r) => {
        resolveDone = r;
      });

      const handle = startDaemonEventStream({
        lastEventId: "ep1-1",
        poll: async ({ lastEventId }) => {
          calls += 1;
          if (calls === 1) {
            expect(lastEventId).toBe("ep1-1");
            return {
              frames: [
                {
                  id: "ep1-2",
                  event: "delegate_state_changed",
                  data: JSON.stringify({
                    type: "delegate_state_changed",
                    task_id: "del_1",
                    state: "completed",
                    summary: "done",
                  }),
                },
              ],
              last_event_id: "ep1-2",
              eof: false,
            };
          }
          expect(lastEventId).toBe("ep1-2");
          handle.stop();
          resolveDone?.();
          return { frames: [], last_event_id: "ep1-2", eof: false };
        },
        onEvent: (ev) => received.push(ev),
      });

      await done;
      expect(handle.lastEventId()).toBe("ep1-2");
      expect(received).toHaveLength(1);
      expect(received[0].event).toEqual({
        type: "delegate_state_changed",
        task_id: "del_1",
        state: "completed",
        summary: "done",
      });
    });

    it("classifies legacy prompt failures by HTTP status and transport shape", () => {
      const busy = triageDaemonError({ status: 429, message: "rate limited" }, "fallback");
      expect(busy.classification).toBe("busy");
      expect(busy.nextAction).toBe("wait");
      expect(busy.guidance).toContain("Wait");

      const missingCred = triageDaemonError({ response: { status: 401 }, body: "missing API key" }, "fallback");
      expect(missingCred.classification).toBe("missing_credentials");
      expect(missingCred.nextAction).toBe("configure");
      expect(missingCred.guidance).toContain("token or API key");

      const forbidden = triageDaemonError({ status_code: 403, message: "permission ceiling exceeded" }, "fallback");
      expect(forbidden.classification).toBe("forbidden");
      expect(forbidden.nextAction).toBe("configure");
      expect(forbidden.guidance).toContain("permission ceiling");

      const timeout = triageDaemonError({ name: "AbortError", message: "The operation was aborted" }, "fallback");
      expect(timeout.classification).toBe("timeout");
      expect(timeout.nextAction).toBe("verify_outcome");
      expect(timeout.guidance).toContain("before retrying");
      expect(triageDaemonError({ status: 504 }, "fallback").classification).toBe("timeout");
      expect(triageDaemonError({ status: 502, message: "origin busy" }, "fallback").classification).toBe("unavailable");

      const circular: Record<string, unknown> = { status: "n/a" };
      circular.self = circular;
      const unknown = triageDaemonError(circular, "Safe fallback.");
      expect(unknown.classification).toBe("unknown");
      expect(unknown.guidance).toBe("Safe fallback.");
    });

    it("triages allowlisted daemon errors to structured next_action and suppresses raw upstream text", () => {
      const secretLeak = "RAW_UPSTREAM_SECRET_sk_live_999";

      const busy = triageDaemonError(
        { code: "http_error", daemon_code: "harness_busy", next_action: "wait", message: secretLeak },
        "fallback",
      );
      expect(busy.nextAction).toBe("wait");
      expect(busy.classification).toBe("busy");
      expect(busy.daemonCode).toBe("harness_busy");
      expect(busy.guidance).not.toContain(secretLeak);

      const missingCred = triageDaemonError(
        { code: "http_error", daemon_code: "missing_credential", next_action: "configure", message: secretLeak },
        "fallback",
      );
      expect(missingCred.nextAction).toBe("configure");
      expect(missingCred.classification).toBe("missing_credentials");
      expect(missingCred.daemonCode).toBe("missing_credential");
      expect(missingCred.guidance).not.toContain(secretLeak);

      const forbidden = triageDaemonError(
        { code: "http_error", daemon_code: "forbidden_model", next_action: "configure", message: secretLeak },
        "fallback",
      );
      expect(forbidden.nextAction).toBe("configure");
      expect(forbidden.classification).toBe("forbidden");
      expect(forbidden.daemonCode).toBe("forbidden_model");

      const timeout = triageDaemonError(
        { code: "http_error", daemon_code: "upstream_timeout", next_action: "verify_outcome", message: secretLeak },
        "fallback",
      );
      expect(timeout.nextAction).toBe("verify_outcome");
      expect(timeout.classification).toBe("timeout");
      expect(timeout.daemonCode).toBe("upstream_timeout");

      const unavailable = triageDaemonError(
        { code: "http_error", daemon_code: "upstream_unavailable", next_action: "verify_outcome",
          status: 429, message: `Harness busy: ${secretLeak}`, stack: "at upstreamHandler" },
        "fallback",
      );
      expect(unavailable).toMatchObject({
        classification: "unavailable",
        nextAction: "verify_outcome",
        daemonCode: "upstream_unavailable",
      });
      expect(unavailable.guidance).toContain("before sending again");
      expect(JSON.stringify(unavailable)).not.toMatch(/RAW_UPSTREAM_SECRET|upstreamHandler/);

      const lostReply = triageDaemonError(
        { code: "unreachable", next_action: "verify_outcome", message: secretLeak },
        "fallback",
      );
      expect(lostReply.nextAction).toBe("verify_outcome");
      expect(lostReply.daemonCode).toBeNull();
      expect(lostReply.guidance).not.toContain(secretLeak);

      const unknownObj = triageDaemonError(
        { code: "http_error", daemon_code: `harness_busy_${secretLeak}`, next_action: "check_status", message: `Harness busy: ${secretLeak}` },
        "fallback",
      );
      expect(unknownObj.nextAction).toBe("check_status");
      expect(unknownObj.classification).toBe("unknown");
      expect(unknownObj.daemonCode).toBeNull();
      expect(JSON.stringify(unknownObj)).not.toContain(secretLeak);

      const rawError = triageDaemonError(new Error(secretLeak), "Safe fallback.");
      expect(rawError.nextAction).toBe("check_status");
      expect(rawError.guidance).toBe("Safe fallback.");
      expect(rawError.guidance).not.toContain(secretLeak);
    });

    it("invokes daemon_get_toggles and daemon_patch_toggles in Tauri mode", async () => {
      isTauriMock.mockReturnValue(true);
      try {
        invokeMock.mockReset();
        invokeMock.mockResolvedValueOnce({
          schema_version: 1,
          toggles: { burn_mode_models: { "gemini-4-neon": true, "claude-opus-5-5": false } },
          provider_pacing: {},
        });
        const loaded = await fetchBurnModeModels();
        expect(invokeMock).toHaveBeenLastCalledWith("daemon_get_toggles");
        expect(loaded).toEqual({
          ok: true,
          burn_mode_models: { "gemini-4-neon": true, "claude-opus-5-5": false },
        });

        invokeMock.mockResolvedValueOnce({
          schema_version: 1,
          ok: true,
          toggles: { burn_mode_models: { "gemini-4-neon": false } },
          provider_pacing: {},
        });
        const patched = await patchBurnModeModels({ "gemini-4-neon": false, "claude-opus-5-5": null });
        expect(invokeMock).toHaveBeenLastCalledWith("daemon_patch_toggles", {
          payload: { burn_mode_models: { "gemini-4-neon": false, "claude-opus-5-5": null } },
        });
        expect(patched).toEqual({ "gemini-4-neon": false });
      } finally {
        isTauriMock.mockReturnValue(false);
      }
    });

    it("invokes daemon_get_fleet_peers in Tauri mode and handles unavailable state honestly", async () => {
      isTauriMock.mockReturnValue(true);
      const fetchSpy = vi.fn();
      vi.stubGlobal("fetch", fetchSpy);
      try {
        invokeMock.mockReset();
        invokeMock.mockResolvedValueOnce({
          schema_version: 1,
          ok: true,
          share_tailscale_local_llms: true,
          fleet_sharing: {
            local_llms: true,
            rag: false,
            skills: true,
            services: true,
            schedules: true,
            updates: true,
            peers: {},
          },
          nodes: [
            {
              host: "alpha-node",
              hostname: "alpha-node",
              os: "linux",
              online: true,
              tailscale_ips: ["100.64.0.10"],
              is_self: true,
              local_llms: [],
            },
          ],
          peers: [
            {
              host: "alpha-node",
              hostname: "alpha-node",
              os: "linux",
              online: true,
              tailscale_ips: ["100.64.0.10"],
              is_self: true,
              local_llms: [],
            },
          ],
        });

        const livePeers = await fetchFleetPeers();
        expect(invokeMock).toHaveBeenLastCalledWith("daemon_get_fleet_peers");
        expect(fetchSpy).not.toHaveBeenCalled();
        expect(livePeers.ok).toBe(true);
        expect(livePeers.legacy).toBe(false);
        expect(livePeers.fleet_sharing.rag).toBe(false);
        expect(livePeers.peers).toHaveLength(1);
        expect(livePeers.peers[0]?.host).toBe("alpha-node");

        // DaemonClientError (e.g. unreachable) returns honest unavailable state without falling back to browser fetch.
        invokeMock.mockRejectedValueOnce({
          code: "unreachable",
          next_action: "check_status",
          message: "Could not reach the local daemon.",
        });
        const unavailable = await fetchFleetPeers();
        expect(invokeMock).toHaveBeenLastCalledWith("daemon_get_fleet_peers");
        expect(fetchSpy).not.toHaveBeenCalled();
        expect(unavailable.ok).toBe(false);
        expect(unavailable.peers).toEqual([]);
      } finally {
        vi.unstubAllGlobals();
        isTauriMock.mockReturnValue(false);
      }
    });
  });
});

it("forwards native event batches and closes the matching stream without late deliveries", async () => {
  const receive = vi.fn();
  invokeMock.mockResolvedValueOnce(undefined).mockResolvedValueOnce(undefined);
  const stop = await subscribeDaemonEvents(receive, { lastEventId: "ep-2" });
  const [command, args] = invokeMock.mock.calls[invokeMock.mock.calls.length - 1];
  expect(command).toBe("daemon_stream_events");
  expect(args.lastEventId).toBe("ep-2");
  const batch = { type: "batch", frames: [], last_event_id: "ep-3", eof: false };
  args.onEvent.onmessage(batch);
  expect(receive).toHaveBeenCalledWith(batch);
  await stop();
  expect(invokeMock).toHaveBeenLastCalledWith("daemon_close_events", { streamId: args.streamId });
  args.onEvent.onmessage({ type: "eof", last_event_id: "ep-3" });
  expect(receive).toHaveBeenCalledTimes(1);
});

it("resumes channel stream strictly at the last applied event ID and resets on recovery controls", async () => {
  vi.useFakeTimers();
  try {
    const requested: Array<string | null | undefined> = [];
    const handlers: Array<(msg: DaemonStreamMessage) => void> = [];
    const stopFns = [vi.fn(async () => {}), vi.fn(async () => {}), vi.fn(async () => {})];
    const subscribe = vi.fn(async (onMessage: (msg: DaemonStreamMessage) => void, opts?: { lastEventId?: string | null }) => {
      requested.push(opts?.lastEventId);
      handlers.push(onMessage);
      return stopFns[handlers.length - 1];
    });
    const applied: string[] = [];
    const onError = vi.fn();
    let throwOnId: string | null = "ep1-2";

    const handle = startDaemonEventChannelStream({
      lastEventId: "ep1-0",
      subscribe,
      onEvent: (parsed) => {
        if (parsed.id === throwOnId) throw new Error("apply failed");
        if (parsed.id) applied.push(parsed.id);
      },
      onError,
    });

    await Promise.resolve();
    expect(requested).toEqual(["ep1-0"]);

    // Batch advertises last_event_id ep1-3, frame 1 applies, frame 2 throws:
    // cursor must stay at ep1-1 (last applied), NOT ep1-2 or ep1-3.
    handlers[0]({
      type: "batch",
      last_event_id: "ep1-3",
      eof: false,
      frames: [
        { id: "ep1-1", event: null, data: JSON.stringify({ type: "heartbeat", timestamp: "t1" }) },
        { id: "ep1-2", event: null, data: JSON.stringify({ type: "heartbeat", timestamp: "t2" }) },
        { id: "ep1-3", event: null, data: JSON.stringify({ type: "heartbeat", timestamp: "t3" }) },
      ],
    });
    expect(applied).toEqual(["ep1-1"]);
    expect(handle.lastEventId()).toBe("ep1-1");
    expect(onError).toHaveBeenCalledTimes(1);

    // Reconnect resumes from ep1-1 (NOT ep1-3); EOF carrying ep1-99 must NOT advance cursor either.
    throwOnId = null;
    await vi.runOnlyPendingTimersAsync();
    expect(requested).toEqual(["ep1-0", "ep1-1"]);
    handlers[1]({ type: "eof", last_event_id: "ep1-99" });
    expect(handle.lastEventId()).toBe("ep1-1");

    // Reconnect sees a stream_reset + resnapshot_required pair and switches to its recovery cursor.
    await vi.runOnlyPendingTimersAsync();
    expect(requested).toEqual(["ep1-0", "ep1-1", "ep1-1"]);
    handlers[2]({
      type: "batch",
      last_event_id: "ep1-1",
      eof: true,
      frames: [
        { id: null, event: "stream_reset", data: JSON.stringify({ reason: "epoch_changed" }) },
        { id: null, event: "resnapshot_required", data: JSON.stringify({ reason: "epoch_changed", current_cursor: "ep2-5" }) },
      ],
    });
    expect(handle.lastEventId()).toBe("ep2-5");
    handle.stop();
  } finally {
    vi.useRealTimers();
  }
});

it("ignores late messages after error/reconnect, runs only one retry timer, and disposes stale unsubscribe", async () => {
  vi.useFakeTimers();
  try {
    const handlers: Array<(msg: DaemonStreamMessage) => void> = [];
    const stopFns = [vi.fn(async () => {}), vi.fn(async () => {})];
    let resolveFirstSub!: (stop: () => Promise<void>) => void;
    const subscribe = vi.fn((onMessage: (msg: DaemonStreamMessage) => void) => {
      handlers.push(onMessage);
      if (handlers.length === 1) {
        return new Promise<() => Promise<void>>((resolve) => {
          resolveFirstSub = resolve;
        });
      }
      return Promise.resolve(stopFns[handlers.length - 1]);
    });
    const onEvent = vi.fn();
    const onError = vi.fn();

    const handle = startDaemonEventChannelStream({
      lastEventId: "ep1-0",
      subscribe,
      onEvent,
      onError,
    });

    // Trigger error before subscribe #1 resolves.
    handlers[0]({ type: "error", error: new Error("stream dropped") });
    expect(onError).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(1);

    // Late queued batch, error, and EOF on the dying channel must be ignored.
    handlers[0]({
      type: "batch",
      last_event_id: "ep1-5",
      eof: false,
      frames: [
        { id: "ep1-5", event: null, data: JSON.stringify({ type: "heartbeat", timestamp: "late" }) },
      ],
    });
    handlers[0]({ type: "error", error: new Error("late error") });
    handlers[0]({ type: "eof", last_event_id: "ep1-9" });

    expect(onEvent).not.toHaveBeenCalled();
    expect(handle.lastEventId()).toBe("ep1-0");
    expect(onError).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(1);

    // Late subscribe #1 resolution must dispose itself instead of overwriting unsubscribe.
    resolveFirstSub(stopFns[0]);
    await Promise.resolve();
    expect(stopFns[0]).toHaveBeenCalledTimes(1);

    // Exactly one reconnect timer fires.
    await vi.runOnlyPendingTimersAsync();
    expect(subscribe).toHaveBeenCalledTimes(2);
    handle.stop();
    expect(stopFns[1]).toHaveBeenCalledTimes(1);
  } finally {
    vi.useRealTimers();
  }
});

it("does not clobber the computed recovery cursor when a non-terminal stream_reset carries frame.id", () => {
  const cursorsWithPair: Array<string | null> = [];
  const onEvent = vi.fn();
  const pairOutcome = processSseBatch(
    {
      last_event_id: "ep1-0",
      eof: false,
      frames: [
        { id: "ep1-0", event: "stream_reset", data: JSON.stringify({ reason: "epoch_changed" }) },
        { id: null, event: "resnapshot_required", data: JSON.stringify({ reason: "epoch_changed", current_cursor: "ep2-7" }) },
        { id: null, event: "heartbeat", data: JSON.stringify({ type: "heartbeat", timestamp: "t1" }) },
      ],
    },
    "ep1-0",
    "ep1-0",
    () => true,
    { onEvent },
    true,
    (next) => cursorsWithPair.push(next),
  );
  expect(pairOutcome.needsSnapshot).toBe(true);
  expect(pairOutcome.cursor).toBe("ep2-7");
  expect(cursorsWithPair).toEqual(["ep2-7"]);

  const cursorsWithoutPair: Array<string | null> = [];
  const soloOutcome = processSseBatch(
    {
      last_event_id: "ep1-0",
      eof: false,
      frames: [
        { id: "ep1-0", event: "stream_reset", data: JSON.stringify({ reason: "epoch_changed" }) },
      ],
    },
    "ep1-0",
    "ep1-0",
    () => true,
    { onEvent: vi.fn() },
    true,
    (next) => cursorsWithoutPair.push(next),
  );
  expect(soloOutcome.needsSnapshot).toBe(true);
  expect(soloOutcome.cursor).toBeNull();
  expect(cursorsWithoutPair).toEqual([null]);
});
