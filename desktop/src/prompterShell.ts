/** Shell-side model and daemon orchestration helpers for the Prompter (OrchestratorPage) and Threads workspace. */
import type { OrchestratorState, PromptRequest, SendPromptHandler, StreamEntry, StreamEntryKind } from "./components/orchestrator-page/orchestratorPageModel";
import { normalizeRagTrace } from "./components/rag-trace";
import { resolveSelectedThreadId } from "./threadsWorkspaceModel";
import {
  appendDaemonThreadMessage,
  cancelDaemonDelegate,
  createDaemonDelegate,
  createDaemonThread,
  getDaemonDelegate,
  getDaemonThread,
  listDaemonDelegates,
  listDaemonThreads,
  sendDaemonHarnessPrompt,
  triageDaemonError,
  type AppendThreadMessageRequest,
  type AppendThreadMessageResponse,
  type CreateDelegateRequest,
  type CreateDelegateResponse,
  type CreateThreadRequest,
  type DaemonDelegateRun,
  type DaemonErrorTriage,
  type DaemonLiveEvent,
  type DaemonNextAction,
  type DaemonThreadMessage,
  type DaemonThreadRecord,
  type DelegateState,
  type HarnessPromptRequest,
  type HarnessPromptResponse,
  type ThreadMessageRole,
} from "./daemonApi";
import type { DashboardSnapshot } from "./types";

export const PROMPTER_LABEL = "Prompter";
export const PROMPTER_MODEL_UNKNOWN = "n/a";
export const DEFAULT_THREAD_PROVIDER = "claude";
export const DEFAULT_THREAD_MODEL = "claude-sonnet-4-6";

export interface PrompterShellState {
  open: boolean;
}

export const PROMPTER_CLOSED: PrompterShellState = { open: false };

export const openPrompter = (): PrompterShellState => ({ open: true });
export const closePrompter = (): PrompterShellState => ({ open: false });
export const togglePrompter = (s: PrompterShellState): PrompterShellState => ({ open: !s.open });

/**
 * Orchestrator state from the dashboard snapshot. The snapshot carries no model or context data, so both stay
 * unknown ("n/a" / undefined) rather than invented or shown as 0.
 */
export function prompterStateFromSnapshot(snap: DashboardSnapshot | null, live: boolean): OrchestratorState {
  // Never claim "running" unless the data is live and fresh right now.
  const status = snap === null || !live ? "idle" : snap.level === "HOLD" ? "blocked" : "running";
  return { status, model: PROMPTER_MODEL_UNKNOWN };
}

/** Actual live transport: a live source AND a connection runtime that currently counts the data as live. */
export function prompterLive(source: { kind: string } | null | undefined, conn: { live: boolean } | null | undefined): boolean {
  return source?.kind === "live" && conn?.live === true;
}

/** Selecting any shell nav item leaves the Prompter and shows that view. */
export function selectViewClosingPrompter<V>(_prompter: PrompterShellState, id: V): { prompter: PrompterShellState; view: V } {
  return { prompter: closePrompter(), view: id };
}

/** Fail closed: only a real host handler on a live connection enables send; otherwise the page is read-only. */
export function prompterSendHandler(
  onSendPrompt: SendPromptHandler | undefined,
  connected: boolean,
): SendPromptHandler | undefined {
  return connected && typeof onSendPrompt === "function" ? onSendPrompt : undefined;
}

export type SseConnectionState = "idle" | "connected" | "fallback";

export interface DaemonWorkspaceState {
  threads: Record<string, DaemonThreadRecord>;
  delegates: Record<string, DaemonDelegateRun>;
  /** Monotonic sequence counter for delegate live events and local mutations. */
  delegateEventSeq: number;
  /** Latest live sequence number observed per delegate ID. */
  delegateLiveSeqById: Record<string, number>;
  /** Sequence number at which the latest applied delegate snapshot started loading. */
  delegateSnapshotSeq: number;
  selectedThreadId: string | null;
  streamingMessages: Record<string, Record<string, string>>;
  promptInFlight: boolean;
  sseStatus: SseConnectionState;
  lastEventId: string | null;
  error: string | null;
}

export const INITIAL_DAEMON_WORKSPACE: DaemonWorkspaceState = {
  threads: {},
  delegates: {},
  delegateEventSeq: 0,
  delegateLiveSeqById: {},
  delegateSnapshotSeq: 0,
  selectedThreadId: null,
  streamingMessages: {},
  promptInFlight: false,
  sseStatus: "idle",
  lastEventId: null,
  error: null,
};

/** Keep prompt results attached to their source thread; selection is an explicit caller decision. */
export function applyPromptThreadUpdate(
  state: DaemonWorkspaceState,
  thread: DaemonThreadRecord,
  selectThread = false,
): DaemonWorkspaceState {
  return {
    ...state,
    threads: { ...state.threads, [thread.id]: thread },
    ...(selectThread ? { selectedThreadId: thread.id } : {}),
  };
}

/**
 * Replace cached threads with the authoritative daemon snapshot: IDs that disappeared are pruned,
 * and the selection falls back to the Main Console when the selected thread is gone.
 */
export function reconcileThreadsSnapshot(
  prev: DaemonWorkspaceState,
  threadsList: readonly DaemonThreadRecord[],
): DaemonWorkspaceState {
  const threads: Record<string, DaemonThreadRecord> = {};
  for (const t of threadsList) threads[t.id] = t;
  const selectedThreadId = resolveSelectedThreadId(
    prev.selectedThreadId,
    threadsList.filter((thread) => !thread.archived).map((thread) => thread.id),
  );
  return { ...prev, threads, selectedThreadId };
}

export function prompterStateFromThread(
  snap: DashboardSnapshot | null,
  live: boolean,
  activeThread: DaemonThreadRecord | null,
  promptInFlight: boolean = false,
): OrchestratorState {
  const base = prompterStateFromSnapshot(snap, live);
  const model = activeThread?.model && activeThread.model.trim().length > 0
    ? activeThread.model
    : base.model;
  const status = !live
    ? "idle"
    : promptInFlight
      ? "running"
      : base.status;
  return { status, model };
}

function mapRoleToStreamKind(role: ThreadMessageRole): StreamEntryKind {
  switch (role) {
    case "user":
      return "user";
    case "assistant":
      return "orchestrator";
    case "delegate":
      return "delegate";
    case "system":
      return "system";
  }
}

export function isTokenLimitFinishReason(finishReason: string | null | undefined): boolean {
  if (!finishReason) return false;
  const normalized = finishReason.trim().toLowerCase();
  return normalized === "length" || normalized === "max_tokens";
}

/** Convert a thread's persisted messages, active SSE deltas, and child delegates into `StreamEntry[]`. */
export function threadMessagesToStreamEntries(
  thread: DaemonThreadRecord | null,
  delegates: readonly DaemonDelegateRun[] = [],
  streamingDeltas?: Record<string, string>,
): StreamEntry[] {
  if (!thread) return [];
  const entries: StreamEntry[] = [];
  let seq = 1;
  const seenMsgIds = new Set<string>();

  for (const msg of thread.messages) {
    seenMsgIds.add(msg.id);
    const delta = streamingDeltas?.[msg.id];
    const text = delta && delta.length > msg.content.length ? delta : msg.content;
    const isPartial = msg.role === "assistant" && (Boolean(msg.partial) || isTokenLimitFinishReason(msg.finish_reason));
    const metaObj = msg.metadata && typeof msg.metadata === "object" ? msg.metadata : null;
    const ragTrace = msg.role === "assistant"
      ? normalizeRagTrace(
          msg.rag_trace ?? metaObj?.rag_trace ?? msg.rag ?? metaObj?.rag,
          msg.rag_context_preview ?? metaObj?.rag_context_preview,
        )
      : null;
    entries.push({
      seq: seq++,
      kind: mapRoleToStreamKind(msg.role),
      ...(msg.role === "assistant" ? {
        replyId: JSON.stringify([thread.id, msg.id]),
        streaming: Boolean(delta && delta.length > msg.content.length && !msg.finish_reason && !isPartial),
      } : {}),
      text,
      createdAt: msg.created_at,
      ...(isPartial ? { partial: true } : {}),
      ...(msg.finish_reason != null ? { finishReason: msg.finish_reason } : {}),
      ...(ragTrace !== null ? { ragTrace } : {}),
    });
  }

  if (streamingDeltas) {
    for (const [msgId, text] of Object.entries(streamingDeltas)) {
      if (seenMsgIds.has(msgId) || text.length === 0) continue;
      entries.push({
        seq: seq++,
        kind: "orchestrator",
        replyId: JSON.stringify([thread.id, msgId]),
        streaming: true,
        text,
      });
    }
  }

  for (const d of delegates) {
    if (d.parent_thread_id !== thread.id) continue;
    entries.push({
      seq: seq++,
      kind: "delegate",
      agent: d.id,
      status: d.state,
      text: d.summary && d.summary.trim().length > 0 ? d.summary : `${d.provider}/${d.model}`,
    });
  }

  return entries;
}

function normalizeDelegateState(raw: string): DelegateState {
  switch (raw.trim().toLowerCase()) {
    case "starting":
      return "starting";
    case "working":
    case "running":
      return "working";
    case "completed":
      return "completed";
    case "failed":
      return "failed";
    case "cancelled":
    case "canceled":
      return "cancelled";
    default:
      return "working";
  }
}

/** Pure reducer applying a typed `DaemonLiveEvent` from `startDaemonEventStream` onto workspace state. */
export function applyDaemonLiveEvent(
  state: DaemonWorkspaceState,
  event: DaemonLiveEvent,
  eventId: string | null = null,
  seq?: number,
): DaemonWorkspaceState {
  const nextEventId = eventId && eventId.length > 0 ? eventId : state.lastEventId;

  switch (event.type) {
    case "thread_message_delta": {
      const prevThreadDeltas = state.streamingMessages[event.thread_id] ?? {};
      const prevText = prevThreadDeltas[event.message_id] ?? "";
      return {
        ...state,
        sseStatus: "connected",
        lastEventId: nextEventId,
        streamingMessages: {
          ...state.streamingMessages,
          [event.thread_id]: {
            ...prevThreadDeltas,
            [event.message_id]: prevText + event.delta,
          },
        },
      };
    }
    case "delegate_state_changed": {
      const nextSeq = seq ?? state.delegateEventSeq + 1;
      const existing = state.delegates[event.task_id];
      const nextLiveSeqById = {
        ...state.delegateLiveSeqById,
        [event.task_id]: Math.max(state.delegateLiveSeqById[event.task_id] ?? 0, nextSeq),
      };
      if (!existing) {
        // Never guess parent_thread_id for an unseen delegate; wait for authoritative getDaemonDelegate.
        return {
          ...state,
          sseStatus: "connected",
          lastEventId: nextEventId,
          delegateEventSeq: Math.max(state.delegateEventSeq, nextSeq),
          delegateLiveSeqById: nextLiveSeqById,
        };
      }
      const updated: DaemonDelegateRun = {
        ...existing,
        state: normalizeDelegateState(event.state),
        summary: event.summary ?? existing.summary,
        updated_at: new Date().toISOString(),
      };
      return {
        ...state,
        sseStatus: "connected",
        lastEventId: nextEventId,
        delegateEventSeq: Math.max(state.delegateEventSeq, nextSeq),
        delegateLiveSeqById: nextLiveSeqById,
        delegates: {
          ...state.delegates,
          [event.task_id]: withObservedDelegateStart(updated, existing),
        },
      };
    }
    case "harness_prompt_started":
      return { ...state, sseStatus: "connected", lastEventId: nextEventId, promptInFlight: true };
    case "harness_prompt_finished":
      return { ...state, sseStatus: "connected", lastEventId: nextEventId, promptInFlight: false };
    case "heartbeat":
    case "local_reading_updated":
    case "stream_reset":
    case "lagged":
      return { ...state, sseStatus: "connected", lastEventId: nextEventId };
  }
}

function withObservedDelegateStart(
  delegate: DaemonDelegateRun, previous?: DaemonDelegateRun,
): DaemonDelegateRun {
  const startedAt = delegate.started_at ?? previous?.started_at;
  return startedAt ? { ...delegate, started_at: startedAt } : delegate;
}

/**
 * Hydrate the delegate roster from a durable `list_delegates` snapshot without
 * overwriting any delegate that received a newer live SSE event or mutation
 * after `snapshotStartSeq`.
 */
export function hydrateDaemonDelegatesSnapshot(
  state: DaemonWorkspaceState,
  delegates: readonly DaemonDelegateRun[],
  snapshotStartSeq: number,
): DaemonWorkspaceState {
  if (snapshotStartSeq < state.delegateSnapshotSeq) {
    return state;
  }
  const nextDelegates: Record<string, DaemonDelegateRun> = { ...state.delegates };
  for (const d of delegates) {
    const liveSeq = state.delegateLiveSeqById[d.id] ?? 0;
    if (liveSeq > snapshotStartSeq && nextDelegates[d.id]) {
      continue;
    }
    nextDelegates[d.id] = withObservedDelegateStart(d, nextDelegates[d.id]);
  }
  return {
    ...state,
    delegates: nextDelegates,
    delegateSnapshotSeq: snapshotStartSeq,
  };
}

/**
 * Apply an authoritative `DaemonDelegateRun` fetched via `getDaemonDelegate` for an
 * SSE event at `atSeq`, ignoring stale responses if a newer event already landed.
 */
export function applyAuthoritativeDelegate(
  state: DaemonWorkspaceState,
  delegate: DaemonDelegateRun,
  atSeq?: number,
): DaemonWorkspaceState {
  const liveSeq = state.delegateLiveSeqById[delegate.id] ?? 0;
  if (atSeq !== undefined && liveSeq > atSeq && state.delegates[delegate.id]) {
    return state;
  }
  const nextSeq = atSeq !== undefined ? Math.max(state.delegateEventSeq, atSeq) : state.delegateEventSeq + 1;
  return {
    ...state,
    delegateEventSeq: nextSeq,
    delegateLiveSeqById: {
      ...state.delegateLiveSeqById,
      [delegate.id]: Math.max(liveSeq, nextSeq),
    },
    delegates: {
      ...state.delegates,
      [delegate.id]: withObservedDelegateStart(delegate, state.delegates[delegate.id]),
    },
  };
}

/** Record a locally initiated delegate creation or cancellation in the roster. */
export function upsertDaemonDelegate(
  state: DaemonWorkspaceState,
  delegate: DaemonDelegateRun,
  seq?: number,
): DaemonWorkspaceState {
  const nextSeq = seq ?? state.delegateEventSeq + 1;
  return {
    ...state,
    delegateEventSeq: Math.max(state.delegateEventSeq, nextSeq),
    delegateLiveSeqById: {
      ...state.delegateLiveSeqById,
      [delegate.id]: Math.max(state.delegateLiveSeqById[delegate.id] ?? 0, nextSeq),
    },
    delegates: {
      ...state.delegates,
      [delegate.id]: withObservedDelegateStart(delegate, state.delegates[delegate.id]),
    },
    error: null,
  };
}

export interface DaemonClientDeps {
  listThreads: () => Promise<DaemonThreadRecord[]>;
  listDelegates: () => Promise<DaemonDelegateRun[]>;
  createThread: (payload: CreateThreadRequest) => Promise<DaemonThreadRecord>;
  getThread: (id: string) => Promise<DaemonThreadRecord>;
  appendMessage: (id: string, payload: AppendThreadMessageRequest) => Promise<AppendThreadMessageResponse>;
  createDelegate: (payload: CreateDelegateRequest) => Promise<CreateDelegateResponse>;
  getDelegate: (id: string) => Promise<DaemonDelegateRun>;
  cancelDelegate: (id: string, reason?: string) => Promise<DaemonDelegateRun>;
  harnessPrompt: (payload: HarnessPromptRequest) => Promise<HarnessPromptResponse>;
}

export const DEFAULT_DAEMON_DEPS: DaemonClientDeps = {
  listThreads: listDaemonThreads,
  listDelegates: listDaemonDelegates,
  createThread: createDaemonThread,
  getThread: getDaemonThread,
  appendMessage: appendDaemonThreadMessage,
  createDelegate: createDaemonDelegate,
  getDelegate: getDaemonDelegate,
  cancelDelegate: cancelDaemonDelegate,
  harnessPrompt: sendDaemonHarnessPrompt,
};

export interface SendPromptResult {
  accepted: boolean;
  thread: DaemonThreadRecord;
  reply?: HarnessPromptResponse;
  error?: string;
}

export type PromptThreadUpdateStage = "created" | "updated";

/** Only creation can establish a selection, and only while the send still owns navigation. */
export function promptUpdateMaySelectThread(
  stage: PromptThreadUpdateStage,
  sendNavigationIntent: number,
  currentNavigationIntent: number,
): boolean {
  return stage === "created" && sendNavigationIntent === currentNavigationIntent;
}

/** Append user prompt, invoke `daemon_harness_prompt`, and append assistant reply to the active thread. */
export async function sendPromptToDaemonThread(
  options: {
    thread: DaemonThreadRecord | null;
    request: PromptRequest;
    provider?: string;
    model?: string;
    onThreadUpdated?: (thread: DaemonThreadRecord, stage: PromptThreadUpdateStage) => void;
  },
  deps: DaemonClientDeps = DEFAULT_DAEMON_DEPS,
): Promise<SendPromptResult> {
  const provider = options.thread?.provider || options.provider || DEFAULT_THREAD_PROVIDER;
  const model = options.thread?.model || options.model || DEFAULT_THREAD_MODEL;
  let thread = options.thread;

  if (!thread) {
    const title = options.request.text.trim().slice(0, 48) || "New Thread";
    thread = await deps.createThread({ title, provider, model });
    options.onThreadUpdated?.(thread, "created");
  }

  const afterUser = await deps.appendMessage(thread.id, {
    role: "user",
    content: options.request.text,
  });
  thread = afterUser.thread;
  options.onThreadUpdated?.(thread, "updated");

  const reply = await deps.harnessPrompt({
    target: thread.provider || provider,
    model: thread.model || model,
    prompt: options.request.text,
    thread_id: thread.id,
  });

  const isPartial = isTokenLimitFinishReason(reply.finish_reason);
  const normalizedFinishReason = reply.finish_reason?.trim();
  const replyRagTrace = reply.rag_trace ?? reply.rag;
  const replyMetadata = replyRagTrace !== undefined
    ? {
        rag_trace: replyRagTrace,
        ...(reply.rag_context_preview ? { rag_context_preview: reply.rag_context_preview } : {}),
      }
    : undefined;
  const afterAssistant = await deps.appendMessage(thread.id, {
    role: "assistant",
    content: reply.content,
    ...(normalizedFinishReason ? { finish_reason: normalizedFinishReason } : {}),
    ...(isPartial ? { partial: true } : {}),
    ...(replyMetadata ? { metadata: replyMetadata } : {}),
  });
  thread = afterAssistant.thread;
  options.onThreadUpdated?.(thread, "updated");

  return { accepted: true, thread, reply };
}

export function formatDaemonError(err: unknown, fallback: string): string {
  if (err && typeof err === "object" && ("code" in err || "next_action" in err || "daemon_code" in err)) {
    return triageDaemonError(err, fallback).guidance;
  }
  if (typeof err === "string" && err.trim().length > 0) return err;
  if (err && typeof err === "object" && "message" in err && typeof (err as { message: unknown }).message === "string") {
    const msg = (err as { message: string }).message.trim();
    if (msg.length > 0) return msg;
  }
  return fallback;
}

export { triageDaemonError, type DaemonErrorTriage, type DaemonNextAction, type DaemonThreadMessage };
