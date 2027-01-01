// Thread, delegate and page state from the daemon, plus the refs async handlers read between renders.

import { useCallback, useRef, useState } from "react";
import { createDeltaBatcher } from "../chatViewport";
import { INITIAL_DAEMON_WORKSPACE, type DaemonWorkspaceState } from "../prompterShell";
import { useFullDelegate } from "../useFullDelegate";
import { applyWorkspaceEvent, type WorkspaceHistory } from "../workspaceSnapshots";

export function useWorkspaceHistory(selectedSubagentId: string | null) {
  const [history, setHistory] = useState<WorkspaceHistory>({
    workspace: INITIAL_DAEMON_WORKSPACE, pages: {}, recent: [],
  });
  const { workspace, pages: threadPageById } = history;
  const setWorkspace = useCallback((update: (state: DaemonWorkspaceState) => DaemonWorkspaceState) => {
    setHistory(prev => ({ ...prev, workspace: update(prev.workspace) }));
  }, []);
  const [deltas] = useState(() => createDeltaBatcher(batch =>
    setHistory(prev => ({ ...prev, workspace: batch.reduce(applyWorkspaceEvent, prev.workspace) }))));
  const setThreadPageById = useCallback((update: (pages: WorkspaceHistory["pages"]) => WorkspaceHistory["pages"]) => {
    setHistory(prev => {
      const pages = update(prev.pages);
      return pages === prev.pages ? prev : { ...prev, pages };
    });
  }, []);
  const workspaceRef = useRef(workspace);
  workspaceRef.current = workspace;
  const navigationIntentRef = useRef(0);
  const threadPageGenerationRef = useRef<Record<string, number>>({});
  const nextThreadPageGeneration = useCallback((threadId: string) => {
    const generation = (threadPageGenerationRef.current[threadId] ?? 0) + 1;
    threadPageGenerationRef.current[threadId] = generation;
    return generation;
  }, []);
  const clearPageLoading = useCallback((threadId: string, generation: number) => {
    if (threadPageGenerationRef.current[threadId] !== generation) return;
    setThreadPageById((prev) => {
      const state = prev[threadId];
      return state?.loading ? { ...prev, [threadId]: { ...state, loading: false } } : prev;
    });
  }, []);
  const lastEventIdRef = useRef<string | null>(null);
  const delegateSeqRef = useRef(0);
  useFullDelegate(selectedSubagentId, workspace, setWorkspace, delegateSeqRef);

  return {
    workspace, threadPageById, setHistory, setWorkspace, setThreadPageById, deltas, workspaceRef,
    navigationIntentRef, threadPageGenerationRef, nextThreadPageGeneration, clearPageLoading, lastEventIdRef, delegateSeqRef,
  };
}

export type WorkspaceModel = ReturnType<typeof useWorkspaceHistory>;
