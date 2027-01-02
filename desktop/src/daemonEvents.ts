import { Channel, invoke } from "@tauri-apps/api/core";
import { backoffDelayMs } from "./connectionRuntime";
import { processSseBatch } from "./daemonEventChannel";
import { finite, isObj, text } from "./daemonValues";

export interface SseWireFrame {
  id: string | null;
  event: string | null;
  data: string;
}

export interface SsePollResult {
  frames: SseWireFrame[];
  last_event_id: string | null;
  eof: boolean;
}

export type DaemonLiveEvent =
  | {
      type: "thread_message_delta";
      thread_id: string;
      message_id: string;
      delta: string;
      done?: boolean;
    }
  | {
      type: "delegate_state_changed";
      task_id: string;
      state: string;
      summary?: string;
    }
  | {
      type: "local_reading_updated";
      snapshot: Record<string, unknown>;
      updated_at?: string;
    }
  | {
      type: "heartbeat";
      timestamp: string;
    }
  | {
      type: "harness_prompt_started";
      request_id: string;
      target: string;
      model: string;
    }
  | {
      type: "harness_prompt_finished";
      request_id: string;
      target: string;
      model: string;
      outcome: string;
      elapsed_ms: number;
      upstream_status?: number;
      prompt_tokens?: number;
      completion_tokens?: number;
      total_tokens?: number;
    }
  | {
      type: "stream_reset";
      reason: string;
    }
  | {
      type: "lagged";
      reason: string;
    };

export interface ParsedSseEvent {
  /** Resume point, including current_cursor for an unnumbered recovery pair. */
  id: string | null;
  eventName: string | null;
  event: DaemonLiveEvent;
}

export interface PollDaemonEventsOptions {
  streamId?: string;
  lastEventId?: string | null;
  maxEvents?: number;
  timeoutMs?: number;
}

export type DaemonStreamMessage =
  | ({ type: "batch" } & SsePollResult)
  | { type: "eof"; last_event_id: string | null }
  | { type: "error"; error: unknown };

/** Subscribe to native batches directly. The returned function closes only this subscription. */
export async function subscribeDaemonEvents(
  onMessage: (message: DaemonStreamMessage) => void,
  options: Omit<PollDaemonEventsOptions, "streamId"> = {},
): Promise<() => Promise<void>> {
  const streamId = crypto.randomUUID();
  const onEvent = new Channel<DaemonStreamMessage>();
  let active = true;
  onEvent.onmessage = (message) => {
    if (active) onMessage(message);
  };
  await invoke<void>("daemon_stream_events", {
    streamId,
    onEvent,
    lastEventId: options.lastEventId ?? null,
    maxEvents: options.maxEvents ?? null,
    timeoutMs: options.timeoutMs ?? null,
  });
  return async () => {
    active = false;
    await invoke("daemon_close_events", { streamId });
  };
}

export function pollDaemonEvents(options: PollDaemonEventsOptions = {}): Promise<SsePollResult> {
  return invoke<SsePollResult>("daemon_poll_events", {
    ...(options.streamId ? { streamId: options.streamId } : {}),
    lastEventId: options.lastEventId ?? null,
    maxEvents: options.maxEvents ?? null,
    timeoutMs: options.timeoutMs ?? null,
  });
}

/** Parse complete SSE frames (`\n\n`-delimited) from a wire chunk, returning parsed frames and any trailing tail. */
export function parseSseWireChunk(raw: string): { frames: SseWireFrame[]; rest: string } {
  const normalized = raw.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const frames: SseWireFrame[] = [];
  let offset = 0;
  while (true) {
    const sep = normalized.indexOf("\n\n", offset);
    if (sep === -1) break;
    const block = normalized.slice(offset, sep);
    offset = sep + 2;
    let id: string | null = null;
    let event: string | null = null;
    const dataLines: string[] = [];
    for (const line of block.split("\n")) {
      if (line.length === 0 || line.startsWith(":")) continue;
      const colon = line.indexOf(":");
      const field = colon === -1 ? line : line.slice(0, colon);
      const rawVal = colon === -1 ? "" : line.slice(colon + 1);
      const val = rawVal.startsWith(" ") ? rawVal.slice(1) : rawVal;
      if (field === "id" && !val.includes("\0")) id = val;
      else if (field === "event") event = val;
      else if (field === "data") dataLines.push(val);
    }
    if (dataLines.length > 0 || event !== null || id !== null) {
      frames.push({ id, event, data: dataLines.join("\n") });
    }
  }
  return { frames, rest: normalized.slice(offset) };
}

// Match the native header limit and the daemon's epoch-u64 format. Legacy bare
// sequence numbers always fail the epoch check, so cannot be recovery points.
const MAX_LAST_EVENT_ID_LEN = 128;

export interface ParsedSequencedCursor {
  epoch: string | null;
  seq: bigint;
}

export function parseSequencedCursor(value: unknown): ParsedSequencedCursor | null {
  if (typeof value !== "string" || value.length === 0 || value.length > MAX_LAST_EVENT_ID_LEN) {
    return null;
  }
  const match = /^(?:([a-zA-Z0-9]+)-)?([0-9]+)$/.exec(value);
  if (!match) return null;
  const seq = BigInt(match[2]);
  if (seq > 0xffff_ffff_ffff_ffffn) return null;
  return { epoch: match[1] ?? null, seq };
}

/**
 * True when `nextId` is a valid `<epoch>-<u64>` or `<u64>` SSE cursor that strictly
 * advances `currentCursor` without downgrading an epoch-qualified cursor to a bare integer.
 */
export function isMonotonicSequencedCursor(
  currentCursor: string | null,
  nextId: string | null,
): nextId is string {
  const next = parseSequencedCursor(nextId);
  if (!next) return false;
  if (!currentCursor) return true;
  const current = parseSequencedCursor(currentCursor);
  if (!current) return true;
  if (current.epoch !== null && next.epoch === null) return false;
  if (current.epoch === next.epoch) return next.seq > current.seq;
  return true;
}

function recoveryCursor(value: unknown): string | null {
  const parsed = parseSequencedCursor(value);
  return parsed && parsed.epoch !== null ? (value as string) : null;
}

export function isRecoveryControl(name: string | null): boolean {
  return name === "stream_reset" || name === "lagged" || name === "resnapshot_required";
}

/** Validate and decode one SSE frame into a typed `DaemonLiveEvent`; returns null on malformed/unknown payloads. */
export function parseDaemonSseFrame(frame: SseWireFrame): ParsedSseEvent | null {
  if (frame.data.length === 0) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(frame.data);
  } catch {
    return null;
  }
  if (!isObj(parsed)) return null;

  if (isRecoveryControl(frame.event)) {
    const reason = text(parsed.reason);
    if (reason === null) return null;
    const metadata = frame.event === "resnapshot_required";
    const lagged = frame.event === "lagged" || (metadata && reason === "subscriber_lagged");
    return {
      id: metadata ? recoveryCursor(parsed.current_cursor) : frame.id,
      eventName: frame.event,
      event: { type: lagged ? "lagged" : "stream_reset", reason },
    };
  }

  const eventType = text(parsed.type);
  if (eventType === null) return null;
  const id = frame.id;
  const eventName = frame.event;

  switch (eventType) {
    case "thread_message_delta": {
      const threadId = text(parsed.thread_id);
      const messageId = text(parsed.message_id);
      const delta = typeof parsed.delta === "string" ? parsed.delta : null;
      if (threadId === null || messageId === null || delta === null) return null;
      return {
        id,
        eventName,
        event: {
          type: "thread_message_delta",
          thread_id: threadId,
          message_id: messageId,
          delta,
          ...(typeof parsed.done === "boolean" ? { done: parsed.done } : {}),
        },
      };
    }
    case "delegate_state_changed": {
      const taskId = text(parsed.task_id);
      const state = text(parsed.state);
      if (taskId === null || state === null) return null;
      const summary = text(parsed.summary);
      return {
        id,
        eventName,
        event: {
          type: "delegate_state_changed",
          task_id: taskId,
          state,
          ...(summary !== null ? { summary } : {}),
        },
      };
    }
    case "local_reading_updated": {
      if (!isObj(parsed.snapshot)) return null;
      const updatedAt = text(parsed.updated_at);
      return {
        id,
        eventName,
        event: {
          type: "local_reading_updated",
          snapshot: parsed.snapshot,
          ...(updatedAt !== null ? { updated_at: updatedAt } : {}),
        },
      };
    }
    case "heartbeat": {
      const timestamp = text(parsed.timestamp);
      if (timestamp === null) return null;
      return { id, eventName, event: { type: "heartbeat", timestamp } };
    }
    case "harness_prompt_started": {
      const requestId = text(parsed.request_id);
      const target = text(parsed.target);
      const model = text(parsed.model);
      if (requestId === null || target === null || model === null) return null;
      return { id, eventName, event: { type: "harness_prompt_started", request_id: requestId, target, model } };
    }
    case "harness_prompt_finished": {
      const requestId = text(parsed.request_id);
      const target = text(parsed.target);
      const model = text(parsed.model);
      const outcome = text(parsed.outcome);
      const elapsedMs = finite(parsed.elapsed_ms);
      if (requestId === null || target === null || model === null || outcome === null || elapsedMs === null) {
        return null;
      }
      const upstreamStatus = finite(parsed.upstream_status);
      const promptTokens = finite(parsed.prompt_tokens);
      const completionTokens = finite(parsed.completion_tokens);
      const totalTokens = finite(parsed.total_tokens);
      return {
        id,
        eventName,
        event: {
          type: "harness_prompt_finished",
          request_id: requestId,
          target,
          model,
          outcome,
          elapsed_ms: elapsedMs,
          ...(upstreamStatus !== null ? { upstream_status: upstreamStatus } : {}),
          ...(promptTokens !== null ? { prompt_tokens: promptTokens } : {}),
          ...(completionTokens !== null ? { completion_tokens: completionTokens } : {}),
          ...(totalTokens !== null ? { total_tokens: totalTokens } : {}),
        },
      };
    }
    default:
      return null;
  }
}

export interface DaemonEventStreamOptions {
  lastEventId?: string | null;
  maxEvents?: number;
  timeoutMs?: number;
  poll?: (options: PollDaemonEventsOptions) => Promise<SsePollResult>;
  onEvent: (event: ParsedSseEvent) => void;
  /** Invoked whenever the stream advances or resets its tracked `Last-Event-ID` cursor. */
  onCursor?: (cursor: string | null) => void;
  /** Once after a successful poll containing one or more resets. Failed polls refresh via onError. */
  onResnapshot?: () => void;
  /** Only a final, undelivered recovery is attached to the close error. */
  onError?: (error: unknown) => void;
}

export class DaemonEventStreamClosed extends Error {
  constructor(readonly recovery: ParsedSseEvent | null) {
    super("Daemon event stream closed");
  }
}

export interface DaemonEventStreamHandle {
  stop: () => void;
  lastEventId: () => string | null;
}

/**
 * Loopback SSE stream helper backed by `daemon_poll_events`. Tracks `Last-Event-ID` across reconnects
 * and stops cleanly when `stop()` is called.
 */
export function startDaemonEventStream(options: DaemonEventStreamOptions): DaemonEventStreamHandle {
  let active = true;
  let cursor: string | null = options.lastEventId ?? null;
  const pollFn = options.poll ?? pollDaemonEvents;
  // Keep the native socket across bounded IPC reads. A restarted pump owns a
  // different slot key so late cleanup cannot close its replacement.
  const streamId = options.poll ? undefined : crypto.randomUUID();
  const close = async () => {
    if (!streamId) return;
    try {
      await invoke("daemon_close_events", { streamId });
    } catch {
      // The native window may already have shut down.
    }
  };

  let attempt = 0;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  const pump = async () => {
    while (active) {
      try {
        const requestedCursor = cursor;
        const res = await pollFn({
          streamId,
          lastEventId: requestedCursor,
          maxEvents: options.maxEvents,
          timeoutMs: options.timeoutMs ?? 5_000,
        });
        if (!active) break;
        const outcome = processSseBatch(res, requestedCursor, cursor, () => active, options, false);
        cursor = outcome.cursor;
        if (outcome.recovery) throw new DaemonEventStreamClosed(outcome.recovery);
        if (res.eof) throw new DaemonEventStreamClosed(null);
        if (active && outcome.needsSnapshot) options.onResnapshot?.();
        if (outcome.delivered) attempt = 0;
      } catch (err) {
        if (active && streamId) await close();
        if (!active) break;
        retryTimer = setTimeout(() => void pump(), backoffDelayMs(attempt++));
        options.onError?.(err);
        break;
      } finally {
        // Wait for any in-flight open/read to settle before releasing its slot.
        if (!active) void close();
      }
    }
  };

  void pump();

  return {
    stop: () => {
      active = false;
      clearTimeout(retryTimer);
    },
    lastEventId: () => cursor,
  };
}
