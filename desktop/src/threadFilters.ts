import type { ThreadFilter, ThreadSummaryView } from "./threadsWorkspaceTypes";

function safeLower(value: unknown): string {
  return typeof value === "string" ? value.toLowerCase() : "";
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
