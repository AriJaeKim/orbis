import { v1Route } from "./generated/v1-routes.js";

const CONTEXT_CHANGE_TIMEOUT_MS = 30_000;

// Runs independently of the settings panel, including on the docked chat page.
export function mountContextActions(host, actions, parseThreadKey, request) {
  const restore = host.document.getElementById("threadClearRestore");
  const clear = host.document.getElementById("threadClearContext");
  const status = host.document.getElementById("threadContextStatus");
  const pending = new Set();
  let selected;
  function current() {
    try {
      const {key, nativeId} = parseThreadKey(host.__fwActiveChatThreadId);
      return nativeId && /^(?:adhoc_|t3del_|subs-console$)/.test(nativeId) ? null : key;
    } catch { return null; }
  }
  function sync() {
    const key = current();
    if (key !== selected) status.textContent = "";
    selected = key;
    actions.hidden = !key;
    restore.disabled = clear.disabled = !key || pending.has(key);
    if (pending.has(key)) status.textContent = "Clearing context…";
  }
  async function change(action) {
    const key = current();
    if (!key || key !== selected || pending.has(key)) return;
    const clean = action === "clear_context";
    if (clean && !host.confirm("Clear this thread’s context without restoring a handoff? The transcript will stay visible.")) return;
    pending.add(key);
    sync();
    let notice, signal;
    try {
      signal = host.AbortSignal.timeout(CONTEXT_CHANGE_TIMEOUT_MS);
      const result = await request(v1Route("postThreadsIdContext", key), "POST", {action}, signal);
      const t3 = key.startsWith("t3:");
      if (result.schema_version !== 1 || result.thread_key !== key || result.action !== action ||
          (t3 && !(typeof result.run_id === "string" && result.run_id.trim())) ||
          (!clean && !/^[0-9a-f]{64}$/.test(result.bookmark_sha256))) {
        throw new Error("Context change unconfirmed. Check this thread before retrying.");
      }
      notice = t3 ? (clean ? "Fresh turn started." : "Fresh turn started with handoff.")
        : clean ? "Context cleared." : "Context cleared and handoff restored.";
    } catch (err) {
      const code = err.data?.error?.code;
      notice = signal?.aborted
        ? "Request timed out. The context may have changed. Check this thread before retrying."
        : ({
        thread_busy: "Thread is busy. Wait for the turn to finish.",
        thread_archived: "This thread is archived.",
        no_handoff_source: "No completed reply to restore.",
        context_already_empty: "Context is already empty.",
        t3_context_queued: "Fresh turn queued. Check T3 before retrying.",
        t3_context_unconfirmed: "Check T3 before retrying. The turn may have started.",
      })[code] || err.message || "Could not change context.";
    } finally {
      pending.delete(key);
      sync();
      if (selected === key) status.textContent = notice;
    }
  }
  restore.addEventListener("click", () => change("clear_and_restore"));
  clear.addEventListener("click", () => change("clear_context"));
  host.addEventListener("fw:active-thread-changed", sync);
  sync();
}
