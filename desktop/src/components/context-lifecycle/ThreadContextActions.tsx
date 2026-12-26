import { useState, useSyncExternalStore } from "react";
import type { ThreadContextAction } from "../../generated/v1-lifecycle";
import { changeThreadContext, formatLifecycleError } from "./lifecycleClient";
import "./threadContextActions.css";

type Props = { threadId: string; disabled?: boolean; onSuccess?: () => void };

// A request outlives a transcript selection. Only mounted views of the same
// canonical thread receive its result, even if the original view was closed.
const pending = new Set<string>();
const listeners = new Set<(key: string, notice?: string, ok?: boolean) => void>();

export function ThreadContextActions({ threadId, disabled, onSuccess }: Props) {
  const key = threadId.replace(/^orbis:/, "");
  const [confirm, setConfirm] = useState(false);
  const [notice, setNotice] = useState("");
  const busy = useSyncExternalStore(update => {
    const listener = (target: string, message?: string, ok?: boolean) => {
      if (target !== key) return;
      setConfirm(false);
      setNotice(message ?? "Clearing context…");
      update();
      if (ok) onSuccess?.();
    };
    listeners.add(listener);
    return () => listeners.delete(listener);
  }, () => pending.has(key), () => false);
  const blocked = disabled || busy;
  async function change(action: ThreadContextAction) {
    if (blocked || pending.has(key)) return;
    pending.add(key);
    listeners.forEach(notify => notify(key));
    let message: string;
    let success = false;
    try {
      await changeThreadContext(threadId, action);
      const clean = action === "clear_context";
      message = threadId.startsWith("t3:")
        ? clean ? "Fresh turn started." : "Fresh turn started with handoff."
        : clean ? "Context cleared." : "Context cleared and handoff restored.";
      success = true;
    } catch (err) {
      message = formatLifecycleError(err);
    } finally {
      pending.delete(key);
    }
    listeners.forEach(notify => notify(key, message, success));
  }
  return (
    <div className="thread-context-actions" role="group" aria-label="Thread context" aria-busy={busy}>
      {confirm ? <>
        <span>Clear without a handoff? The transcript will stay visible.</span>
        <button type="button" onClick={() => setConfirm(false)}>Cancel</button>
        <button type="button" disabled={blocked} onClick={() => void change("clear_context")}>Confirm clear</button>
      </> : <>
        <button type="button" disabled={blocked} title="Save the latest reply as a handoff and start a fresh context"
          onClick={() => void change("clear_and_restore")}>Clear &amp; Restore</button>
        <button type="button" disabled={blocked} onClick={() => { setNotice(""); setConfirm(true); }}>Clear Context</button>
      </>}
      {(busy || notice) && <span role="status">{busy ? "Clearing context…" : notice}</span>}
    </div>
  );
}
