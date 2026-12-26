import { providerDefaults, resolveThreadRoute } from "./threadRoute";
import { ATTACHMENT_ONLY_PROMPT, uploadComposerFiles } from "./composerUploads";
import { historyRefreshNeeded, sendRecordedTurn, type RecordedTurnReceipt } from "./components/orchestrator-page/recordedTurn";
import { isTokenLimitFinishReason } from "./prompterStream";
export * from "./prompterStream";
/** Shell-side model and daemon orchestration helpers for the Prompter (OrchestratorPage) and Threads workspace. */
import type { OrchestratorState, PromptRequest } from "./components/orchestrator-page/orchestratorPageModel";
import { resolveSelectedThreadId } from "./threadsWorkspaceModel";
import type { ThreadPresentation } from "./daemonThreads";
import { isChildLinkId, type ThreadChildLink } from "./threadChildLinks";
import {
  appendDaemonThreadMessage,
  cancelDaemonDelegate,
  createDaemonDelegate,
  createDaemonThread,
  getDaemonDelegate,
  getDaemonThread,
  listDaemonDelegates,
  sendDaemonHarnessPrompt,
  sendDaemonWebPrompt,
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
  type DaemonThreadSummary,
  type DelegateState,
  type HarnessPromptRequest,
  type HarnessPromptResponse,
} from "./daemonApi";
import type { DashboardSnapshot } from "./types";

import { DEFAULT_THREAD_MODEL, DEFAULT_THREAD_PROVIDER, prompterStateFromSnapshot } from "./prompterVisibility";
export * from "./prompterVisibility";

export type SseConnectionState = "idle" | "connected" | "fallback";

export interface DaemonWorkspaceState {
  childLinks?: readonly ThreadChildLink[];
  threads: Record<string, DaemonThreadRecord & { message_count?: number | null }>;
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
  /** Outstanding SSE starts, keyed by request so replayed events are idempotent. */
  activePromptIds?: readonly string[];
  /** Local requests can start before SSE connects and settle after a server finish. */
  localPromptCount?: number;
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

export function updateLocalPromptCount(state: DaemonWorkspaceState, change: 1 | -1): DaemonWorkspaceState {
  const localPromptCount = Math.max(0, (state.localPromptCount ?? 0) + change);
  return { ...state, localPromptCount, promptInFlight: localPromptCount > 0 || Boolean(state.activePromptIds?.length) };
}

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

/** Applies a confirmed thread edit. Null means the thread was deleted. */
export function applyThreadChange(
  state: DaemonWorkspaceState, id: string, updated: ThreadPresentation | null,
): DaemonWorkspaceState {
  const threads = { ...state.threads };
  if (updated && threads[id]) threads[id] = { ...threads[id], ...updated };
  if (!updated) delete threads[id];
  const selectedThreadId = state.selectedThreadId === id && (!updated || updated.archived)
    ? resolveSelectedThreadId(null, Object.values(threads).filter(thread => !thread.archived).map(thread => thread.id))
    : state.selectedThreadId;
  return { ...state, threads, selectedThreadId };
}

/** A partial scan cannot prove absence. Local mutations win per ID, without
 * discarding unrelated rows or mistaking page hydration for a local edit.
 */
export function reconcileThreadsSnapshot(
  prev: DaemonWorkspaceState,
  summaries: readonly (DaemonThreadSummary | ThreadChildLink)[],
  complete = true,
  changed: ReadonlySet<string> = new Set(),
): DaemonWorkspaceState {
  const threads: DaemonWorkspaceState["threads"] = complete ? {} : { ...prev.threads };
  const links = new Map((complete ? [] : prev.childLinks ?? []).map(link => [link.id, link]));
  for (const summary of summaries) {
    if ("parent_thread_id" in summary) {
      links.set(summary.id, summary);
      continue;
    }
    if (changed.has(summary.id)) continue;
    const current = prev.threads[summary.id];
    // A level cleared elsewhere is absent from the summary.
    threads[summary.id] = { ...current, ...summary, effort: summary.effort, messages: current?.messages ?? [] };
  }
  for (const id of changed) {
    if (prev.threads[id]) threads[id] = prev.threads[id];
  }
  const selectedThreadId = prev.selectedThreadId && !isChildLinkId(prev.selectedThreadId) && (!complete || changed.has(prev.selectedThreadId))
    ? prev.selectedThreadId
    : resolveSelectedThreadId(prev.selectedThreadId,
        Object.values(threads).filter((thread) => !thread.archived).map((thread) => thread.id));
  return { ...prev, threads, childLinks: [...links.values()], selectedThreadId };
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

function normalizeDelegateState(raw: string): DelegateState {
  switch (raw.trim().toLowerCase()) {
    case "starting":
      return "starting";
    case "working":
    case "running":
      return "working";
    case "blocked":
      return "blocked";
    case "no_change":
      return "no_change";
    case "continued":
      return "continued";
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
  const connection = { sseStatus: "connected" as const, lastEventId: eventId || state.lastEventId };

  switch (event.type) {
    case "thread_message_delta": {
      const prevThreadDeltas = state.streamingMessages[event.thread_id] ?? {};
      const prevText = prevThreadDeltas[event.message_id] ?? "";
      return {
        ...state, ...connection,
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
          ...state, ...connection,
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
        ...state, ...connection,
        delegateEventSeq: Math.max(state.delegateEventSeq, nextSeq),
        delegateLiveSeqById: nextLiveSeqById,
        delegates: {
          ...state.delegates,
          [event.task_id]: withObservedDelegateStart(updated, existing),
        },
      };
    }
    case "harness_prompt_started":
    case "harness_prompt_finished": {
      const active = new Set(state.activePromptIds);
      if (event.type === "harness_prompt_started") active.add(event.request_id);
      else if (!active.delete(event.request_id)) {
        // An unmatched finish cannot release the deletion guard for a local send.
        return { ...state, ...connection };
      }
      return { ...state, ...connection, activePromptIds: [...active], promptInFlight: active.size > 0 || Boolean(state.localPromptCount) };
    }
    case "stream_reset":
    case "lagged":
      // A lost finish or restarted daemon can otherwise pin the UI in Running.
      return { ...state, ...connection, lastEventId: eventId, activePromptIds: [],
        promptInFlight: Boolean(state.localPromptCount) };
    case "heartbeat":
    case "local_reading_updated":
      return { ...state, ...connection };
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
    const previous = nextDelegates[d.id];
    // Keep a full summary already read for this same revision of the run.
    const kept = d.summary_truncated && previous && !previous.summary_truncated && previous.updated_at === d.updated_at
      ? { ...d, summary: previous.summary, summary_truncated: false } : d;
    nextDelegates[d.id] = withObservedDelegateStart(kept, previous);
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
  listDelegates: () => Promise<DaemonDelegateRun[]>;
  createThread: (payload: CreateThreadRequest) => Promise<DaemonThreadRecord>;
  getThread: (id: string) => Promise<DaemonThreadRecord>;
  appendMessage: (id: string, payload: AppendThreadMessageRequest,
    current?: DaemonThreadRecord) => Promise<AppendThreadMessageResponse>;
  createDelegate: (payload: CreateDelegateRequest) => Promise<CreateDelegateResponse>;
  getDelegate: (id: string) => Promise<DaemonDelegateRun>;
  cancelDelegate: (id: string, reason?: string) => Promise<DaemonDelegateRun>;
  webPrompt?: typeof sendDaemonWebPrompt;
  providerDefaults?: (id: string) => Promise<{ model?: string; effort?: string }>;
  harnessPrompt: (payload: HarnessPromptRequest) => Promise<HarnessPromptResponse>;
}

export const DEFAULT_DAEMON_DEPS: DaemonClientDeps = {
  listDelegates: listDaemonDelegates,
  createThread: createDaemonThread,
  getThread: getDaemonThread,
  appendMessage: appendDaemonThreadMessage,
  createDelegate: createDaemonDelegate,
  getDelegate: getDaemonDelegate,
  cancelDelegate: cancelDaemonDelegate,
  harnessPrompt: sendDaemonHarnessPrompt,
  webPrompt: sendDaemonWebPrompt,
  providerDefaults,
};

export interface SendPromptResult {
  accepted: boolean;
  thread: DaemonThreadRecord;
  reply?: HarnessPromptResponse;
  receipt?: RecordedTurnReceipt;
  refreshNeeded?: boolean;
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

/** A send can lose its destination or live connection during asynchronous preparation. */
export async function sendPromptToDaemonThread(
  options: {
    thread: DaemonThreadRecord | null;
    request: PromptRequest;
    provider?: string;
    model?: string;
    effort?: string;
    isCurrent?: () => boolean;
    onThreadUpdated?: (thread: DaemonThreadRecord, stage: PromptThreadUpdateStage) => void;
  },
  deps: DaemonClientDeps = DEFAULT_DAEMON_DEPS,
): Promise<SendPromptResult> {
  const requireCurrent = () => {
    if (options.isCurrent && !options.isCurrent()) throw new Error("Prompt not sent. Check the thread and connection.");
  };
  const provider = options.thread?.provider || options.provider || DEFAULT_THREAD_PROVIDER;
  const model = options.thread?.model || options.model || DEFAULT_THREAD_MODEL;
  const files = options.request.files;
  if (files?.length) requireCurrent();
  const attachments = files?.length ? await uploadComposerFiles(files) : [];
  requireCurrent();
  const request = attachments.length && !options.request.text.trim()
    ? { ...options.request, text: ATTACHMENT_ONLY_PROMPT } : options.request;
  let thread = options.thread;

  if (!thread) {
    const title = request.text.trim().slice(0, 48) || "New Thread";
    thread = await deps.createThread({ title, provider, model });
    requireCurrent();
    request.onThreadCreated?.(thread.id);
    options.onThreadUpdated?.(thread, "created");
  }

  const { automatic, selected, effort, saved } = await resolveThreadRoute(
    thread, request, deps.providerDefaults, options.model, options.effort);
  requireCurrent();
  // The harness has no Clarify, delegation or parent request ID for steering.
  const { onRequestId } = request;
  if (automatic || effort || saved || attachments.length || request.clarify || request.delegate.mode !== "off" || onRequestId) {
    const pinnedProvider = automatic ? undefined : thread.provider;
    const webPrompt: typeof sendDaemonWebPrompt = (body) => {
      // Recorded admission hashes the draft asynchronously before calling the transport.
      requireCurrent();
      return (deps.webPrompt ?? sendDaemonWebPrompt)(pinnedProvider ? { ...body, provider: pinnedProvider } : body);
    };
    const result = await sendRecordedTurn(thread, request, { ...deps, webPrompt, requireCurrent }, attachments, selected, effort);
    // Send an empty delta on a missing page. The cached thread is not a fresh append.
    const update = result.refreshNeeded ? { ...thread, messages: [], [historyRefreshNeeded]: true } : result.thread;
    options.onThreadUpdated?.(update, "updated");
    return { accepted: true, ...result };
  }

  const afterUser = await deps.appendMessage(thread.id, {
    role: "user",
    content: options.request.text,
  }, thread);
  thread = afterUser.thread;
  options.onThreadUpdated?.(thread, "updated");

  requireCurrent();
  const reply = await deps.harnessPrompt({
    target: thread.provider || provider,
    model: selected || model,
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
  }, thread);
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
