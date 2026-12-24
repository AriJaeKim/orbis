import { useChatLayoutEffect } from "./useChatLayoutEffect";
import { useRef, useState } from "react";
import { shouldSteer, steerThread, SteerError, type SendMode } from "../../midTurn";
import type { LiveChatAction } from "./liveChatState";
import type { LiveChatState } from "./types";

interface FollowUp {
  userMessageId: string;
  requestId?: string;
  prompt: string;
  hasAttachments: boolean;
  start: (afterRecordedId?: string) => void;
  target?: { runId: string; clientRequestId: string };
  steering?: boolean;
}

const MAX_WAITING = 16;

/** One FIFO per mounted thread, except that an explicit Steer goes ahead of messages
 * waiting for the next turn. A steer stays at the head until its outcome is known,
 * even when the parent turn finishes before the acknowledgement. */
export function useFollowUps(
  state: LiveChatState, dispatch: (action: LiveChatAction) => void,
  writable: boolean, lastRecordedId?: string, streamingReplyId?: string,
) {
  const waiting = useRef<FollowUp[]>([]);
  const [heldBy, setHeldBy] = useState<string>();
  const restoringParent = !!heldBy && state.retryOf === heldBy;
  const activeId = state.streamingRunId ?? streamingReplyId;

  function hold(userMessageId: string) {
    if (waiting.current.length) setHeldBy(userMessageId);
  }

  function settle(item: FollowUp) {
    waiting.current = waiting.current.filter(other => other !== item);
  }

  async function steer(item: FollowUp, requestId: string, expectedRequestId: string) {
    const { userMessageId } = item;
    item.steering = true;
    dispatch({ type: "STEER_STATUS", userMessageId, delivery: "steering" });
    try {
      const receipt = await steerThread(state.threadId, item.prompt, requestId, expectedRequestId);
      settle(item);
      if (!waiting.current.length) setHeldBy(undefined);
      dispatch({ type: "STEER_STATUS", userMessageId, delivery: receipt.status });
    } catch (error) {
      if (error instanceof SteerError && (error.code === "idle" || error.code === "mismatch")) {
        // Neither outcome admitted this steer. Wait out any other active turn.
        item.steering = false;
        item.target = undefined;
        dispatch({ type: "STEER_STATUS", userMessageId, delivery: "waiting" });
        return;
      }
      settle(item);
      if (waiting.current.length) setHeldBy(previous => previous ?? userMessageId);
      else setHeldBy(undefined);
      const refused = error instanceof SteerError && !error.deliveryUnknown;
      dispatch({ type: "STEER_STATUS", userMessageId, delivery: refused ? "rejected" : "unknown",
        reason: refused ? error.message : "Steer delivery unconfirmed. Check the thread before sending again." });
    }
  }

  // Only the head may dispatch. A later short message cannot overtake a file,
  // or be redirected into a different run while waiting for a receipt.
  useChatLayoutEffect(() => {
    const head = waiting.current[0];
    if (!writable || heldBy || !head || head.steering) return;
    if (!activeId) {
      waiting.current.shift();
      head.start(lastRecordedId);
    } else if (head.target && head.target.runId === state.streamingRunId && head.requestId) {
      void steer(head, head.requestId, head.target.clientRequestId);
    }
  });

  function enqueue(item: FollowUp, parentRequestId?: string, mode?: SendMode) {
    // A user-restored parent must finish before the messages it blocked.
    if (restoringParent) {
      if (waiting.current[0]?.steering) {
        dispatch({ type: "SET_ERROR", error: "Wait for the pending follow-up receipt before retrying." });
        return false;
      }
      waiting.current.unshift(item);
      setHeldBy(undefined);
      return true;
    }
    if (waiting.current.length >= MAX_WAITING) {
      dispatch({ type: "SET_ERROR", error: "Follow-up queue full. Your draft is still here." });
      return false;
    }
    if (!heldBy && state.streamingRunId && parentRequestId && item.requestId && !item.hasAttachments
      && mode !== "queue" && (mode === "steer" || shouldSteer(item.prompt, false))) {
      item.target = { runId: state.streamingRunId, clientRequestId: parentRequestId };
    }
    // Explicit Steer means now, not after messages held for the next turn. Earlier
    // steers of this turn keep their place, and so does one awaiting its receipt.
    const runId = mode === "steer" ? item.target?.runId : undefined;
    const next = runId ? waiting.current.findIndex(other => !other.steering && other.target?.runId !== runId) : -1;
    waiting.current.splice(next < 0 ? waiting.current.length : next, 0, item);
    return true;
  }
  return {
    enqueue, hold, restoringParent, busy: !!activeId || waiting.current.length > 0,
    resume: heldBy && writable ? () => setHeldBy(undefined) : undefined,
  };
}
