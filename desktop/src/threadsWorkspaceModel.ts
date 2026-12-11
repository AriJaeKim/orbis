// Pure view-model logic for the standalone T3-style Threads Workspace drawer.
// Mirrors fw-daemon's `GET /v1/threads` (and optional delegate lineage records)
// plus live run status. Fail-closed on unknown/invalid timestamps, counts, and fields.

export type ThreadRunState =
  | "starting"
  | "working"
  | "waiting"
  | "completed"
  | "failed"
  | "cancelled"
  | "idle";

export type ThreadFilter = "all" | "active" | "completed" | "archived";

/** Fixed ID of the permanent Main Console thread (mirrors fw-daemon `MAIN_CONSOLE_THREAD_ID`). */
export const MAIN_CONSOLE_THREAD_ID = "main-console";
/** Display title of the permanent Main Console thread. */
export const MAIN_CONSOLE_THREAD_TITLE = "Main Console";
/** Thread `role` the daemon assigns to the Main Console. */
export const MAIN_CONSOLE_ROLE = "main";

/** True when a wire/record thread is the permanent Main Console. */
export function isMainConsoleThread(thread: { id?: unknown; role?: unknown } | null | undefined): boolean {
  return Boolean(thread) && (thread?.id === MAIN_CONSOLE_THREAD_ID || thread?.role === MAIN_CONSOLE_ROLE);
}

/**
 * Pick the selected thread: keep `selectedId` while it still exists, otherwise fall back to the
 * Main Console (e.g. after the active thread is deleted/archived), then to the first thread.
 */
export function resolveSelectedThreadId(
  selectedId: string | null,
  threadIds: readonly string[],
): string | null {
  if (selectedId && threadIds.includes(selectedId)) return selectedId;
  if (threadIds.includes(MAIN_CONSOLE_THREAD_ID)) return MAIN_CONSOLE_THREAD_ID;
  return threadIds[0] ?? null;
}

export interface ThreadSummaryView {
  id: string;
  title: string;
  provider: string;
  model: string;
  createdAtEpochS: number;
  updatedAtEpochS: number;
  messageCount: number | null;
  runState: ThreadRunState;
  parentThreadId: string | null;
  unreadCount: number;
  category?: string;
  /** True for the permanent Main Console thread (pinned first, shown with a "Main" pill). */
  isMain?: boolean;
  pinned?: boolean;
  starred?: boolean;
  archived?: boolean;
  persisted?: boolean;
}

/** Wire payload returned by `fw-daemon` `GET /v1/threads` or summary projections. */
export interface DaemonThreadSummaryWire {
  id?: unknown;
  title?: unknown;
  provider?: unknown;
  model?: unknown;
  created_at?: unknown;
  updated_at?: unknown;
  messages?: unknown;
  message_count?: unknown;
  run_state?: unknown;
  state?: unknown;
  parent_thread_id?: unknown;
  unread_count?: unknown;
  category?: unknown;
  role?: unknown;
}

/** Wire payload returned by `fw-daemon` delegate lineage records (`DelegateRun`). */
export interface DaemonDelegateWire {
  id?: unknown;
  parent_thread_id?: unknown;
  provider?: unknown;
  model?: unknown;
  worktree?: unknown;
  state?: unknown;
  run_state?: unknown;
  summary?: unknown;
  title?: unknown;
  created_at?: unknown;
  updated_at?: unknown;
  messages?: unknown;
  message_count?: unknown;
  unread_count?: unknown;
  category?: unknown;
}

export interface ThreadGroup {
  thread: ThreadSummaryView;
  children: ThreadSummaryView[];
}

export interface ThreadsBadgeSummary {
  total: number;
  workingCount: number;
  unreadCount: number;
}

export interface ThreadStatusMeta {
  symbol: string;
  label: string;
}

/** Non-color-only symbol and human label for each thread run state. */
export const THREAD_STATUS_META: Record<ThreadRunState, ThreadStatusMeta> = {
  starting: { symbol: "◔", label: "Starting" },
  working: { symbol: "●", label: "Working" },
  waiting: { symbol: "◐", label: "Waiting" },
  completed: { symbol: "✓", label: "Completed" },
  failed: { symbol: "✕", label: "Failed" },
  cancelled: { symbol: "⊘", label: "Cancelled" },
  idle: { symbol: "○", label: "Idle" },
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asNonEmptyString(value: unknown): string | null {
  if (typeof value !== "string") return null;
  return value.trim().length > 0 ? value : null;
}

function asNonEmptyTrimmed(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function asStringOrDefault(value: unknown, fallback: string): string {
  return asNonEmptyString(value) ?? fallback;
}

function safeLower(value: unknown): string {
  return typeof value === "string" ? value.toLowerCase() : "";
}

function normalizeRunState(value: unknown): ThreadRunState {
  if (typeof value !== "string") {
    return "idle";
  }
  switch (value.trim().toLowerCase()) {
    case "starting":
      return "starting";
    case "working":
    case "running":
      return "working";
    case "waiting":
      return "waiting";
    case "completed":
      return "completed";
    case "failed":
      return "failed";
    case "cancelled":
    case "canceled":
      return "cancelled";
    case "idle":
      return "idle";
    default:
      return "idle";
  }
}

function parseEpochSeconds(value: unknown): number {
  if (typeof value === "number") {
    return Number.isFinite(value) && value > 0 ? value : Number.NaN;
  }
  if (typeof value === "string" && value.trim().length > 0) {
    const parsedMs = Date.parse(value);
    return Number.isFinite(parsedMs) && parsedMs > 0 ? Math.floor(parsedMs / 1000) : Number.NaN;
  }
  return Number.NaN;
}

function parseMessageCount(raw: Record<string, unknown>): number | null {
  if (Array.isArray(raw.messages)) {
    return raw.messages.length;
  }
  if (
    typeof raw.message_count === "number" &&
    Number.isFinite(raw.message_count) &&
    raw.message_count >= 0
  ) {
    return Math.floor(raw.message_count);
  }
  return null;
}

function parseUnreadCount(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0
    ? Math.floor(value)
    : 0;
}

function pickPreferredThread(
  existing: ThreadSummaryView,
  candidate: ThreadSummaryView,
): ThreadSummaryView {
  const existingFinite = Number.isFinite(existing.updatedAtEpochS);
  const candidateFinite = Number.isFinite(candidate.updatedAtEpochS);
  if (candidateFinite && (!existingFinite || candidate.updatedAtEpochS > existing.updatedAtEpochS)) {
    return candidate;
  }
  return existing;
}

/**
 * Adapt a `fw-daemon` thread wire record (`GET /v1/threads` or summary projection)
 * into a normalized `ThreadSummaryView`. Returns `null` if the record is not an
 * object or lacks a valid non-empty string `id`.
 */
export function fromDaemonThreadSummary(wire: unknown): ThreadSummaryView | null {
  if (!isRecord(wire)) {
    return null;
  }
  const id = asNonEmptyTrimmed(wire.id);
  if (!id) {
    return null;
  }
  const category = asNonEmptyString(wire.category);
  const isMain = isMainConsoleThread({ id, role: wire.role });
  return {
    id,
    title: isMain ? MAIN_CONSOLE_THREAD_TITLE : asStringOrDefault(wire.title, "Untitled thread"),
    provider: asStringOrDefault(wire.provider, "Unknown"),
    model: asStringOrDefault(wire.model, "Unknown"),
    createdAtEpochS: parseEpochSeconds(wire.created_at),
    updatedAtEpochS: parseEpochSeconds(wire.updated_at),
    messageCount: parseMessageCount(wire),
    runState: normalizeRunState(wire.run_state ?? wire.state),
    parentThreadId: asNonEmptyTrimmed(wire.parent_thread_id),
    unreadCount: parseUnreadCount(wire.unread_count),
    persisted: true,
    ...(wire.pinned === true ? { pinned: true } : {}),
    ...(wire.starred === true ? { starred: true } : {}),
    ...(wire.archived === true ? { archived: true } : {}),
    ...(category ? { category } : {}),
    ...(isMain ? { isMain: true } : {}),
  };
}

/**
 * Adapt a `fw-daemon` delegate lineage record (`DelegateRun`) into a normalized
 * `ThreadSummaryView`. Returns `null` if the record lacks a valid non-empty string `id`.
 */
export function fromDaemonDelegateRun(wire: unknown): ThreadSummaryView | null {
  if (!isRecord(wire)) {
    return null;
  }
  const id = asNonEmptyTrimmed(wire.id);
  if (!id) {
    return null;
  }
  const updatedAtEpochS = parseEpochSeconds(wire.updated_at);
  const createdAtEpochS =
    wire.created_at !== undefined ? parseEpochSeconds(wire.created_at) : updatedAtEpochS;
  const category = asNonEmptyString(wire.category);
  return {
    id,
    title: asNonEmptyString(wire.title) ?? asNonEmptyString(wire.summary) ?? id,
    provider: asStringOrDefault(wire.provider, "Unknown"),
    model: asStringOrDefault(wire.model, "Unknown"),
    createdAtEpochS,
    updatedAtEpochS,
    messageCount: parseMessageCount(wire),
    runState: normalizeRunState(wire.state ?? wire.run_state),
    parentThreadId: asNonEmptyTrimmed(wire.parent_thread_id),
    unreadCount: parseUnreadCount(wire.unread_count),
    ...(category ? { category } : {}),
  };
}

/**
 * Adapt a list of `fw-daemon` `GET /v1/threads` records plus optional delegate lineage
 * records into deduplicated `ThreadSummaryView` items.
 * - Drops malformed records without a valid non-empty string `id`.
 * - Deduplicates by `id` (latest finite `updatedAtEpochS` wins, else first-seen wins).
 * - Enriches thread records lacking `parent_thread_id` / `run_state` from matching
 *   delegate records, and includes standalone delegate runs as child entries.
 */
export function fromDaemonThreads(
  threads: readonly unknown[],
  delegates: readonly unknown[] = [],
): ThreadSummaryView[] {
  const byId = new Map<string, ThreadSummaryView>();

  for (const raw of threads) {
    const adapted = fromDaemonThreadSummary(raw);
    if (!adapted) continue;
    const existing = byId.get(adapted.id);
    byId.set(adapted.id, existing ? pickPreferredThread(existing, adapted) : adapted);
  }

  for (const rawDelegate of delegates) {
    const adaptedDelegate = fromDaemonDelegateRun(rawDelegate);
    if (!adaptedDelegate) continue;
    const existing = byId.get(adaptedDelegate.id);
    if (!existing) {
      byId.set(adaptedDelegate.id, adaptedDelegate);
      continue;
    }
    const mergedUpdated =
      Number.isFinite(adaptedDelegate.updatedAtEpochS) &&
      (!Number.isFinite(existing.updatedAtEpochS) ||
        adaptedDelegate.updatedAtEpochS > existing.updatedAtEpochS)
        ? adaptedDelegate.updatedAtEpochS
        : existing.updatedAtEpochS;
    byId.set(adaptedDelegate.id, {
      ...existing,
      parentThreadId: existing.parentThreadId ?? adaptedDelegate.parentThreadId,
      runState: existing.runState === "idle" ? adaptedDelegate.runState : existing.runState,
      updatedAtEpochS: mergedUpdated,
    });
  }

  return Array.from(byId.values());
}

/** Deterministic comparator: `updatedAtEpochS desc`, then `id asc` (ASCII code-unit order). */
export function compareThreadsDesc(a: ThreadSummaryView, b: ThreadSummaryView): number {
  // The Main Console is always pinned first.
  if (Boolean(a.isMain) !== Boolean(b.isMain)) {
    return a.isMain ? -1 : 1;
  }
  const aFinite = Number.isFinite(a.updatedAtEpochS);
  const bFinite = Number.isFinite(b.updatedAtEpochS);
  if (aFinite && bFinite && a.updatedAtEpochS !== b.updatedAtEpochS) {
    return b.updatedAtEpochS - a.updatedAtEpochS;
  }
  if (aFinite !== bFinite) {
    return aFinite ? -1 : 1;
  }
  if (a.id < b.id) return -1;
  if (a.id > b.id) return 1;
  return 0;
}

/**
 * Group threads into top-level threads with deterministically sorted child threads.
 * - Deduplicates by `id` (latest finite `updatedAtEpochS` wins, else first-seen wins).
 * - Top-level threads are sorted by `updatedAtEpochS desc, id asc`.
 * - Children are nested under their parent and sorted by `updatedAtEpochS desc, id asc`.
 * - Orphan children (parent not present in `threads`), self-parented threads, and cyclic
 *   references are promoted cleanly to top-level so no thread ever disappears.
 */
export function groupThreadsByParent(threads: readonly ThreadSummaryView[]): ThreadGroup[] {
  const byId = new Map<string, ThreadSummaryView>();
  for (const thread of threads) {
    const id = asNonEmptyTrimmed(thread?.id);
    if (!id) continue;
    const existing = byId.get(id);
    byId.set(id, existing ? pickPreferredThread(existing, thread) : thread);
  }

  const uniqueThreads = Array.from(byId.values());

  const rootIdFor = (thread: ThreadSummaryView): string | null => {
    if (!thread.parentThreadId || thread.parentThreadId === thread.id) {
      return null;
    }
    if (!byId.has(thread.parentThreadId)) {
      return null;
    }
    // Walk up lineage with cycle guard so grandchildren attach to their top-level ancestor
    // and any cycle promotes cleanly to top-level.
    const visited = new Set<string>([thread.id]);
    let currentId: string = thread.parentThreadId;
    while (true) {
      if (visited.has(currentId)) {
        return null;
      }
      visited.add(currentId);
      const parent = byId.get(currentId);
      if (!parent) {
        return null;
      }
      if (!parent.parentThreadId || parent.parentThreadId === parent.id || !byId.has(parent.parentThreadId)) {
        return parent.id;
      }
      currentId = parent.parentThreadId;
    }
  };

  const groupsById = new Map<string, ThreadGroup>();
  const pendingChildren: Array<{ rootId: string; thread: ThreadSummaryView }> = [];

  for (const thread of uniqueThreads) {
    const rootId = rootIdFor(thread);
    if (rootId === null) {
      groupsById.set(thread.id, { thread, children: [] });
    } else {
      pendingChildren.push({ rootId, thread });
    }
  }

  for (const { rootId, thread } of pendingChildren) {
    const group = groupsById.get(rootId);
    if (group) {
      group.children.push(thread);
    } else {
      // Defensive promotion in case a parent was not registered as a root.
      groupsById.set(thread.id, { thread, children: [] });
    }
  }

  const groups = Array.from(groupsById.values());
  groups.sort((a, b) => compareThreadsDesc(a.thread, b.thread));
  for (const group of groups) {
    group.children.sort(compareThreadsDesc);
  }
  return groups;
}

function matchesFilter(thread: ThreadSummaryView, filter: ThreadFilter): boolean {
  if (filter === "archived") return thread.archived === true;
  if (thread.archived) return false;
  switch (filter) {
    case "all":
      return true;
    case "active":
      return (
        thread.runState === "starting" ||
        thread.runState === "working" ||
        thread.runState === "waiting"
      );
    case "completed":
      return thread.runState === "completed";
  }
}

function matchesSearch(thread: ThreadSummaryView, normalizedQuery: string): boolean {
  if (normalizedQuery.length === 0) return true;
  if (safeLower(thread.title).includes(normalizedQuery)) return true;
  if (safeLower(thread.provider).includes(normalizedQuery)) return true;
  if (safeLower(thread.model).includes(normalizedQuery)) return true;
  if (safeLower(thread.category).includes(normalizedQuery)) return true;
  return false;
}

/**
 * Filter threads by run-state filter (`all` | `active` | `completed`) and
 * case-insensitive substring match on `title`, `provider`, `model`, or `category`.
 */
export function filterThreads(
  threads: readonly ThreadSummaryView[],
  filter: ThreadFilter,
  searchQuery: string = "",
): ThreadSummaryView[] {
  const normalizedQuery = typeof searchQuery === "string" ? searchQuery.trim().toLowerCase() : "";
  return threads.filter(
    (thread) => matchesFilter(thread, filter) && matchesSearch(thread, normalizedQuery),
  );
}

/** Compute live badge totals across all threads. */
export function summarizeThreadsBadge(threads: readonly ThreadSummaryView[]): ThreadsBadgeSummary {
  let workingCount = 0;
  let unreadCount = 0;
  for (const thread of threads) {
    if (thread.runState === "working" || thread.runState === "starting") {
      workingCount += 1;
    }
    if (Number.isFinite(thread.unreadCount) && thread.unreadCount > 0) {
      unreadCount += Math.floor(thread.unreadCount);
    }
  }
  return {
    total: threads.length,
    workingCount,
    unreadCount,
  };
}

/**
 * Format elapsed age from `updatedAtEpochS` relative to `nowEpochS`.
 * Fails closed to `"Unknown"` on non-finite, non-positive, or future timestamps
 * (never reports `"0s"` for unknown or invalid values).
 */
export function formatRelativeAge(nowEpochS: number, updatedAtEpochS: number): string {
  if (!Number.isFinite(nowEpochS) || !Number.isFinite(updatedAtEpochS)) {
    return "Unknown";
  }
  if (nowEpochS <= 0 || updatedAtEpochS <= 0) {
    return "Unknown";
  }
  const deltaS = nowEpochS - updatedAtEpochS;
  if (deltaS < 0) {
    return "Unknown";
  }
  const wholeS = Math.floor(deltaS);
  if (wholeS < 60) {
    return `${wholeS}s`;
  }
  const wholeM = Math.floor(wholeS / 60);
  if (wholeM < 60) {
    return `${wholeM}m`;
  }
  const wholeH = Math.floor(wholeM / 60);
  if (wholeH < 24) {
    return `${wholeH}h`;
  }
  const wholeD = Math.floor(wholeH / 24);
  return `${wholeD}d`;
}
