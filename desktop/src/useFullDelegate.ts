import { useEffect } from "react";
import { getDaemonDelegate } from "./daemonApi";
import { applyAuthoritativeDelegate, type DaemonWorkspaceState } from "./prompterShell";

/**
 * The delegate list carries shortened summaries. Load the full run when the
 * inspector opens one, so its summary and log are complete.
 */
export function useFullDelegate(
  selectedId: string | null,
  workspace: DaemonWorkspaceState,
  setWorkspace: (update: (state: DaemonWorkspaceState) => DaemonWorkspaceState) => void,
  eventSeq: { readonly current: number },
): void {
  const id = selectedId && workspace.delegates[selectedId]?.summary_truncated ? selectedId : null;
  useEffect(() => {
    if (!id) return;
    let current = true;
    const seq = eventSeq.current;
    getDaemonDelegate(id).then(
      delegate => { if (current) setWorkspace(prev => applyAuthoritativeDelegate(prev, delegate, seq)); },
      () => undefined, // the shortened summary stays visible
    );
    return () => { current = false; };
  }, [id, setWorkspace, eventSeq]);
}
