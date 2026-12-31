import type { DaemonDelegateRun, DaemonThreadRecord, DelegateState } from "../daemonApi";
import { isChildLinkId, type ThreadChildLink } from "../threadChildLinks";
import { normalizeRunState, type ThreadRunState } from "../threadsWorkspaceModel";
import type { SubagentNode, SubagentStatus } from "./SubagentInspectorDrawer";
import { extractShortIdHex, SIDE_CHAT_FALLBACK_PREFIX } from "./orchestrator-page/SideChatsStrip";

export const FLEET_ORCHESTRATOR_ID = "fleet-orchestrator";

export function mapDelegateStateToSubagentStatus(state: DelegateState | ThreadRunState): SubagentStatus {
  switch (state) {
    case "starting":
    case "working":
      return "working";
    case "completed":
    case "no_change":
    case "continued":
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
    hostName: delegate.host_name,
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
  if (children.length > 0 || thread.messages?.length || thread.message_count) {
    return "completed";
  }
  return "waiting";
}

type InspectorThread = DaemonThreadRecord | ThreadChildLink;

function isProjection(thread: InspectorThread): thread is ThreadChildLink {
  return isChildLinkId(thread.id) && "parent_thread_id" in thread && !("messages" in thread);
}

function threadToNode(
  thread: InspectorThread,
  children: readonly SubagentNode[],
  promptInFlight: boolean,
): SubagentNode {
  if (isProjection(thread)) {
    return {
      id: thread.id,
      name: thread.title?.trim() || thread.id,
      role: thread.source === "t3" ? "T3" : "Delegate",
      provider: thread.provider ?? undefined,
      hostName: thread.host_name,
      model: thread.model ?? "",
      status: mapDelegateStateToSubagentStatus(normalizeRunState(thread.status)),
      canStop: false,
      children: children.length ? children : undefined,
    };
  }
  const messages = thread.messages ?? [];
  const latestMessages = messages.slice(-4).map((m) => `[${m.role}] ${m.content}`);
  const count = "message_count" in thread ? thread.message_count : thread.messages?.length;
  return {
    id: thread.id,
    name: thread.title.trim() || "Active Thread",
    role: "Thread",
    provider: thread.provider,
    hostName: thread.host_name,
    status: threadStatus(thread, children, promptInFlight),
    model: thread.model ?? "",
    brief: count == null ? thread.provider : `${thread.provider} · ${count} messages`,
    logs: latestMessages.length > 0 ? latestMessages : undefined,
    summary: messages.slice().reverse().find((message) => message.role === "assistant")?.content,
    children: children.length > 0 ? children : undefined,
  };
}

/**
 * Build a SubagentInspectorDrawer execution tree from live & completed daemon
 * threads, read-only child links and delegate runs. Older lists mix child
 * links into the record map. Summary scans supply them separately.
 */
export function buildSubagentInspectorTree(
  activeThread: InspectorThread | null,
  threads: Readonly<Record<string, InspectorThread>>,
  delegates: readonly DaemonDelegateRun[],
  promptInFlight = false,
  childLinks: readonly ThreadChildLink[] = Object.values(threads).filter(isProjection),
): SubagentNode | null {
  if (!activeThread && delegates.length === 0 && !childLinks.length) {
    return null;
  }

  const byParent = new Map<string, SubagentNode[]>();
  const seen = new Set<string>();
  for (const delegate of delegates) {
    seen.add(`delegate:${delegate.id}`);
    const list = byParent.get(delegate.parent_thread_id) ?? [];
    list.push(delegateToNode(delegate));
    byParent.set(delegate.parent_thread_id, list);
  }
  for (const link of childLinks) {
    if (link.id === activeThread?.id || seen.has(link.id)) continue;
    seen.add(link.id);
    const list = byParent.get(link.parent_thread_id) ?? [];
    const loaded = threads[link.id];
    list.push(threadToNode(loaded && !isProjection(loaded) ? loaded : link, [], false));
    byParent.set(link.parent_thread_id, list);
  }

  if (activeThread) {
    const activeChildren = byParent.get(activeThread.id) ?? [];
    const otherThreadNodes: SubagentNode[] = [];
    for (const [parentId, children] of byParent.entries()) {
      if (parentId === activeThread.id) continue;
      const parentThread = threads[parentId];
      if (parentThread && !isProjection(parentThread)) {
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
    if (parentThread && !isProjection(parentThread)) {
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
    summary: `${seen.size} subagent${seen.size === 1 ? "" : "s"} tracked`,
    children: groupedChildren,
  };
}
