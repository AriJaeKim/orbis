import { useMemo, useReducer, useRef, useState } from "react";
import { useChatLayoutEffect } from "../live-chat/useChatLayoutEffect";
import { ATTACHMENT_ONLY_PROMPT, validateComposerFiles } from "../../composerUploads";
import { shouldSteer, steerThread, SteerError, type SendMode } from "../../midTurn";
import { canSend, loadDraft, saveDraft, type PromptRequest, type SendPromptHandler } from "./orchestratorPageModel";

const MAX_WAITING = 16;
type Target = string | null;
type Turn = { requestId?: string; interrupted?: boolean; recorded?: boolean };
type Pending = {
  request: PromptRequest;
  draft: string;
  handler: SendPromptHandler;
  awaitingTarget: boolean;
  turn?: Turn;
  steerId?: string;
  steering?: boolean;
  uncertain?: boolean;
  restored?: boolean;
  failure?: string;
};
interface Composer {
  id: Target;
  text: string;
  files: readonly File[];
  running?: Turn;
  paused?: boolean;
  waiting: Pending[];
  error?: string;
  notice?: string;
}

// Keep legacy storage for the unbound composer only. A remount must never load
// another thread's text. Files and the queue stay in memory.
function storage(id: Target) {
  if (!id) return undefined;
  return {
    getItem: (key: string) => sessionStorage.getItem(key + "." + id),
    setItem: (key: string, text: string) => sessionStorage.setItem(key + "." + id, text),
    removeItem: (key: string) => sessionStorage.removeItem(key + "." + id),
  };
}

export function usePromptQueue(target: Target, handler: SendPromptHandler | undefined, canCreate: boolean) {
  const [sessions] = useState(() => new Map<Target, Composer>());
  const [, refresh] = useReducer((n: number) => n + 1, 0);
  const current = useMemo<Composer>(() => sessions.get(target) ?? {
    id: target, text: loadDraft(storage(target)), files: [], waiting: [],
  }, [sessions, target]);

  // A workspace-wide "running" indicator cannot identify the owner of a turn.
  // Only the pending handler for this exact composer authorizes a steer.
  const writable = useRef<boolean | null>(null);
  useChatLayoutEffect(() => {
    if (current.id === target) sessions.set(target, current);
    writable.current = !!handler;
    if (!handler) {
      for (const session of sessions.values()) {
        if (session.running) session.running.interrupted = true;
        if (session.waiting.length) session.paused = true;
      }
    }
    return () => { writable.current = null; };
  }, [!!handler, sessions, current, target]);

  function edit(session: Composer, text: string, files: readonly File[]) {
    session.text = text;
    session.files = files;
    saveDraft(text, storage(session.id));
    refresh();
  }

  function changeFiles(files: readonly File[]) {
    try {
      validateComposerFiles(files);
      current.error = undefined;
      current.files = files;
    } catch (error) {
      current.error = error instanceof Error ? error.message : "Could not attach files.";
    }
    refresh();
  }

  function bind(session: Composer, id: string) {
    if (writable.current === null || !id || session.id || sessions.has(id)) return;
    sessions.delete(null);
    session.id = id;
    sessions.set(id, session);
    saveDraft("");
    saveDraft(session.text, storage(id));
    refresh();
  }

  function drain(session: Composer) {
    const head = session.waiting[0];
    if (!writable.current || session.paused || !head || head.steering || head.failure) return;
    // Only an explicit Steer (see submit) may overtake a file or a full turn. Nothing
    // overtakes an outstanding receipt.
    // Never retarget a correction when another turn reaches the front.
    if (session.running) {
      if (head.turn === session.running && session.running.requestId && !session.running.interrupted && session.id) {
        void steer(session, head, session.id, session.running.requestId);
      }
      return;
    }
    if (!session.id && head.awaitingTarget) {
      head.failure = "No thread ID returned. Check the destination before sending.";
      refresh();
      return;
    }
    session.waiting.shift();
    void run(session, head);
  }

  async function run(session: Composer, item: Pending) {
    const turn: Turn = {};
    session.running = turn;
    session.notice = undefined;
    refresh();
    const request: PromptRequest = {
      ...item.request,
      onRequestId(id) {
        if (!writable.current || turn.interrupted || session.running !== turn) {
          throw new Error("Disconnected before sending the prompt.");
        }
        turn.requestId = id;
        // Allow webPrompt to start before dispatching any waiting correction.
        queueMicrotask(() => drain(session));
      },
      onRecorded() {
        turn.recorded = true;
        // A slow history read must not allow a steer into a finished turn.
        turn.requestId = undefined;
        if (writable.current === null || session.running !== turn) return;
        session.notice ??= "Prompt accepted.";
        refresh();
      },
      ...(session.id ? { targetThreadId: session.id }
        : canCreate || item.request.files ? { onThreadCreated: (id: string) => bind(session, id) } : {}),
    };
    let failure: string | undefined;
    try {
      const result = await item.handler(request);
      if (!result.accepted) failure = result.error || "Prompt was not accepted; draft kept.";
    } catch {
      failure = "Send failed; draft kept.";
    }
    if (writable.current === null) return;
    session.running = undefined;
    if (failure && !turn.recorded) {
      // A failed POST may already have run. Never feed it back into drain.
      if (!session.text && !session.files.length && !session.waiting.length) {
        edit(session, item.draft, item.request.files ?? []);
        session.error = failure;
      } else {
        item.failure = failure;
        session.waiting.unshift(item);
      }
    } else {
      drain(session);
    }
    refresh();
  }

  async function steer(session: Composer, item: Pending, id: string, expectedRequestId: string) {
    if (!writable.current || session.paused || session.waiting[0] !== item || item.steering
      || item.turn !== session.running || session.running?.requestId !== expectedRequestId
      || session.running.interrupted) return;
    item.steering = true;
    item.failure = undefined;
    refresh();
    try {
      item.steerId ??= crypto.randomUUID();
      const receipt = await steerThread(id, item.request.text, item.steerId, expectedRequestId);
      session.waiting.splice(session.waiting.indexOf(item), 1);
      session.notice = receipt.status === "steered" ? "Steered the running turn." : "Queued for the agent.";
    } catch (error) {
      // A definite rejection cannot disprove delivery of an earlier ambiguous attempt.
      if (error instanceof SteerError && (error.code === "idle" || error.code === "mismatch")) {
        item.turn = undefined;
        item.steerId = undefined;
        if (item.uncertain) item.failure = "Turn ended. Check the thread for the original message before resending.";
      } else {
        item.uncertain ||= !(error instanceof SteerError) || error.deliveryUnknown;
        item.failure = error instanceof SteerError ? error.message : "Delivery unknown. Check the thread.";
      }
    }
    item.steering = false;
    if (!session.waiting.length) session.paused = false;
    drain(session);
    refresh();
  }

  function submit(controls: Pick<PromptRequest, "clarify" | "delegate" | "model" | "effort">, mode?: SendMode) {
    const { text, files, id } = current;
    if (!handler || !writable.current) return;
    if (typeof mode === "object") {
      if (id && (!current.running || current.running.recorded)) {
        void handler({ ...controls, text: "", targetThreadId: id, refreshReceipt: mode.refreshReceipt })
          .catch(() => { current.error = "Could not refresh history."; refresh(); });
      }
      return;
    }
    if (!canSend(text, false, false, files.length)) return;
    const replacing = current.waiting[0]?.restored;
    if (!replacing && current.waiting.length >= MAX_WAITING) {
      current.error = "Follow-up queue full. Draft kept.";
      refresh();
      return;
    }
    const item: Pending = {
      handler, draft: text,
      turn: !replacing && !files.length && mode !== "queue" && (mode === "steer" || shouldSteer(text, false))
        ? current.running : undefined,
      awaitingTarget: !id && !replacing && (!!current.running || current.waiting.length > 0),
      request: { ...controls, text: text.trim() || ATTACHMENT_ONLY_PROMPT, ...(files.length ? { files } : {}) },
    };
    current.error = current.notice = undefined;
    edit(current, "", []);
    if (replacing) current.waiting[0] = item;
    else {
      // Explicit Steer means now, not after messages held for the next turn. Earlier
      // steers of this turn, an open receipt and a failure needing a decision stay ahead.
      const next = mode === "steer" && item.turn
        ? current.waiting.findIndex(other => !other.steering && !other.failure && other.turn !== item.turn) : -1;
      current.waiting.splice(next < 0 ? current.waiting.length : next, 0, item);
    }
    drain(current);
  }

  const failed = current.waiting[0]?.failure ? current.waiting[0] : undefined;
  function removeFailure(restore: boolean) {
    if (!failed?.failure || !writable.current || current.waiting[0] !== failed) return;
    if (restore) {
      if (current.text || current.files.length) return;
      edit(current, failed.draft, failed.request.files ?? []);
      // Restoring a parent for editing must not release its dependents.
      if (current.waiting.length > 1) {
        failed.restored = true;
        return;
      }
    }
    current.waiting.shift();
    if (!current.waiting.length) current.paused = false;
    drain(current);
    refresh();
  }

  const queued = current.waiting.filter(item => !item.steering && !item.failure).length;
  const running = current.running;
  return {
    draft: current.text, files: current.files, sending: !!running && !running.recorded, error: current.error,
    onDraftChange: (text: string) => edit(current, text, current.files),
    onFilesChange: changeFiles, submit,
    resume: current.paused ? () => {
      if (!writable.current) return;
      current.paused = false;
      drain(current);
      refresh();
    } : undefined,
    notice: [current.notice, current.waiting.some(item => item.steering) && "Sending steer…",
      queued && `${queued} queued locally for this thread.`].filter(Boolean).join(" "),
    failure: failed && {
      text: failed.request.text, reason: failed.restored ? "Send the restored draft or dismiss it to continue." : failed.failure,
      restore: !failed.restored && !current.text && !current.files.length ? () => removeFailure(true) : undefined,
      dismiss: () => removeFailure(false),
      retry: !failed.restored && !current.paused && failed.steerId && current.id
        && failed.turn === running && running?.requestId && !running.interrupted
        ? () => void steer(current, failed, current.id!, running.requestId!) : undefined,
    },
  };
}
