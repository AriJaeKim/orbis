import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import {
  browserAppendThreadMessage,
  browserCancelDelegate,
  browserChangeThread,
  browserCreateDelegate,
  browserCreateThread,
  browserGetDelegate,
  browserGetThread,
  browserGetThreadPage,
  browserListDelegates,
  browserListThreads,
  browserSendHarnessPrompt,
  browserSendWebPrompt,
  browserTranscribeAudio,
  browserUploadAttachment,
  shouldUseBrowserDaemonTransport,
  type WebPromptRequest,
} from "./browserDaemonTransport";
import { finite, isObj, text } from "./daemonValues";

// ------------------------------------------------------------------------------------------------------------
// Migration PR 1: fw-daemon HTTP v1 routes (threads, delegates, harness prompt, and typed SSE stream).

export type ThreadMessageRole = "user" | "assistant" | "system" | "delegate";

export interface DaemonThreadMessage {
  id: string;
  role: ThreadMessageRole;
  content: string;
  created_at: string;
  finish_reason?: string | null;
  partial?: boolean;
  metadata?: Record<string, unknown> | null;
  rag_trace?: unknown;
  rag?: unknown;
  rag_context_preview?: string | null;
}

export interface DaemonThreadClearEvent {
  cleared_at: string;
  cleared_count: number;
  handoff_message_id: string;
}

export interface DaemonThreadRecord {
  id: string;
  project_id?: string | null;
  title: string;
  provider: string;
  model: string;
  created_at: string;
  updated_at: string;
  messages: DaemonThreadMessage[];
  clear_events?: DaemonThreadClearEvent[];
  /** `"main"` marks the permanent Main Console thread. */
  role?: string;
  pinned?: boolean;
  starred?: boolean;
  archived?: boolean;
}

export type ThreadPatch = Partial<Pick<DaemonThreadRecord, "title" | "pinned" | "starred" | "archived">>;
export type ThreadChange = { type: "update"; patch: ThreadPatch } | { type: "delete" };
export type ThreadPresentation = Required<Pick<DaemonThreadRecord, "id" | "title" | "pinned" | "starred" | "archived">>;

export interface DaemonThreadPage {
  thread: DaemonThreadRecord;
  older_cursor: string | null;
  has_more: boolean;
}

export interface CreateThreadRequest {
  id?: string;
  title: string;
  provider: string;
  model: string;
}

export interface AppendThreadMessageRequest {
  id?: string;
  role: ThreadMessageRole;
  content: string;
  finish_reason?: string;
  partial?: boolean;
  metadata?: Record<string, unknown>;
}

export interface AppendThreadMessageResponse {
  message: DaemonThreadMessage;
  thread: DaemonThreadRecord;
}

export type DelegateState = "starting" | "working" | "completed" | "failed" | "cancelled";

export interface DaemonDelegateRun {
  id: string;
  parent_thread_id: string;
  provider: string;
  model: string;
  title?: string;
  effort?: string;
  started_at?: string;
  completed_at?: string;
  worktree?: string | null;
  state: DelegateState;
  summary?: string | null;
  updated_at: string;
}

export interface CreateDelegateRequest {
  id?: string;
  parent_thread_id: string;
  provider: string;
  model: string;
  prompt: string;
  worktree?: string;
}

export interface CreateDelegateResponse {
  delegate: DaemonDelegateRun;
  command_plan?: unknown;
}

export interface HarnessPromptRequest {
  target: string;
  model: string;
  prompt: string;
  system?: string;
  max_tokens?: number;
  temperature?: number;
  thread_id?: string;
  max_context_bytes?: number;
}

export interface HarnessTokenUsage {
  prompt_tokens: number | null;
  completion_tokens: number | null;
  total_tokens: number | null;
}

export interface HarnessPromptResponse {
  request_id: string;
  target: string;
  model: string;
  content: string;
  finish_reason: string | null;
  usage: HarnessTokenUsage;
  elapsed_ms: number;
  rag_trace?: unknown;
  rag?: unknown;
  rag_context_preview?: string | null;
}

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

export function listDaemonThreads(): Promise<DaemonThreadRecord[]> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserListThreads();
  }
  return invoke<DaemonThreadRecord[]>("daemon_list_threads");
}

export function createDaemonThread(payload: CreateThreadRequest): Promise<DaemonThreadRecord> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCreateThread(payload);
  }
  return invoke<DaemonThreadRecord>("daemon_create_thread", { payload });
}

export async function changeDaemonThread(id: string, change: ThreadChange): Promise<ThreadPresentation | null> {
  const result: unknown = shouldUseBrowserDaemonTransport(isLiveTauri())
    ? await browserChangeThread(id, change)
    : await invoke("daemon_change_thread", { id, change });
  if (change.type === "delete" && isObj(result) && result.ok === true) return null;
  if (change.type === "update" && isObj(result) && result.id === id && typeof result.title === "string"
    && typeof result.pinned === "boolean" && typeof result.starred === "boolean" && typeof result.archived === "boolean") {
    return { id, title: result.title, pinned: result.pinned, starred: result.starred, archived: result.archived };
  }
  throw new Error("The daemon returned an invalid thread update.");
}

export function getDaemonThread(id: string): Promise<DaemonThreadRecord> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetThread(id);
  }
  return invoke<DaemonThreadRecord>("daemon_get_thread", { id });
}

export function getDaemonThreadPage(id: string, cursor: string | null = null): Promise<DaemonThreadPage> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetThreadPage(id, cursor);
  }
  return invoke<DaemonThreadPage>("daemon_get_thread_page", { id, cursor });
}

export function appendDaemonThreadMessage(
  id: string,
  payload: AppendThreadMessageRequest,
): Promise<AppendThreadMessageResponse> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserAppendThreadMessage(id, payload);
  }
  return invoke<AppendThreadMessageResponse>("daemon_append_thread_message", { id, payload });
}

export function listDaemonDelegates(): Promise<DaemonDelegateRun[]> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserListDelegates();
  }
  return invoke<DaemonDelegateRun[]>("daemon_list_delegates");
}

export function createDaemonDelegate(payload: CreateDelegateRequest): Promise<CreateDelegateResponse> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCreateDelegate(payload);
  }
  return invoke<CreateDelegateResponse>("daemon_create_delegate", { payload });
}

export function getDaemonDelegate(id: string): Promise<DaemonDelegateRun> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetDelegate(id);
  }
  return invoke<DaemonDelegateRun>("daemon_get_delegate", { id });
}

export function cancelDaemonDelegate(id: string, reason?: string): Promise<DaemonDelegateRun> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCancelDelegate(id, reason);
  }
  return invoke<DaemonDelegateRun>("daemon_cancel_delegate", { id, reason: reason ?? null });
}

export function sendDaemonHarnessPrompt(payload: HarnessPromptRequest): Promise<HarnessPromptResponse> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserSendHarnessPrompt(payload);
  }
  return invoke<HarnessPromptResponse>("daemon_harness_prompt", { payload });
}

export function sendDaemonWebPrompt(payload: WebPromptRequest): Promise<Record<string, unknown>> {
  return browserSendWebPrompt(payload);
}

export function uploadDaemonAttachment(dataUrl: string, name?: string) {
  return browserUploadAttachment(dataUrl, name);
}

export function transcribeDaemonAudio(dataUrl: string): Promise<string> {
  return browserTranscribeAudio(dataUrl);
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

  const pump = async () => {
    while (active) {
      try {
        const res = await pollFn({
          lastEventId: cursor,
          maxEvents: options.maxEvents,
          timeoutMs: options.timeoutMs,
        });
        if (!active) break;
        if (res.last_event_id !== null && res.last_event_id.length > 0) {
          cursor = res.last_event_id;
        }
        for (const frame of res.frames) {
          if (frame.id !== null && frame.id.length > 0) {
            cursor = frame.id;
          }
          const decoded = parseDaemonSseFrame(frame);
          if (decoded !== null) {
            options.onEvent(decoded);
          }
        }
      } catch (err) {
        if (!active) break;
        options.onError?.(err);
        break;
      }
    }
  };

  void pump();

  return {
    stop: () => {
      active = false;
    },
    lastEventId: () => cursor,
  };
}
