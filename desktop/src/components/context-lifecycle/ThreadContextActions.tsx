import { useState } from "react";
import type { ThreadContextAction } from "../../generated/v1-lifecycle";
import { changeThreadContext, formatLifecycleError } from "./lifecycleClient";
import "./threadContextActions.css";

type Props = { threadId: string; disabled?: boolean };

export function ThreadContextActions({ threadId, disabled }: Props) {
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const blocked = disabled || busy;
  async function change(action: ThreadContextAction) {
    if (blocked) return;
    setConfirm(false);
    setBusy(true);
    setNotice("Clearing context…");
    try {
      await changeThreadContext(threadId, action);
      const clean = action === "clear_context";
      setNotice(threadId.startsWith("t3:")
        ? clean ? "Fresh turn started." : "Fresh turn started with handoff."
        : clean ? "Context cleared." : "Context cleared and handoff restored.");
    } catch (err) {
      setNotice(formatLifecycleError(err));
    } finally {
      setBusy(false);
    }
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
      {notice && <span role="status">{notice}</span>}
    </div>
  );
}
