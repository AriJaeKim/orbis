import { useChatLayoutEffect } from "./useChatLayoutEffect";
import { useId, useMemo, useReducer, useRef, useState } from "react";
import { useFollowUps } from "./useFollowUps";
import { reconcileWorkbenchMessages, type EarlyEcho } from "./reconcileWorkbenchMessages";
import { isOrchestratorLockedAutomatic, type UiComplexityMode } from "../../releaseUx";
import type { SendMode } from "../../midTurn";
import type { LiveChatComposerViewProps } from "./LiveChatComposerPanel";
import {
  clearThreadWithHandoff,
  createInitialLiveChatState,
  liveChatReducer,
  type ThreadApiOptions,
} from "./liveChatState";
import {
  ChatSubmissionRejectedError,
  type ChatRunScope,
  ChatSendRequest,
  type ClearHandoffResponse,
  type LiveChatState,
  type ToolDecisionHandler,
} from "./types";

export interface LiveChatComposerPanelProps {
  threadId: string;
  /** The selected daemon thread owns routing and records idempotent turns. */
  recordedThread?: boolean;
  recordedMessages?: LiveChatState["messages"];
  initialState?: Partial<Omit<LiveChatState, "threadId">>;
  apiOptions?: ThreadApiOptions;
  /** Deliver scoped events until the run ends. Resolve at EOF and release the subscription on abort. */
  onSend?: (request: ChatSendRequest) => Promise<void>;
  onCancelRun?: (runId: string) => Promise<void> | void;
  onApproveTool?: ToolDecisionHandler;
  onRejectTool?: ToolDecisionHandler;
  onClearWithHandoff?: (threadId: string) => Promise<ClearHandoffResponse>;
  onCompactNow?: () => Promise<{ usedTokens: number | null; notice?: string } | void> | void;
  /** Active UI mode: Default/Creative/Vibe locks Orchestrator routing to Automatic. */
  experienceMode?: UiComplexityMode;
}

interface ActiveRun {
  scope: ChatRunScope;
  clientRequestId?: string;
  userMessageId: string;
  controller: AbortController;
  decisions: Map<string, "pending" | "acknowledged">;
  completed: boolean;
  cancelling: boolean;
  uploading: boolean;
  settled: Promise<void>;
  resolveSettled: () => void;
}

export function useLiveChatComposer({
  threadId,
  recordedThread,
  initialState,
  recordedMessages,
  apiOptions,
  onSend,
  onCancelRun,
  onApproveTool,
  onRejectTool,
  onClearWithHandoff,
  onCompactNow,
  experienceMode,
}: LiveChatComposerPanelProps, background = false, writable = !!onSend): LiveChatComposerViewProps {
  const lockedAuto = experienceMode !== undefined && isOrchestratorLockedAutomatic(experienceMode);
  const [state, dispatch] = useReducer(
    liveChatReducer,
    threadId,
    (id) => createInitialLiveChatState(id, initialState),
  );
  const [pendingToolIds, setPendingToolIds] = useState<ReadonlySet<string>>(() => new Set());
  const [cancellingRun, setCancellingRun] = useState(false);
  const id = useId();
  const seq = useRef(1);
  const activeRun = useRef<ActiveRun | null>(null);
  const clearing = useRef(false);
  const cancelling = useRef(false);
  const mounted = useRef(true);

  // Invalidate uploads before a detached panel can dispatch a recorded turn.
  useChatLayoutEffect(() => {
    const run = activeRun.current;
    if (recordedThread && run?.uploading && (!writable || background)) run.controller.abort();
  }, [recordedThread, writable, background]);

  const lastRecorded = recordedMessages?.[recordedMessages.length - 1];
  const followUps = useFollowUps(state, dispatch, writable && !cancellingRun, lastRecorded?.id,
    recordedThread && lastRecorded?.role === "assistant" && lastRecorded.streaming ? lastRecorded.id : undefined);
  // Consume a render's draft at most once, even before React flushes the send.
  const submitted = useRef<LiveChatState | null>(null);

  useChatLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      const run = activeRun.current;
      activeRun.current = null;
      run?.controller.abort();
    };
  }, []);

  function closeRun(run: ActiveRun) {
    // Only a completed parent may release its dependent messages automatically.
    if (!run.completed) followUps.hold(run.userMessageId);
    activeRun.current = null;
    run.controller.abort();
    setPendingToolIds(new Set());
  }

  function handleSend(files?: readonly File[], mode?: SendMode) {
    const prompt = state.draft.trim();
    if (!onSend || submitted.current === state || clearing.current || cancelling.current) return;
    if (!prompt && state.attachments.length === 0) return;

    const previous = state.retryOf ? state.messages.find(msg => msg.id === state.retryOf) : undefined;
    // A changed prompt or even a same-name replacement file is a new submission.
    const unchanged = previous?.text === prompt && (previous.attachments?.length ?? 0) === state.attachments.length
      && state.attachments.every((att, i) => previous.attachments?.[i] === att);
    const retry = recordedThread && unchanged && previous?.clientRequestId ? previous : undefined;
    const clientRequestId = recordedThread ? retry?.clientRequestId ?? crypto.randomUUID() : undefined;
    const runId = `run-${id}-${seq.current++}`;
    const scope = { threadId, runId, messageId: `msg-asst-${runId}` };
    const userMessageId = retry?.id ?? `msg-user-${runId}`;
    const waiting = !!activeRun.current || followUps.busy;
    const createdAt = retry?.createdAt ?? new Date().toISOString();
    const afterRecordedId = retry ? retry.afterRecordedId : lastRecorded?.id;
    const send = onSend;
    if (waiting && !followUps.enqueue({
      userMessageId, requestId: clientRequestId, prompt, hasAttachments: !!state.attachments.length,
      start(lastId) {
        dispatch({ type: "START_WAITING", runId, userMessageId, assistantMessageId: scope.messageId,
          createdAt: retry ? createdAt : new Date().toISOString(), afterRecordedId: retry ? afterRecordedId : lastId ?? afterRecordedId });
        void start();
      },
    }, !previous && !activeRun.current?.uploading ? activeRun.current?.clientRequestId : undefined, mode)) return;
    submitted.current = state;
    dispatch({
      type: "SEND_PROMPT", waiting, restoringParent: followUps.restoringParent, clientRequestId, runId, userMessageId,
      assistantMessageId: scope.messageId, createdAt, afterRecordedId,
    });
    if (!waiting) void start();

    async function start() {
      let resolveSettled!: () => void;
      const settled = new Promise<void>((resolve) => {
        resolveSettled = resolve;
      });
      const run: ActiveRun = {
        scope,
        clientRequestId,
        userMessageId,
        controller: new AbortController(),
        decisions: new Map(),
        completed: false,
        cancelling: false,
        uploading: !!files?.length,
        settled,
        resolveSettled,
      };
      activeRun.current = run;
      let accepted = false;
      function markAccepted(uploadIds?: string[]) {
        if (accepted) return;
        accepted = true;
        dispatch({ type: "SUBMISSION_ACCEPTED", userMessageId, uploadIds, endedAtMs: Date.now() });
      }

      function finish(error?: string, notice?: string) {
        if (activeRun.current !== run) return;
        if (run.cancelling && recordedThread && !accepted) {
          failSubmission("unknown", "Stopped waiting. Check the thread before retrying.");
          return;
        }
        if (run.cancelling) {
          closeRun(run);
          dispatch({ type: "CANCEL_RUN" });
          return;
        }
        if (error === undefined) {
          if (!accepted) {
            // Stream ended with no acknowledgement either way: delivery unknown, never retransmit.
            failSubmission("unknown", "Delivery unconfirmed: the host never acknowledged this message.");
            return;
          }
          run.completed = true;
          closeRun(run);
          dispatch({ type: "COMPLETE_STREAM", messageId: scope.messageId, notice });
        } else if (accepted) {
          closeRun(run);
          dispatch({ type: "STREAM_INTERRUPTED", assistantMessageId: scope.messageId, reason: error });
        } else {
          failSubmission("unknown", error);
        }
      }

      function failSubmission(outcome: "rejected" | "unknown", reason: string) {
        if (activeRun.current === run) closeRun(run);
        dispatch({ type: "SUBMISSION_FAILED", userMessageId, assistantMessageId: scope.messageId, outcome, reason, endedAtMs: Date.now() });
      }

      function reject(reason: string) {
        if (activeRun.current !== run) return;
        if (run.cancelling && !recordedThread) {
          closeRun(run);
          dispatch({ type: "CANCEL_RUN" });
          return;
        }
        failSubmission("rejected", reason);
      }

      try {
        await send({
          ...scope,
          prompt,
          ...(recordedThread ? { clientRequestId, files } : {}),
          attachments: [...state.attachments],
          config: lockedAuto
            ? { ...state.config, family: "auto", model: "auto", autoDelegate: "auto" }
            : { ...state.config },
          signal: run.controller.signal,
          onStreamEvent(event) {
            if (activeRun.current !== run || event.threadId !== threadId ||
                event.runId !== runId || event.messageId !== scope.messageId) return;
            switch (event.type) {
              case "uploaded":
                run.uploading = false;
                dispatch({ type: "SUBMISSION_UPLOADED", userMessageId, uploadIds: event.uploadIds });
                break;
              case "accepted":
                markAccepted(event.uploadIds);
                break;
              case "rejected":
                if (!accepted) reject(event.reason || "The host rejected this message.");
                break;
              case "chunk":
                markAccepted();
                dispatch({ type: "APPEND_STREAM_CHUNK", messageId: scope.messageId, chunk: event.chunk });
                break;
              case "tool_call":
                markAccepted();
                if (event.card.status === "approved" || event.card.status === "rejected") return;
                if (event.card.status === "pending_approval" && run.decisions.get(event.card.id) === "acknowledged") return;
                dispatch({ type: "UPSERT_TOOL_CALL", messageId: scope.messageId, card: event.card });
                break;
              case "complete":
                markAccepted();
                finish(undefined, event.notice);
                break;
              case "error":
                finish(event.error || "Live stream failed.");
                break;
            }
          },
        });
        finish();
      } catch (err) {
        if (!accepted && err instanceof ChatSubmissionRejectedError) reject(err.message);
        else finish(err instanceof Error ? err.message : "Live stream failed.");
      } finally {
        run.resolveSettled();
      }
    }
  }

  async function handleCancel() {
    const run = activeRun.current;
    const runId = run?.scope.runId ?? state.streamingRunId;
    if (!runId || cancelling.current) return;

    if (!onCancelRun) {
      if (!run) {
        dispatch({ type: "SET_ERROR", error: "Host cancel handler is unavailable for this active run." });
        return;
      }
      cancelling.current = true;
      setCancellingRun(true);
      run.cancelling = true;
      dispatch({ type: "SET_ERROR", error: null });
      run.controller.abort();
      try {
        await run.settled;
      } finally {
        cancelling.current = false;
        if (mounted.current) setCancellingRun(false);
      }
      return;
    }

    cancelling.current = true;
    setCancellingRun(true);
    dispatch({ type: "SET_ERROR", error: null });
    try {
      await onCancelRun(runId);
      if (!mounted.current) return;
      if (run && activeRun.current === run) {
        closeRun(run);
      }
      dispatch({ type: "CANCEL_RUN" });
    } catch (err) {
      if (!mounted.current) return;
      dispatch({ type: "SET_ERROR", error: err instanceof Error ? err.message : "Failed to cancel run." });
    } finally {
      cancelling.current = false;
      if (mounted.current) setCancellingRun(false);
    }
  }

  async function handleToolDecision(
    messageId: string,
    toolCallId: string,
    decision: "approved" | "rejected",
    authorize: ToolDecisionHandler,
  ) {
    const run = activeRun.current;
    if (!run || cancelling.current || run.scope.messageId !== messageId || run.decisions.has(toolCallId)) return;
    const card = state.messages.find((message) => message.id === messageId)
      ?.toolCalls?.find((toolCall) => toolCall.id === toolCallId);
    if (card?.status !== "pending_approval") return;

    run.decisions.set(toolCallId, "pending");
    setPendingToolIds((pending) => new Set([...pending, toolCallId]));
    dispatch({ type: "SET_ERROR", error: null });
    try {
      const ack = await authorize({ threadId, runId: run.scope.runId, toolCallId });
      if (activeRun.current !== run && !run.completed) return;
      if (ack?.acknowledged !== true) throw new Error("The host did not acknowledge the tool decision.");
      run.decisions.set(toolCallId, "acknowledged");
      dispatch({ type: "DECIDE_TOOL_APPROVAL", messageId, cardId: toolCallId, decision, decidedAt: new Date().toISOString() });
    } catch (err) {
      if (activeRun.current !== run && (!run.completed || activeRun.current || clearing.current)) return;
      run.decisions.delete(toolCallId);
      dispatch({ type: "SET_ERROR", error: err instanceof Error ? err.message : "Host rejected the tool decision." });
    } finally {
      if (activeRun.current === run) {
        setPendingToolIds((pending) => {
          const remaining = new Set(pending);
          remaining.delete(toolCallId);
          return remaining;
        });
      }
    }
  }

  const clearThread = onClearWithHandoff ?? (apiOptions?.fetchImpl
    ? (id: string) => clearThreadWithHandoff(id, apiOptions)
    : undefined);

  async function handleClearWithHandoff() {
    if (!clearThread || activeRun.current || followUps.busy ||
        cancelling.current || state.context.compacting || state.context.clearing || clearing.current) return;
    clearing.current = true;
    dispatch({ type: "CLEAR_HANDOFF_START" });
    try {
      const result = await clearThread(threadId);
      dispatch({
        type: "CLEAR_HANDOFF_DONE",
        handoffSummary: result.handoffSummary,
        usedTokens: result.usedTokens ?? null,
        createdAt: new Date().toISOString(),
        messageId: `handoff-${id}-${seq.current++}`,
      });
    } catch (err) {
      dispatch({ type: "CLEAR_HANDOFF_FAILED", error: err instanceof Error ? err.message : "Failed to clear thread with handoff." });
    } finally {
      clearing.current = false;
    }
  }

  async function handleCompact() {
    dispatch({ type: "COMPACT_START" });
    try {
      const res = await onCompactNow?.();
      dispatch({
        type: "COMPACT_DONE",
        usedTokens: res && "usedTokens" in res ? res.usedTokens : state.context.usedTokens,
        notice: res && "notice" in res ? res.notice : undefined,
      });
    } catch (err) {
      dispatch({ type: "COMPACT_FAILED", error: err instanceof Error ? err.message : "Failed to compact context." });
    }
  }

  // The reducer owns only local turns. A page can arrive before, during or after a send.
  const [links, setLinks] = useState<ReadonlyMap<string, string>>(() => new Map());
  const [earlyEcho, setEarlyEcho] = useState<EarlyEcho>();
  const transcript = useMemo(() => recordedMessages
    ? reconcileWorkbenchMessages(recordedMessages, state.messages, links, earlyEcho)
    : undefined, [recordedMessages, state.messages, links, earlyEcho]);
  if (transcript && transcript.links !== links) setLinks(transcript.links);
  if (transcript && transcript.earlyEcho !== earlyEcho) setEarlyEcho(transcript.earlyEcho);
  if (transcript?.retired.size) dispatch({ type: "RETIRE_RECORDED_MESSAGES", ids: transcript.retired });
  return {
    state: transcript ? { ...state, messages: transcript.messages } : state,
    recordedThread,
    dispatch,
    experienceMode,
    pendingToolIds,
    cancellingRun,
    onSend: onSend && handleSend,
    onCancelRun: handleCancel,
    onApproveTool: activeRun.current && !cancellingRun && onApproveTool
      ? (messageId, cardId) => handleToolDecision(messageId, cardId, "approved", onApproveTool)
      : undefined,
    onRejectTool: activeRun.current && !cancellingRun && onRejectTool
      ? (messageId, cardId) => handleToolDecision(messageId, cardId, "rejected", onRejectTool)
      : undefined,
    onClearWithHandoff: clearThread && handleClearWithHandoff,
    onCompactNow: recordedThread && !onCompactNow ? undefined : handleCompact,
    onRestoreSubmission: (messageId) => dispatch({ type: "RESTORE_SUBMISSION", messageId }),
    onResumeFollowUps: followUps.resume,
    onToggleVoice: () => {
      if (state.voice.status === "unavailable") return;
      dispatch({
        type: "SET_VOICE_STATE",
        voice: { ...state.voice, status: state.voice.status === "listening" ? "ready" : "listening" },
      });
    },
  };
}
