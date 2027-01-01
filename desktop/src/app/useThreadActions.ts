// Handlers that select, create, change, page and send to daemon threads.

import { useCallback, type MutableRefObject } from "react";
import type { SendPromptHandler } from "../components/orchestrator-page/orchestratorPageModel";
import type { SideChatItem } from "../components/orchestrator-page/SideChatsStrip";
import {
  changeDaemonThread,
  createDaemonThread,
  getDaemonThreadPage,
  type DaemonThreadPage,
  type ThreadChange,
} from "../daemonApi";
import {
  applyPromptThreadUpdate,
  applyThreadChange,
  DEFAULT_DAEMON_DEPS,
  DEFAULT_THREAD_MODEL,
  DEFAULT_THREAD_PROVIDER,
  formatDaemonError,
  promptUpdateMaySelectThread,
  sendPromptToDaemonThread,
  triageDaemonError,
  updateLocalPromptCount,
} from "../prompterShell";
import { isChildLinkId } from "../threadChildLinks";
import {
  applyHistoryAppend,
  applyHistoryPage,
  AUTOMATIC_OVERLAP_MESSAGES,
  expiredCursor,
  extendHistory,
} from "../workspaceSnapshots";
import type { ThreadPages } from "./useThreadPages";
import type { WorkspaceModel } from "./useWorkspaceHistory";

export interface ComposerState {
  live: boolean;
  open: boolean;
  generation: number;
}

interface ThreadActionOptions {
  model: WorkspaceModel;
  pages: ThreadPages;
  live: boolean;
  mounted: MutableRefObject<boolean>;
  composer: MutableRefObject<ComposerState>;
  openChat: () => void;
  inspectSubagent: (id: string) => void;
}

export function useThreadActions(
  { model, pages, live, mounted, composer, openChat, inspectSubagent }: ThreadActionOptions,
) {
  const {
    workspace, threadPageById, setHistory, setWorkspace, setThreadPageById, deltas, workspaceRef,
    navigationIntentRef, threadPageGenerationRef, nextThreadPageGeneration,
  } = model;
  const { editsDuringScan, requestLatest, refreshSelectedPage } = pages;
  const defaultProvider = DEFAULT_THREAD_PROVIDER;
  const defaultModel = DEFAULT_THREAD_MODEL;

  const handleSelectThread = useCallback((threadId: string) => {
    const { threads, delegates } = workspaceRef.current;
    if (isChildLinkId(threadId) || (!threads[threadId] && delegates[threadId])) {
      inspectSubagent(threadId);
      return;
    }
    navigationIntentRef.current += 1;
    setWorkspace((prev) => ({ ...prev, selectedThreadId: threadId, error: null }));
    openChat();
    if (live && workspaceRef.current.selectedThreadId === threadId) {
      const state = threadPageById[threadId];
      if (state?.loading || state?.refreshNeeded) void requestLatest.current?.();
    }
  }, [live, threadPageById]);

  const handleLoadOlderMessages = useCallback(async (fillGap = false) => {
    const threadId = workspace.selectedThreadId;
    const pageState = threadId ? threadPageById[threadId] : undefined;
    const cursor = fillGap ? pageState?.gapCursor : pageState?.hasMore && pageState.cursor;
    if (!live || !threadId || !pageState || !cursor || pageState.loading) return;
    const generation = threadPageGenerationRef.current[threadId] ?? 0;
    setThreadPageById((prev) => ({ ...prev, [threadId]: { ...pageState, loading: true } }));
    try {
      const page = await getDaemonThreadPage(threadId, cursor);
      if (page.thread.id !== threadId) throw new Error("Received a page for a different thread.");
      if (threadPageGenerationRef.current[threadId] !== generation) return;
      setHistory(prev => extendHistory(prev, page, fillGap));
    } catch (err) {
      if (threadPageGenerationRef.current[threadId] !== generation) return;
      if (expiredCursor(err)) {
        await refreshSelectedPage(threadId, true);
        return;
      }
      setThreadPageById((prev) => ({ ...prev, [threadId]: { ...pageState, loading: false } }));
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to load older messages.") }));
    }
  }, [live, threadPageById, workspace.selectedThreadId, refreshSelectedPage]);

  const handleRefreshThreadHistory = useCallback(async () => {
    const threadId = workspace.selectedThreadId;
    if (!live || !threadId) return;
    setThreadPageById(prev => ({ ...prev, [threadId]: { ...(prev[threadId] ?? { cursor: null, hasMore: false }), loading: true } }));
    await refreshSelectedPage(threadId, true);
  }, [live, workspace.selectedThreadId, refreshSelectedPage]);

  const handleChangeThread = async (id: string, change: ThreadChange) => {
    if (change.type === "delete" && workspaceRef.current.promptInFlight) {
      throw new Error("Wait for the current prompt to finish before deleting a thread.");
    }
    const updated = await changeDaemonThread(id, change).catch((error) => {
      throw new Error(formatDaemonError(error, "Unable to update this thread."));
    });
    editsDuringScan.current?.add(id);
    if (!updated || updated.archived) nextThreadPageGeneration(id);
    setThreadPageById((previous) => {
      const page = previous[id];
      if (!page) return previous;
      const next = { ...previous };
      if (updated) next[id] = updated.archived ? { ...page, loading: false } : page;
      else delete next[id];
      return next;
    });
    // A prompt waiting for this save reads the ref before React renders again.
    workspaceRef.current = applyThreadChange(workspaceRef.current, id, updated);
    setWorkspace((previous) => applyThreadChange(previous, id, updated));
  };

  const handleCreateThread = useCallback(async () => {
    if (!live) {
      setWorkspace((prev) => ({ ...prev, error: "Live daemon is not connected." }));
      return;
    }
    const intent = ++navigationIntentRef.current;
    try {
      const created = await createDaemonThread({
        title: "New Thread",
        provider: defaultProvider,
        model: defaultModel,
      });
      editsDuringScan.current?.add(created.id);
      setWorkspace((prev) => ({
        ...prev,
        threads: { ...prev.threads, [created.id]: created },
        selectedThreadId: intent === navigationIntentRef.current ? created.id : prev.selectedThreadId,
        error: null,
      }));
      if (intent === navigationIntentRef.current) openChat();
    } catch (err) {
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to create thread.") }));
    }
  }, [defaultModel, defaultProvider, live]);

  const handleDaemonSendPrompt: SendPromptHandler = useCallback(async (request) => {
    const id = request.targetThreadId ?? workspaceRef.current.selectedThreadId;
    const active = id ? workspaceRef.current.threads[id] : null;
    if (id && (!active || active.id !== id || active.archived)) {
      return { accepted: false, error: "Original thread unavailable. Check the thread before retrying." };
    }
    const navigationIntent = navigationIntentRef.current;
    const generation = composer.current.generation;
    const isCurrent = () => {
      if (!mounted.current || !composer.current.live || composer.current.generation !== generation) return false;
      if (!id) return navigationIntentRef.current === navigationIntent;
      const current = workspaceRef.current.threads[id];
      return !!current && !current.archived && current.created_at === active?.created_at;
    };
    setWorkspace((prev) => ({ ...updateLocalPromptCount(prev, 1), error: null }));
    try {
      // The shell returns just a thread. Keep this send's page envelope alongside
      // it so the callback can commit messages and the corresponding cursor once.
      let recordedPage: DaemonThreadPage | undefined;
      const res = await sendPromptToDaemonThread({
        isCurrent,
        thread: active,
        request,
        provider: defaultProvider,
        model: defaultModel,
        onThreadUpdated: (updated, stage) => {
          editsDuringScan.current?.add(updated.id);
          if (stage === "created") {
            const select = promptUpdateMaySelectThread(stage, navigationIntent, navigationIntentRef.current);
            setWorkspace(prev => applyPromptThreadUpdate(prev, updated, select));
            return;
          }
          const page = recordedPage?.thread === updated ? recordedPage : undefined;
          if (!page && updated.messages.length > AUTOMATIC_OVERLAP_MESSAGES) {
            // Large appends carry no page boundary. Reuse the bounded reader.
            if (workspaceRef.current.selectedThreadId === updated.id) void requestLatest.current?.();
            return;
          }
          nextThreadPageGeneration(updated.id);
          deltas.flush();
          setHistory(prev => page ? applyHistoryPage(prev, page) : applyHistoryAppend(prev, updated));
        },
      }, {
        ...DEFAULT_DAEMON_DEPS,
        getThread: async id => {
          recordedPage = await getDaemonThreadPage(id);
          if (recordedPage.thread.id !== id) throw new Error("Received a page for a different thread.");
          return recordedPage.thread;
        },
      });
      setWorkspace(prev => updateLocalPromptCount(prev, -1));
      return { accepted: res.accepted };
    } catch (err) {
      const triage = triageDaemonError(err, "Prompt failed; check daemon connection.");
      setWorkspace((prev) => ({
        ...updateLocalPromptCount(prev, -1),
        error: triage.guidance,
      }));
      return { accepted: false, error: triage.guidance };
    }
  }, [nextThreadPageGeneration, defaultModel, defaultProvider]);

  const handleSelectSideChat = useCallback((id: string, item: SideChatItem) => {
    if (workspaceRef.current.threads[id]) {
      handleSelectThread(id);
      return;
    }
    if (item.kind === "subagent") {
      inspectSubagent(id);
    }
  }, [handleSelectThread]);

  return {
    handleSelectThread, handleLoadOlderMessages, handleRefreshThreadHistory, handleChangeThread,
    handleCreateThread, handleDaemonSendPrompt, handleSelectSideChat,
  };
}

export type ThreadActions = ReturnType<typeof useThreadActions>;
