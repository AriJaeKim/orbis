// Delegate drafts, launch target, in-flight counts, and the launch and cancel calls.

import { useCallback, useRef, useState } from "react";
import { cancelDaemonDelegate, createDaemonDelegate } from "../daemonApi";
import { delegateFields, type DelegateTarget } from "../delegateTargets";
import {
  DEFAULT_THREAD_MODEL,
  DEFAULT_THREAD_PROVIDER,
  formatDaemonError,
  upsertDaemonDelegate,
} from "../prompterShell";
import type { WorkspaceModel } from "./useWorkspaceHistory";

export function useDelegates(model: WorkspaceModel, live: boolean) {
  const { workspace, setWorkspace, delegateSeqRef } = model;
  const defaultProvider = DEFAULT_THREAD_PROVIDER;
  const defaultModel = DEFAULT_THREAD_MODEL;
  const [delegateDrafts, setDelegateDrafts] = useState<Record<string, { text: string; revision: number }>>({});
  const delegateDraftsRef = useRef(delegateDrafts);
  delegateDraftsRef.current = delegateDrafts;
  const delegateDraftRevRef = useRef(0);
  const [delegateBusyByThread, setDelegateBusyByThread] = useState<Record<string, number>>({});

  const handleDelegateDraftChange = useCallback((parentThreadId: string, text: string) => {
    const nextRevision = ++delegateDraftRevRef.current;
    setDelegateDrafts((prev) => {
      const next = {
        ...prev,
        [parentThreadId]: { text, revision: nextRevision },
      };
      delegateDraftsRef.current = next;
      return next;
    });
  }, []);

  const [delegateTarget, setDelegateTarget] = useState<DelegateTarget>();
  const handleLaunchDelegate = useCallback(async (parentThreadId: string, prompt: string) => {
    if (!live) return;
    const parent = workspace.threads[parentThreadId];
    const submittedRevision = delegateDraftsRef.current[parentThreadId]?.revision ?? 0;
    setDelegateBusyByThread((prev) => ({
      ...prev,
      [parentThreadId]: (prev[parentThreadId] ?? 0) + 1,
    }));
    try {
      const res = await createDaemonDelegate({
        parent_thread_id: parentThreadId,
        ...delegateFields(delegateTarget ?? { provider: parent?.provider || defaultProvider,
          model: parent?.model || defaultModel, label: "Parent" }),
        prompt,
      });
      const seq = ++delegateSeqRef.current;
      setWorkspace((prev) => upsertDaemonDelegate(prev, res.delegate, seq));
      setDelegateDrafts((prev) => {
        const current = prev[parentThreadId];
        if (!current || current.revision !== submittedRevision) {
          return prev;
        }
        const next = { ...prev };
        delete next[parentThreadId];
        delegateDraftsRef.current = next;
        return next;
      });
    } catch (err) {
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to launch delegate.") }));
    } finally {
      setDelegateBusyByThread((prev) => {
        const count = (prev[parentThreadId] ?? 1) - 1;
        if (count <= 0) {
          const next = { ...prev };
          delete next[parentThreadId];
          return next;
        }
        return { ...prev, [parentThreadId]: count };
      });
    }
  }, [defaultModel, defaultProvider, delegateTarget, live, workspace.threads]);

  const handleCancelDelegate = useCallback(async (delegateId: string, reportToCaller = false) => {
    if (!live) return;
    try {
      const cancelled = await cancelDaemonDelegate(delegateId);
      const seq = ++delegateSeqRef.current;
      setWorkspace((prev) => upsertDaemonDelegate(prev, cancelled, seq));
    } catch (err) {
      if (reportToCaller) throw err;
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to cancel delegate.") }));
    }
  }, [live]);

  const selectedThreadId = workspace.selectedThreadId;
  const activeDelegateDraft = selectedThreadId ? (delegateDrafts[selectedThreadId]?.text ?? "") : "";
  const activeDelegateBusy = selectedThreadId ? (delegateBusyByThread[selectedThreadId] ?? 0) > 0 : false;

  return {
    delegateTarget, setDelegateTarget, activeDelegateDraft, activeDelegateBusy,
    handleDelegateDraftChange, handleLaunchDelegate, handleCancelDelegate,
  };
}

export type Delegates = ReturnType<typeof useDelegates>;
