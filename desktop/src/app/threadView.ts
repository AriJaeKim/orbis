// Pure projections of the daemon workspace for the chat page, drawer, side chats and subagent inspector.

import {
  mapThreadRunStateToSideChatStatus,
  type SideChatItem,
} from "../components/orchestrator-page/SideChatsStrip";
import { buildSubagentInspectorTree, countWorkingSubagents } from "../components/subagentTreeAdapter";
import type { DaemonDelegateRun } from "../daemonApi";
import type { DaemonWorkspaceState } from "../prompterShell";
import { isChildLinkId } from "../threadChildLinks";
import { compareThreadsDesc, fromDaemonThreads, threadPinRank } from "../threadsWorkspaceModel";

export function buildThreadView(workspace: DaemonWorkspaceState, live: boolean) {
  const threadList = [...Object.values(workspace.threads), ...(workspace.childLinks ?? [])];
  const delegateList: DaemonDelegateRun[] = Object.values(workspace.delegates);
  const threadSummaries = fromDaemonThreads(threadList, delegateList);
  const activeThread = workspace.selectedThreadId ? (workspace.threads[workspace.selectedThreadId] ?? null) : null;
  const workingSubagentsCount = countWorkingSubagents(delegateList);
  const subagentTreeRoot = buildSubagentInspectorTree(
    activeThread,
    workspace.threads,
    delegateList,
    workspace.promptInFlight,
    workspace.childLinks,
  );
  const delegateIdSet = new Set(delegateList.map((d) => d.id));
  const sortedSummaries = threadSummaries.filter((thread) => !thread.archived).sort((a, b) =>
    threadPinRank(b) - threadPinRank(a) || compareThreadsDesc(a, b),
  );
  const sideChatItems: SideChatItem[] = sortedSummaries.length > 1 || delegateList.length > 0
    ? sortedSummaries.map((summary) => {
        const isThread = Boolean(workspace.threads[summary.id]);
        const delegate = workspace.delegates[summary.id];
        return {
          id: summary.id,
          title: summary.orchestratorProject ? "Orchestrator · " + summary.title : isThread || isChildLinkId(summary.id) ? summary.title : undefined,
          subtitle: !isThread ? (delegate?.summary ?? null) : null,
          kind: delegateIdSet.has(summary.id) || summary.parentThreadId !== null ? "subagent" : "thread",
          status: mapThreadRunStateToSideChatStatus(summary.runState),
          model: summary.model, hostName: summary.hostName,
          unreadCount: summary.unreadCount,
        };
      })
    : [];
  const sseStatusText = !live
    ? "Daemon offline (read-only)"
    : workspace.sseStatus === "connected"
      ? "Live SSE connected"
      : workspace.sseStatus === "fallback"
        ? "Live SSE unavailable; using fallback"
        : null;

  const selectedThreadId = workspace.selectedThreadId;
  const activeThreadDelegates = activeThread
    ? delegateList.filter((d) => d.parent_thread_id === activeThread.id)
    : [];
  const activeExecutionStage = activeThreadDelegates.length > 0
    ? {
        title: "Execution Stage",
        phase: workspace.promptInFlight ? "Running" : undefined,
        items: activeThreadDelegates.map((d) => ({
          id: d.id,
          label: d.id,
          status: d.state,
          detail: d.summary && d.summary.trim().length > 0 ? d.summary : `${d.provider}/${d.model}`,
          isSubagent: true,
        })),
      }
    : null;
  const prompterThreadPills = sortedSummaries.map((t) => ({
    id: t.id,
    title: t.title,
    active: t.id === selectedThreadId,
    isSubagent: t.parentThreadId !== null,
    status: t.runState,
  }));

  return {
    threadSummaries, delegateList, activeThread, selectedThreadId, workingSubagentsCount, subagentTreeRoot,
    sideChatItems, sseStatusText, activeExecutionStage, prompterThreadPills,
  };
}

export type ThreadView = ReturnType<typeof buildThreadView>;
