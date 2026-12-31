import { listDaemonThreadSummaries, type DaemonThreadPage, type DaemonThreadRecord, type DaemonThreadSummary, type ParsedSseEvent } from "./daemonApi";
import { applyDaemonLiveEvent, applyPromptThreadUpdate, formatDaemonError, type DaemonWorkspaceState } from "./prompterShell";
import { isChildLinkId, type ThreadChildLink } from "./threadChildLinks";

export function expiredCursor(error: unknown): boolean {
  if (typeof error === "object" && error !== null) {
    if ("daemon_code" in error && error.daemon_code === "cursor_expired") return true;
    if ("code" in error && error.code === "cursor_expired") return true;
    if ("status" in error && error.status === 409) return true;
    if ("message" in error) error = error.message;
  }
  return typeof error === "string" && /\bcursor_expired\b|\bHTTP 409\b/.test(error);
}

// Only a terminal scan proves absence. Keep failed prefixes for partial results
// but never mix them into a successful restart.
export async function readWorkspaceSummaries(active: () => boolean) {
  const partial = new Map<string, DaemonThreadSummary | ThreadChildLink>();
  for (let attempt = 0; ; attempt++) {
    const rows = new Map<string, DaemonThreadSummary | ThreadChildLink>();
    const cursors = new Set<string>();
    let cursor: string | undefined;
    let overlap = false;
    try {
      while (active()) {
        const page = await listDaemonThreadSummaries(cursor);
        const previousSize = rows.size;
        for (const row of page.threads) {
          if (rows.has(row.id)) overlap = true;
          else rows.set(row.id, row);
        }
        const next = page.next_cursor;
        if ((!page.has_more && (next !== null || overlap)) ||
            (page.has_more && (!next || cursors.has(next) || previousSize === rows.size))) {
          throw new Error("Thread list changed while loading. Some threads may be missing.");
        }
        if (!next) return { rows: [...rows.values()], error: null };
        cursors.add(next);
        cursor = next;
      }
      return { rows: [], error: "Thread list loading stopped." };
    } catch (err) {
      for (const [id, row] of rows) partial.set(id, row);
      const expired = cursor && expiredCursor(err);
      if (expired && attempt === 0 && active()) continue;
      return { rows: [...partial.values()], error: expired
        ? "Thread list changed again. Some threads may be missing."
        : formatDaemonError(err, "Unable to load thread summaries.") };
    }
  }
}

// One scan per resource at a time. Replay a reset received mid-scan once the current read settles.
export function coalesceSnapshots(read: () => Promise<void>, active: () => boolean) {
  let running = false;
  let pending = false;
  return async () => {
    pending = true;
    if (running) return;
    running = true;
    try {
      while (pending && active()) {
        pending = false;
        await read();
      }
    } finally {
      running = false;
    }
  };
}

export interface ThreadPageWindowState {
  cursor: string | null;
  hasMore: boolean;
  loading: boolean;
  // The contiguous prefix explicitly loaded by the user stays anchored.
  pinnedCount?: number;
  gapCursor?: string;
  refreshNeeded?: boolean;
}

export type CompletionPageRefresh =
  | { kind: "clear"; thread: DaemonThreadRecord; pageState: ThreadPageWindowState }
  | { kind: "merge"; thread: DaemonThreadRecord; pageState: ThreadPageWindowState }
  | { kind: "gap" };

function threadClearGeneration(thread: DaemonThreadRecord): string {
  const events = thread.clear_events ?? [];
  const latest = events[events.length - 1];
  return latest ? `${latest.handoff_message_id}:${latest.cleared_at}:${latest.cleared_count}` : "";
}

// Keep at most one byte-bounded daemon page plus this much automatic overlap.
// Only a real page boundary has a valid opaque cursor for subsequent reads.
export const AUTOMATIC_OVERLAP_MESSAGES = 64;
const INACTIVE_HISTORY_LIMIT = 3;

/** Keep a loaded window when a bounded completion page can be joined to it safely. */
export function refreshLoadedThreadPage(
  current: DaemonThreadRecord | undefined,
  currentPageState: ThreadPageWindowState | undefined,
  page: DaemonThreadPage,
): CompletionPageRefresh {
  if (!current?.messages.length || threadClearGeneration(current) !== threadClearGeneration(page.thread)) {
    return {
      kind: "clear",
      thread: page.thread,
      pageState: { cursor: page.older_cursor, hasMore: page.has_more, loading: false },
    };
  }

  const latest = page.thread.messages;
  const loaded = current.messages;
  // Both windows are chronological. The new page can extend either edge.
  const latestIds = new Map(latest.map((message, index) => [message.id, index]));
  const first = loaded.findIndex(message => latestIds.has(message.id));
  if (first < 0) return { kind: "gap" };
  const start = latestIds.get(loaded[first].id)!;
  const pinned = currentPageState?.pinnedCount ?? 0;
  const fresh = { cursor: page.older_cursor, hasMore: page.has_more, loading: false };
  if (first > pinned + AUTOMATIC_OVERLAP_MESSAGES && page.has_more && page.older_cursor) {
    if (!pinned || !currentPageState) return { kind: "merge", thread: page.thread, pageState: fresh };
    return {
      kind: "merge",
      thread: { ...page.thread, messages: [...loaded.slice(0, pinned), ...latest] },
      pageState: { ...currentPageState, gapCursor: page.older_cursor, loading: false },
    };
  }

  const pageState: ThreadPageWindowState = currentPageState && first > 0
    ? { ...currentPageState, loading: false } : fresh;
  if (pinned) pageState.pinnedCount = pinned + (first === 0 ? start : 0);
  if (first < pinned) delete pageState.gapCursor;
  if (first === pinned && pageState.gapCursor && start > 0) pageState.gapCursor = page.older_cursor ?? undefined;
  // A receipt may have started from an earlier window. Keep rows that
  // arrived meanwhile and replace overlapping messages with their latest edits.
  const messages = loaded.slice(0, first);
  if (start > 0) messages.push(...latest.slice(0, start));
  const seen = new Set<string>();
  for (let i = first; i < loaded.length; i++) {
    const message = loaded[i];
    const index = latestIds.get(message.id);
    if (currentPageState?.gapCursor && i === pinned && first < pinned && index !== undefined) {
      const previous = latestIds.get(loaded[i - 1].id);
      if (previous !== undefined) {
        for (let j = previous + 1; j < index; j++) {
          messages.push(latest[j]);
          seen.add(latest[j].id);
        }
      }
    }
    messages.push(index === undefined ? message : latest[index]);
    seen.add(message.id);
  }
  for (let i = start; i < latest.length; i++) {
    if (!seen.has(latest[i].id)) messages.push(latest[i]);
  }
  return { kind: "merge", thread: { ...page.thread, messages }, pageState };
}

// Inactive completions have no page read until selection. Release their
// accumulated text immediately while retaining other streams on that thread.
export function applyWorkspaceEvent(state: DaemonWorkspaceState, { event, id }: ParsedSseEvent) {
  const next = applyDaemonLiveEvent(state, event, id);
  if (event.type === "thread_message_delta" && event.done && event.thread_id !== state.selectedThreadId) {
    // applyDaemonLiveEvent creates both maps for every delta.
    const streams = next.streamingMessages[event.thread_id];
    delete streams[event.message_id];
    if (!Object.keys(streams).length) delete next.streamingMessages[event.thread_id];
  }
  return next;
}

export interface WorkspaceHistory {
  workspace: DaemonWorkspaceState;
  pages: Record<string, ThreadPageWindowState>;
  recent: string[];
}

// Receipt-based appends extend the caller's loaded window. They do not
// supply a new cursor. A legacy full response starts at the thread origin.
export function applyHistoryAppend(state: WorkspaceHistory, thread: DaemonThreadRecord): WorkspaceHistory {
  if (isChildLinkId(thread.id)) return state;
  const existing = state.workspace.threads[thread.id];
  const boundary = existing?.messages[0]?.id === thread.messages[0]?.id ? state.pages[thread.id] : undefined;
  return applyHistoryPage(state, {
    thread, older_cursor: boundary?.cursor ?? null, has_more: boundary?.hasMore ?? false,
  });
}

export function applyHistoryPage(state: WorkspaceHistory, page: DaemonThreadPage, replace = false): WorkspaceHistory {
  const { workspace, pages, recent } = state;
  const id = page.thread.id;
  if (isChildLinkId(id)) return state;
  const existing = workspace.threads[id];
  if (!existing && workspace.selectedThreadId !== id) return state;
  // A manual retry may follow a transient read error or a genuine gap.
  // Keep the loaded window whenever it overlaps. An expired cursor without
  // a pending history refresh still starts from a fresh boundary.
  const retry = replace && pages[id]?.refreshNeeded;
  let result = refreshLoadedThreadPage(replace && !retry ? undefined : existing, pages[id], page);
  if (replace && result.kind === "gap") result = refreshLoadedThreadPage(undefined, undefined, page);
  if (result.kind === "gap") {
    return { ...state, pages: { ...pages, [id]: {
      ...(pages[id] ?? { cursor: null, hasMore: false }), loading: false, refreshNeeded: true,
    } } };
  }

  const thread = {
    ...existing, ...result.thread,
    clear_events: result.thread.clear_events,
    ...(existing && {
      title: existing.title, pinned: existing.pinned, archived: existing.archived, starred: existing.starred,
      effort: existing.effort,
    }),
  };
  const next = applyPromptThreadUpdate(workspace, thread);
  delete result.pageState.refreshNeeded;
  const nextPages = { ...pages, [id]: result.pageState };
  // Persisted deltas must not reappear as streaming entries after a window rolls.
  if (workspace.streamingMessages[id]) {
    const remaining = { ...workspace.streamingMessages[id] };
    for (const message of thread.messages) {
      if (message.finish_reason || remaining[message.id]?.length <= message.content.length) delete remaining[message.id];
    }
    next.streamingMessages = { ...workspace.streamingMessages };
    if (Object.keys(remaining).length) next.streamingMessages[id] = remaining;
    else delete next.streamingMessages[id];
  }

  // Keep recent selections warm. Only details are disposable, never summary
  // metadata, local drafts, or the current selection during a background send.
  const keep = [id, ...recent.filter(key => key !== id && next.threads[key])];
  const inactive = keep.filter(key => key !== next.selectedThreadId);
  for (const key of inactive.slice(INACTIVE_HISTORY_LIMIT)) {
    const old = next.threads[key];
    next.threads[key] = { ...old, messages: [], clear_events: undefined, traces: undefined,
      message_count: "message_count" in old ? old.message_count : nextPages[key]?.hasMore ? null : old.messages.length };
    delete nextPages[key];
    keep.splice(keep.indexOf(key), 1);
  }
  return { workspace: next, pages: nextPages, recent: keep };
}

export function extendHistory(state: WorkspaceHistory, page: DaemonThreadPage, fillGap: boolean): WorkspaceHistory {
  const { workspace, pages } = state;
  const id = page.thread.id;
  if (isChildLinkId(id)) return state;
  const current = workspace.threads[id];
  const window = pages[id];
  if (!current || !window || workspace.selectedThreadId !== id) return state;
  const seen = new Set(current.messages.map(message => message.id));
  const offset = fillGap ? window.pinnedCount ?? 0 : 0;
  const anchor = current.messages[offset - 1]?.id;
  const overlap = page.thread.messages.findIndex(message => message.id === anchor);
  const older = page.thread.messages.slice(overlap + 1).filter(message => !seen.has(message.id));
  const messages = [...current.messages.slice(0, offset), ...older, ...current.messages.slice(offset)];
  const next = { ...window, loading: false };
  if (fillGap) {
    if (overlap >= 0) {
      delete next.gapCursor;
      next.pinnedCount = messages.length;
    } else {
      next.gapCursor = page.older_cursor ?? undefined;
      if (!next.gapCursor) next.refreshNeeded = true;
    }
  } else {
    next.cursor = page.older_cursor;
    next.hasMore = page.has_more;
    next.pinnedCount = window.gapCursor ? (window.pinnedCount ?? 0) + older.length : messages.length;
  }
  return {
    ...state, workspace: applyPromptThreadUpdate(workspace, { ...current, messages }),
    pages: { ...pages, [id]: next },
  };
}
