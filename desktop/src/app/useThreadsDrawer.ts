// Threads drawer visibility, filters and layout, assembled into the drawer's props.

import { useState } from "react";
import { delegateTargets } from "../delegateTargets";
import { useCustomThreadLayout, useThreadDensity } from "../threadDensity";
import type { ThreadFilter } from "../threadsWorkspaceModel";
import type { ThreadView } from "./threadView";
import type { Delegates } from "./useDelegates";
import type { ThreadActions } from "./useThreadActions";

interface ThreadsDrawerOptions {
  live: boolean;
  now: number;
  errorText: string | null;
  savedProviders: Parameters<typeof delegateTargets>[0];
  view: ThreadView;
  actions: ThreadActions;
  delegates: Delegates;
}

export function useThreadsDrawer(
  { live, now, errorText, savedProviders, view, actions, delegates }: ThreadsDrawerOptions,
) {
  const { threadSummaries, selectedThreadId, sseStatusText } = view;
  const { handleSelectThread, handleCreateThread, handleChangeThread } = actions;
  const {
    delegateTarget, setDelegateTarget, activeDelegateDraft, activeDelegateBusy,
    handleDelegateDraftChange, handleLaunchDelegate, handleCancelDelegate,
  } = delegates;
  const [threadsOpen, setThreadsOpen] = useState(false);
  const [threadFilter, setThreadFilter] = useState<ThreadFilter>("all");
  const [threadSearch, setThreadSearch] = useState("");
  const [threadDensity, setThreadDensity] = useThreadDensity();
  const [customThreadLayout, setCustomThreadLayout] = useCustomThreadLayout();
  const threadsDrawerProps = {
    delegateTargets: delegateTargets(savedProviders), delegateTarget, onTarget: setDelegateTarget,
    open: threadsOpen,
    threads: threadSummaries,
    selectedThreadId,
    nowEpochS: Math.floor(now / 1000),
    filter: threadFilter,
    onFilterChange: setThreadFilter,
    searchQuery: threadSearch,
    onSearchChange: setThreadSearch,
    onSelectThread: handleSelectThread,
    onCreateThread: () => void handleCreateThread(),
    onChangeThread: live ? handleChangeThread : undefined,
    onLaunchDelegate: live ? (id: string, prompt: string) => void handleLaunchDelegate(id, prompt) : undefined,
    onCancelDelegate: live ? (id: string) => void handleCancelDelegate(id) : undefined,
    delegateDraft: activeDelegateDraft,
    onDelegateDraftChange: selectedThreadId
      ? (text: string) => handleDelegateDraftChange(selectedThreadId, text)
      : undefined,
    delegateBusy: activeDelegateBusy,
    statusText: sseStatusText,
    errorText,
    density: threadDensity, onDensityChange: setThreadDensity,
    customLayout: customThreadLayout, onCustomLayoutChange: setCustomThreadLayout,
  };

  return { threadsOpen, setThreadsOpen, threadsDrawerProps };
}

export type ThreadsDrawer = ReturnType<typeof useThreadsDrawer>;
