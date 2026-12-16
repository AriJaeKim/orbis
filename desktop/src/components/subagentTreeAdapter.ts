import type { DaemonDelegateRun, DaemonThreadRecord, DelegateState } from "../daemonApi";
import type { SubagentNode, SubagentStatus } from "./SubagentInspectorDrawer";
import { extractShortIdHex, SIDE_CHAT_FALLBACK_PREFIX } from "./orchestrator-page/SideChatsStrip";

export const FLEET_ORCHESTRATOR_ID = "fleet-orchestrator";

export function mapDelegateStateToSubagentStatus(state: DelegateState): SubagentStatus {
  switch (state) {
    case "starting":
    case "working":
      return "working";
    case "completed":
    case "no_change":
      return "completed";
    case "failed":
    case "blocked":
    case "cancelled":
      return "failed";
    default:
      return "waiting";
  }
}

export function countWorkingSubagents(delegates: readonly DaemonDelegateRun[]): number {
  return delegates.filter((d) => d.state === "starting" || d.state === "working").length;
}

function delegateToNode(delegate: DaemonDelegateRun): SubagentNode {
  const status = mapDelegateStateToSubagentStatus(delegate.state);
  const startedAt = Date.parse(delegate.started_at ?? "");
  const endedAt = Date.parse(delegate.completed_at ?? delegate.updated_at);
  const logs: string[] = [
    `${delegate.updated_at} state=${delegate.state} provider=${delegate.provider} model=${delegate.model}`,
  ];
  if (delegate.worktree) {
    logs.push(`worktree=${delegate.worktree}`);
  }
  if (delegate.summary) {
    logs.push(delegate.summary);
  }
  return {
    id: delegate.id,
    name: delegate.title?.trim() || `${SIDE_CHAT_FALLBACK_PREFIX}${extractShortIdHex(delegate.id)}`,
    role: delegate.provider,
    provider: delegate.provider,
    effort: delegate.effort,
    status,
    model: delegate.model ?? "",
    canStop: status === "working",
    startedAtMs: Number.isFinite(startedAt) ? startedAt : undefined,
    elapsedMs: status !== "working" && endedAt >= startedAt ? endedAt - startedAt : undefined,
    brief: delegate.worktree ? `Worktree: ${delegate.worktree}` : undefined,
    summary: delegate.summary ?? undefined,
    logs,
  };
}

function threadStatus(
  thread: DaemonThreadRecord,
  children: readonly SubagentNode[],
  promptInFlight: boolean,
): SubagentStatus {
  if (promptInFlight || children.some((c) => c.status === "working")) {
    return "working";
  }
  if (children.some((c) => c.status === "failed")) {
    return "failed";
  }
  if (children.length > 0 || thread.messages.length > 0) {
    return "completed";
  }
  return "waiting";
}

function threadToNode(
  thread: DaemonThreadRecord,
  children: readonly SubagentNode[],
  promptInFlight: boolean,
): SubagentNode {
  const latestMessages = thread.messages.slice(-4).map((m) => `[${m.role}] ${m.content}`);
  return {
    id: thread.id,
    name: thread.title.trim() || "Active Thread",
    role: "Thread",
    provider: thread.provider,
    status: threadStatus(thread, children, promptInFlight),
    model: thread.model ?? "",
    brief: `${thread.provider} · ${thread.messages.length} messages`,
    logs: latestMessages.length > 0 ? latestMessages : undefined,
    summary: thread.messages.slice().reverse().find((message) => message.role === "assistant")?.content,
    children: children.length > 0 ? children : undefined,
  };
}

/**
 * Build a SubagentInspectorDrawer execution tree from live & completed daemon
 * threads and delegate runs. Returns null when neither an active thread nor
 * any delegate runs exist.
 */
export function buildSubagentInspectorTree(
  activeThread: DaemonThreadRecord | null,
  threads: Readonly<Record<string, DaemonThreadRecord>>,
  delegates: readonly DaemonDelegateRun[],
  promptInFlight = false,
): SubagentNode | null {
  if (!activeThread && delegates.length === 0) {
    return null;
  }

  const byParent = new Map<string, SubagentNode[]>();
  for (const delegate of delegates) {
    const list = byParent.get(delegate.parent_thread_id) ?? [];
    list.push(delegateToNode(delegate));
    byParent.set(delegate.parent_thread_id, list);
  }

  if (activeThread) {
    const activeChildren = byParent.get(activeThread.id) ?? [];
    const otherThreadNodes: SubagentNode[] = [];
    for (const [parentId, children] of byParent.entries()) {
      if (parentId === activeThread.id) continue;
      const parentThread = threads[parentId];
      if (parentThread) {
        otherThreadNodes.push(threadToNode(parentThread, children, false));
      } else {
        otherThreadNodes.push(...children);
      }
    }
    return threadToNode(activeThread, [...activeChildren, ...otherThreadNodes], promptInFlight);
  }

  const groupedChildren: SubagentNode[] = [];
  for (const [parentId, children] of byParent.entries()) {
    const parentThread = threads[parentId];
    if (parentThread) {
      groupedChildren.push(threadToNode(parentThread, children, false));
    } else {
      groupedChildren.push(...children);
    }
  }

  const rootStatus: SubagentStatus = groupedChildren.some((c) => c.status === "working")
    ? "working"
    : groupedChildren.some((c) => c.status === "failed")
      ? "failed"
      : "completed";

  return {
    id: FLEET_ORCHESTRATOR_ID,
    name: "Orchestrator",
    role: "Coordinator",
    status: rootStatus,
    model: delegates[0]?.model ?? "",
    summary: `${delegates.length} subagent${delegates.length === 1 ? "" : "s"} tracked`,
    children: groupedChildren,
  };
}
