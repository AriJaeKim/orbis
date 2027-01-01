import { useCallback, useEffect, useRef, useState, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import type { ThreadChange } from "./daemonApi";
import type { ThreadSummaryView } from "./threadsWorkspaceModel";
import "./threadActions.css";

export const LONG_PRESS_MS = 450;
export const LONG_PRESS_MOVE_THRESHOLD_PX = 10;
const THREAD_TITLE_MAX_BYTES = 256;
const COPY_TOAST_MS = 1800;

interface ThreadActionScopeProps {
  children: ReactNode;
  threads: readonly ThreadSummaryView[];
  onChangeThread: (id: string, change: ThreadChange) => Promise<void>;
}

interface PendingPress {
  pointer: number;
  x: number;
  y: number;
  timer: number;
}

function threadRow(target: EventTarget | null): HTMLButtonElement | null {
  return target instanceof Element ? target.closest("button.threads-item[data-thread-id]") : null;
}

export function ThreadActionScope({ children, threads, onChangeThread }: ThreadActionScopeProps) {
  const [target, setTarget] = useState<string | null>(null);
  const [step, setStep] = useState<"actions" | "rename" | "delete">("actions");
  const [title, setTitle] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const restoreFocus = useRef<HTMLButtonElement | null>(null);
  const pending = useRef<PendingPress | null>(null);
  const suppressClick = useRef<string | null>(null);
  const thread = threads.find((item) => item.id === target);
  const hasThread = Boolean(thread);

  // Focus on entering Rename and when a rejected save re-enables the input.
  const focusTitle = useCallback((input: HTMLInputElement | null) => {
    if (!busy) input?.focus();
  }, [busy]);

  function cancelPress(pointer?: number) {
    if (pending.current && (pointer === undefined || pointer === pending.current.pointer)) {
      window.clearTimeout(pending.current.timer);
      pending.current = null;
    }
  }

  // eslint-disable-next-line no-restricted-syntax -- window listeners that cancel a long press.
  useEffect(() => {
    const end = (event: PointerEvent) => cancelPress(event.pointerId);
    const move = (event: PointerEvent) => {
      const press = pending.current;
      if (press?.pointer === event.pointerId
        && Math.hypot(event.clientX - press.x, event.clientY - press.y) > LONG_PRESS_MOVE_THRESHOLD_PX) {
        cancelPress(event.pointerId);
      }
    };
    const scroll = () => cancelPress();
    window.addEventListener("pointermove", move, true);
    window.addEventListener("pointerup", end, true);
    window.addEventListener("pointercancel", end, true);
    window.addEventListener("scroll", scroll, true);
    window.addEventListener("blur", scroll);
    return () => {
      cancelPress();
      window.removeEventListener("pointermove", move, true);
      window.removeEventListener("pointerup", end, true);
      window.removeEventListener("pointercancel", end, true);
      window.removeEventListener("scroll", scroll, true);
      window.removeEventListener("blur", scroll);
    };
  }, []);

  // eslint-disable-next-line no-restricted-syntax -- open the native dialog, guard shortcuts and restore focus on close.
  useEffect(() => {
    const sheet = dialog.current;
    if (!hasThread || !sheet) return;
    sheet.showModal();
    // A disabled or removed control can send keys to the body. Keep native Escape cancellation.
    const guardShortcuts = (event: KeyboardEvent) => {
      if (!sheet.open) return;
      if (event.key === "Escape") event.stopPropagation();
      if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "k") {
        event.stopPropagation();
        event.preventDefault();
      }
    };
    window.addEventListener("keydown", guardShortcuts, true);
    return () => {
      window.removeEventListener("keydown", guardShortcuts, true);
      sheet.close();
      if (restoreFocus.current?.isConnected) restoreFocus.current.focus();
    };
  }, [hasThread]);

  // eslint-disable-next-line no-restricted-syntax -- copy-feedback timer, cleared on cleanup.
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), COPY_TOAST_MS);
    return () => window.clearTimeout(timer);
  }, [copied]);

  function open(row: HTMLButtonElement) {
    const id = row.dataset.threadId;
    if (!id || !row.isConnected) return;
    cancelPress();
    restoreFocus.current = row;
    suppressClick.current = id;
    setTarget(id);
    setStep("actions");
    setError("");
    setCopied(false);
  }

  function start(event: ReactPointerEvent) {
    if (event.isPrimary === false) {
      cancelPress();
      return;
    }
    const row = threadRow(event.target);
    suppressClick.current = null;
    cancelPress();
    if (!row || event.button !== 0 || !["touch", "pen"].includes(event.pointerType)) return;
    pending.current = {
      pointer: event.pointerId,
      x: event.clientX,
      y: event.clientY,
      timer: window.setTimeout(() => open(row), LONG_PRESS_MS),
    };
  }

  async function run(change: ThreadChange) {
    if (!thread || busy) return;
    setBusy(true);
    setError("");
    try {
      await onChangeThread(thread.id, change);
      setTarget(null);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "Unable to update this thread.");
    } finally {
      setBusy(false);
    }
  }

  async function copy() {
    if (!thread || busy) return;
    setBusy(true);
    setError("");
    try {
      await navigator.clipboard.writeText(thread.id);
      setCopied(true);
      setTarget(null);
    } catch {
      setError("Could not copy the thread ID.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      onPointerDown={start}
      onContextMenu={(event) => {
        const row = threadRow(event.target);
        if (!row) return;
        event.preventDefault();
        const source = (event.nativeEvent as PointerEvent).pointerType;
        if (event.button === 2 && source !== "touch" && source !== "pen") open(row);
      }}
      onKeyDown={(event) => {
        if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
        const row = threadRow(event.target);
        if (!row) return;
        event.preventDefault();
        open(row);
      }}
      onClickCapture={(event) => {
        const row = threadRow(event.target);
        if (row && row.dataset.threadId === suppressClick.current) {
          suppressClick.current = null;
          if (event.detail === 0) return;
          event.stopPropagation();
          event.preventDefault();
        }
      }}
    >
      {children}
      {thread && (
        <dialog
          ref={dialog}
          className="thread-actions-dialog"
          aria-label="Thread actions"
          onClose={(event) => {
            if (!event.currentTarget.open) setTarget(null);
          }}
          onCancel={(event) => {
            event.preventDefault();
            if (!busy) setTarget(null);
          }}
          onClick={(event) => {
            if (event.target === event.currentTarget && !busy) setTarget(null);
          }}
        >
          <div className="thread-actions-sheet">
            <h3>{thread.title}</h3>
            {step === "actions" && (
              <div className="thread-action-buttons">
                {thread.persisted && <>
                  <button autoFocus disabled={busy} onClick={() => { setTitle(thread.title); setStep("rename"); }}>Rename</button>
                  <button disabled={busy} onClick={() => void run({ type: "update", patch: { pinned: !thread.pinned } })}>{thread.pinned ? "Unpin" : "Pin"}</button>
                  <button disabled={busy} onClick={() => void run({ type: "update", patch: { starred: !thread.starred } })}>{thread.starred ? "Unstar" : "Star"}</button>
                  <button disabled={busy} onClick={() => void run({ type: "update", patch: { archived: !thread.archived } })}>{thread.archived ? "Unarchive" : "Archive"}</button>
                </>}
                <button disabled={busy} onClick={() => void copy()}>Copy Thread ID</button>
                {thread.persisted && <button disabled={busy} className="thread-action-delete" onClick={() => setStep("delete")}>Delete</button>}
                <button disabled={busy} onClick={() => setTarget(null)}>Close</button>
              </div>
            )}
            {step === "rename" && (
              <form className="thread-action-buttons" onSubmit={(event) => {
                event.preventDefault();
                const trimmed = title.trim();
                if (!trimmed || new TextEncoder().encode(trimmed).length > THREAD_TITLE_MAX_BYTES) {
                  setError(`Enter a title of up to ${THREAD_TITLE_MAX_BYTES} bytes.`);
                  return;
                }
                void run({ type: "update", patch: { title: trimmed } });
              }}>
                <label>Thread title<input ref={focusTitle} value={title} disabled={busy} onChange={(event) => setTitle(event.target.value)} /></label>
                <button type="submit" disabled={busy}>Save</button>
                <button type="button" disabled={busy} onClick={() => { setError(""); setStep("actions"); }}>Cancel</button>
              </form>
            )}
            {step === "delete" && (
              <div className="thread-action-buttons">
                <p>Permanently delete this thread and its messages?</p>
                <button autoFocus disabled={busy} onClick={() => { setError(""); setStep("actions"); }}>Cancel</button>
                <button disabled={busy} className="thread-action-delete" onClick={() => void run({ type: "delete" })}>Delete permanently</button>
              </div>
            )}
            {error && <p role="alert">{error}</p>}
          </div>
        </dialog>
      )}
      {copied && <div className="thread-action-toast" role="status">Thread ID copied</div>}
    </div>
  );
}
