// Loads the selected thread's latest page and drops replies that no longer match the selection.

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { isLiveTauri } from "../api";
import { isBrowserDaemonActive } from "../browserDaemonTransport";
import { getDaemonThreadPage } from "../daemonApi";
import { formatDaemonError } from "../prompterShell";
import { applyHistoryPage, coalesceSnapshots } from "../workspaceSnapshots";
import type { WorkspaceModel } from "./useWorkspaceHistory";

export function useThreadPages(model: WorkspaceModel, live: boolean, active = true) {
  const {
    workspace, setHistory, setThreadPageById, deltas, workspaceRef,
    threadPageGenerationRef, nextThreadPageGeneration, clearPageLoading,
  } = model;
  const editsDuringScan = useRef<Set<string> | null>(null);
  const requestLatest = useRef<(() => Promise<void>) | null>(null);
  const [snapshotRevision, setSnapshotRevision] = useState(0);
  const [pageError, setPageError] = useState<string | null>(null);
  const refreshSelectedPage = useCallback(async (id: string, replace = false) => {
    const generation = nextThreadPageGeneration(id);
    const current = () => threadPageGenerationRef.current[id] === generation
      && workspaceRef.current.selectedThreadId === id;
    try {
      const page = await getDaemonThreadPage(id);
      if (!current()) return;
      if (page.thread.id !== id) throw new Error("Received a page for a different thread.");
      setPageError(null);
      // Invalidate any older request still using the previous cursor.
      nextThreadPageGeneration(id);
      deltas.flush();
      setHistory(prev => prev.workspace.selectedThreadId === id ? applyHistoryPage(prev, page, replace) : prev);
    } catch (err) {
      if (!current()) return;
      setThreadPageById(prev => ({ ...prev, [id]: {
        ...(prev[id] ?? { cursor: null, hasMore: false }), loading: false, refreshNeeded: true,
      } }));
      setPageError(formatDaemonError(err, "Failed to load thread."));
    }
  }, [nextThreadPageGeneration, setThreadPageById]);

  // Scope queued completions to this selection while a chat surface is visible.
  // Hidden chat surfaces defer the 768 KiB page read until shown.
  useLayoutEffect(() => {
    const id = workspace.selectedThreadId;
    setPageError(null);
    if (!active || !id || !live || (!isLiveTauri() && !isBrowserDaemonActive())) return;
    let current = true;
    requestLatest.current = coalesceSnapshots(() => refreshSelectedPage(id), () => current);
    return () => {
      current = false;
      requestLatest.current = null;
      clearPageLoading(id, nextThreadPageGeneration(id));
    };
  }, [active, workspace.selectedThreadId, live, refreshSelectedPage, nextThreadPageGeneration, clearPageLoading]);

  // Cold start (once shown), explicit selection, archive/delete fallback and replay recovery.
  // eslint-disable-next-line no-restricted-syntax -- requests the selected page from the daemon while chat is visible.
  useEffect(() => {
    if (!active) return;
    void requestLatest.current?.();
  }, [active, live, workspace.selectedThreadId, snapshotRevision]);

  return { editsDuringScan, requestLatest, setSnapshotRevision, pageError, refreshSelectedPage };
}

export type ThreadPages = ReturnType<typeof useThreadPages>;
