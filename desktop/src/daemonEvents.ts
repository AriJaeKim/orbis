import { invoke } from "@tauri-apps/api/core";
import { backoffCapMs } from "./connectionRuntime";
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
  id: string | null;
  eventName: string | null;
  event: DaemonLiveEvent;
}

export interface PollDaemonEventsOptions {
  lastEventId?: string | null;
  maxEvents?: number;
  timeoutMs?: number;
}

export function pollDaemonEvents(options: PollDaemonEventsOptions = {}): Promise<SsePollResult> {
  return invoke<SsePollResult>("daemon_poll_events", {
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

  if (frame.event === "stream_reset" || frame.event === "lagged") {
    const reason = text(parsed.reason);
    if (reason === null) return null;
    return {
      id: frame.id,
      eventName: frame.event,
      event: { type: frame.event, reason },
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
  onError?: (error: unknown) => void;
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

  let attempt = 0;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  const pump = async () => {
    while (active) {
      try {
        const res = await pollFn({
          lastEventId: cursor,
          maxEvents: options.maxEvents,
          timeoutMs: options.timeoutMs,
        });
        if (!active) break;
        if (res.eof && res.frames.length === 0) throw new Error("Daemon event stream closed");
        if (res.last_event_id !== null && res.last_event_id.length > 0) {
          cursor = res.last_event_id;
        }
        for (const frame of res.frames) {
          if (!active) return;
          if (frame.id !== null && frame.id.length > 0) {
            cursor = frame.id;
          }
          const decoded = parseDaemonSseFrame(frame);
          if (decoded !== null) {
            options.onEvent(decoded);
            attempt = 0;
          }
        }
      } catch (err) {
        if (!active) break;
        retryTimer = setTimeout(() => void pump(), backoffCapMs(attempt++));
        options.onError?.(err);
        break;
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
