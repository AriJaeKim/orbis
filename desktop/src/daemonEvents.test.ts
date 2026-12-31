import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  DaemonEventStreamClosed, parseDaemonSseFrame, parseSseWireChunk, startDaemonEventStream,
  type ParsedSseEvent, type PollDaemonEventsOptions, type SsePollResult,
} from "./daemonEvents";
import { applyDaemonLiveEvent, INITIAL_DAEMON_WORKSPACE, updateLocalPromptCount } from "./prompterShell";

const reset = 'event: stream_reset\ndata: {"reason":"epoch_mismatch"}\n\n';
const lagged = 'event: lagged\ndata: {"reason":"subscriber_lagged"}\n\n';
const heartbeat = 'id: new-1\nevent: heartbeat\ndata: {"type":"heartbeat","timestamp":"now"}\n\n';

function recovery(current_cursor: string, reason = "epoch_mismatch") {
  const data = JSON.stringify({ reason, oldest_available_cursor: null, current_cursor });
  return `event: resnapshot_required\ndata: ${data}\n\n`;
}

// The native poller echoes the supplied cursor if no frame has an id.
function batch(raw: string, last_event_id = "old-42", eof = false): SsePollResult {
  return { frames: parseSseWireChunk(raw).frames, last_event_id, eof };
}

function promptStart(id: string, request_id: string) {
  const data = JSON.stringify({ type: "harness_prompt_started", request_id, target: "test", model: "test" });
  return `id: ${id}\nevent: harness_prompt_started\ndata: ${data}\n\n`;
}

// Drive the same reducer and terminal fallback as App, starting with A active.
function workspaceStream(result: SsePollResult, localSend = false) {
  vi.useFakeTimers();
  let state = localSend ? updateLocalPromptCount(INITIAL_DAEMON_WORKSPACE, 1) : INITIAL_DAEMON_WORKSPACE;
  const poll = vi.fn<(_: PollDaemonEventsOptions) => Promise<SsePollResult>>()
    .mockResolvedValueOnce(batch(promptStart("old-42", "A")))
    .mockResolvedValueOnce(result)
    .mockImplementation(() => new Promise(() => {}));
  const refresh = vi.fn();
  const apply = (parsed: ParsedSseEvent) => {
    state = applyDaemonLiveEvent(state, parsed.event, parsed.id);
  };
  const handle = startDaemonEventStream({
    poll, onEvent: apply, onResnapshot: refresh,
    onError: (err) => {
      if (err instanceof DaemonEventStreamClosed && err.recovery) apply(err.recovery);
      state = { ...state, sseStatus: "fallback" };
      refresh();
    },
  });
  return { handle, refresh, state: () => state, cursors: () => poll.mock.calls.map(([o]) => o.lastEventId) };
}

function start(...results: SsePollResult[]) {
  vi.useFakeTimers();
  const poll = vi.fn<(_: PollDaemonEventsOptions) => Promise<SsePollResult>>();
  for (const result of results) poll.mockResolvedValueOnce(result);
  poll.mockImplementation(() => new Promise(() => {}));
  const onEvent = vi.fn();
  const onError = vi.fn();
  const handle = startDaemonEventStream({ lastEventId: "old-42", poll, onEvent, onError });
  return { handle, onEvent, onError, cursors: () => poll.mock.calls.map(([o]) => o.lastEventId) };
}

// Pin the jitter to its ceiling so the delays below are exact.
beforeEach(() => { vi.spyOn(Math, "random").mockReturnValue(1); });
afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); });

describe("desktop SSE recovery", () => {
  it.each([false, true])("keeps the post-reset start and cursor with EOF=%s", async (eof) => {
    const stream = workspaceStream(batch(reset + recovery("new-0") + promptStart("new-1", "B"), "new-1", eof));
    await vi.advanceTimersByTimeAsync(0);
    expect(stream.state()).toMatchObject({
      activePromptIds: ["B"], promptInFlight: true, lastEventId: "new-1", sseStatus: eof ? "fallback" : "connected",
    });
    expect(stream.refresh).toHaveBeenCalledOnce();
    expect(stream.handle.lastEventId()).toBe("new-1");
    if (eof) {
      expect(stream.cursors()).toEqual([null, "old-42"]);
      await vi.advanceTimersByTimeAsync(2000);
    }
    expect(stream.cursors()).toEqual([null, "old-42", "new-1"]);
    stream.handle.stop();
  });

  it.each([false, true])("applies repeated resets in order and refreshes once with EOF=%s", async (eof) => {
    const raw = reset + recovery("mid-0") + promptStart("mid-1", "B")
      + reset + recovery("new-0") + promptStart("new-1", "C");
    const stream = workspaceStream(batch(raw, "new-1", eof));
    await vi.advanceTimersByTimeAsync(2000);
    expect(stream.state()).toMatchObject({
      activePromptIds: ["C"], lastEventId: "new-1", sseStatus: eof ? "fallback" : "connected",
    });
    expect(stream.refresh).toHaveBeenCalledOnce();
    expect(stream.cursors()).toEqual([null, "old-42", "new-1"]);
    stream.handle.stop();
  });

  it.each([false, true])("invalidates malformed resets and retries without a cursor (local send=%s)", async (localSend) => {
    const stream = workspaceStream(batch("event: stream_reset\ndata: {\n\n"), localSend);
    await vi.advanceTimersByTimeAsync(1999);
    expect(stream.state()).toMatchObject({
      activePromptIds: [], promptInFlight: localSend, lastEventId: null, sseStatus: "fallback",
    });
    if (localSend) expect(updateLocalPromptCount(stream.state(), -1).promptInFlight).toBe(false);
    expect(stream.refresh).toHaveBeenCalledOnce();
    expect(stream.cursors()).toEqual([null, "old-42"]);
    await vi.advanceTimersByTimeAsync(1);
    expect(stream.cursors()).toEqual([null, "old-42", null]);
    stream.handle.stop();
  });

  it("keeps active prompts and the resume cursor across ordinary EOF", async () => {
    const stream = workspaceStream(batch("", "old-42", true));
    await vi.advanceTimersByTimeAsync(2000);
    expect(stream.state()).toMatchObject({
      activePromptIds: ["A"], promptInFlight: true, lastEventId: "old-42", sseStatus: "fallback",
    });
    expect(stream.refresh).toHaveBeenCalledOnce();
    expect(stream.cursors()).toEqual([null, "old-42", "old-42"]);
    stream.handle.stop();
  });

  it("requests one snapshot and resumes at the restarted bus even before its first event", async () => {
    const stream = start(batch(reset + recovery("new-0")), batch(heartbeat, "new-1"));
    await vi.advanceTimersByTimeAsync(0);
    expect(stream.cursors()).toEqual(["old-42", "new-0", "new-1"]);
    expect(stream.onEvent.mock.calls.map(([e]) => e.event.type)).toEqual(["stream_reset", "heartbeat"]);
    expect(stream.onEvent.mock.calls[0][0].id).toBe("new-0");
    expect(stream.onError).not.toHaveBeenCalled();
    expect(stream.handle.lastEventId()).toBe("new-1");
    stream.handle.stop();
  });

  it("keeps later numbered data in the same poll ahead of the recovery cursor", async () => {
    const stream = start(batch(reset + recovery("new-0") + heartbeat, "new-1"));
    await vi.advanceTimersByTimeAsync(0);
    expect(stream.cursors()).toEqual(["old-42", "new-1"]);
    expect(stream.onEvent).toHaveBeenCalledTimes(2);
    stream.handle.stop();
  });

  it.each(["", "bad", "old-42", "new-1\r\n", "new-18446744073709551616", "a".repeat(127) + "-0"])(
    "drops a rejected cursor when recovery metadata is missing or invalid (%s)", async (cursor) => {
      const stream = start(batch(reset + (cursor ? recovery(cursor) : "")));
      await vi.advanceTimersByTimeAsync(0);
      expect(stream.cursors()).toEqual(["old-42", null]);
      expect(stream.onEvent).toHaveBeenCalledOnce();
      expect(stream.handle.lastEventId()).toBeNull();
      stream.handle.stop();
    },
  );

  it("clears the rejected cursor and retries with backoff on a malformed reset", async () => {
    const stream = start(batch("event: stream_reset\ndata: {\n\n"));
    await vi.advanceTimersByTimeAsync(1999);
    expect(stream.onError).toHaveBeenCalledOnce();
    expect(stream.cursors()).toEqual(["old-42"]);
    await vi.advanceTimersByTimeAsync(1);
    expect(stream.cursors()).toEqual(["old-42", null]);
    stream.handle.stop();
  });

  it.each([
    batch(reset + recovery("new-0"), "old-42", true),
    batch(lagged + recovery("new-0", "subscriber_lagged")),
  ])("uses fallback once on reset EOF or lagged before the native poll observes EOF", async (result) => {
    const stream = start(result);
    await vi.advanceTimersByTimeAsync(1999);
    expect(stream.onEvent).not.toHaveBeenCalled();
    expect(stream.onError).toHaveBeenCalledOnce();
    expect(stream.cursors()).toEqual(["old-42"]);
    await vi.advanceTimersByTimeAsync(1);
    expect(stream.cursors()).toEqual(["old-42", "new-0"]);
    stream.handle.stop();
  });

  it("still passes lagged to an event-only subscriber", async () => {
    vi.useFakeTimers();
    const poll = vi.fn().mockResolvedValueOnce(batch(lagged + recovery("new-0", "subscriber_lagged"), "old-42", true))
      .mockImplementation(() => new Promise(() => {}));
    const onEvent = vi.fn();
    const handle = startDaemonEventStream({ lastEventId: "old-42", poll, onEvent });
    await vi.advanceTimersByTimeAsync(1999);
    expect(onEvent).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "new-0", eventName: "lagged" }));
    expect(poll).toHaveBeenCalledOnce();
    handle.stop();
  });

  it("jitters a retry down to half the backoff cap", async () => {
    vi.mocked(Math.random).mockReturnValue(0);
    const stream = start(batch("", "old-42", true));
    await vi.advanceTimersByTimeAsync(999);
    expect(stream.cursors()).toEqual(["old-42"]);
    await vi.advanceTimersByTimeAsync(1);
    expect(stream.cursors()).toEqual(["old-42", "old-42"]);
    stream.handle.stop();
  });

  it("reports lagged EOF once through fallback and backs off repeated terminal polls up to 60s", async () => {
    const stream = start(...Array.from({ length: 8 }, (_, i) =>
      batch(lagged + recovery(`new-${i}`, "subscriber_lagged"), i ? `new-${i - 1}` : "old-42", true)));
    await vi.advanceTimersByTimeAsync(0);
    expect(stream.onEvent).not.toHaveBeenCalled();
    expect(stream.onError).toHaveBeenCalledOnce();
    expect(stream.onError.mock.calls[0][0].recovery).toMatchObject({ id: "new-0", event: { type: "lagged" } });
    for (const [i, delay] of [2000, 4000, 8000, 16000, 32000, 60000, 60000].entries()) {
      await vi.advanceTimersByTimeAsync(delay - 1);
      expect(stream.cursors()).toHaveLength(i + 1);
      await vi.advanceTimersByTimeAsync(1);
      expect(stream.cursors()[i + 1]).toBe(`new-${i}`);
    }
    stream.handle.stop();
    await vi.advanceTimersByTimeAsync(60000);
    expect(stream.cursors()).toHaveLength(8);
  });

  it("delivers numbered data before EOF and reports fallback until the next live event", async () => {
    const stream = start(batch(heartbeat, "new-1", true), batch(heartbeat.replace("new-1", "new-2"), "new-2"));
    await vi.advanceTimersByTimeAsync(0);
    expect(stream.onEvent).toHaveBeenCalledOnce();
    expect(stream.onError).toHaveBeenCalledOnce();
    expect(stream.cursors()).toEqual(["old-42"]);
    await vi.advanceTimersByTimeAsync(2000);
    expect(stream.cursors()).toEqual(["old-42", "new-1", "new-2"]);
    expect(stream.onEvent).toHaveBeenCalledTimes(2);
    stream.handle.stop();
  });

  // D1: the desktop reads approvals and secrets elsewhere, so this frame must stay inert.
  it("ignores open_requests without dropping events or moving the cursor", async () => {
    const section = { status: "ok", truncated: false, items: [] };
    const data = JSON.stringify({ type: "open_requests", approvals: section, secrets: section });
    const open = `event: open_requests\ndata: ${data}\n\n`;
    const { frames } = parseSseWireChunk(open);
    expect(frames).toHaveLength(1);
    expect(parseDaemonSseFrame(frames[0])).toBeNull();

    const stream = start(batch(open), batch(open + heartbeat, "new-1"));
    await vi.advanceTimersByTimeAsync(2000);
    expect(stream.onEvent).toHaveBeenCalledOnce();
    expect(stream.onError).not.toHaveBeenCalled();
    expect(stream.cursors().slice(0, 3)).toEqual(["old-42", "old-42", "new-1"]);
    stream.handle.stop();
  });
});
