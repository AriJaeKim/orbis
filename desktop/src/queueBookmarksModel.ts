// Pure data model, fail-closed URL validation, deterministic sorting, filtering, and count summaries
// for the Fleet Watch Queue & Bookmarks Explorer.

import {
  formatPriorityLabel,
  type TechnicalPriorityCode,
  type UiComplexityMode,
} from "./releaseUx";

export type QueueItemStatus = "todo" | "in_progress" | "needs_review" | "done" | "blocked";
export type QueueItemPriority = TechnicalPriorityCode;
export type QueueGateState = "queued" | "running" | "passed" | "failed";
export type QueueStatusFilter = QueueItemStatus | "all";

/** The computer that holds the task. Main grants the lease, and it ends at `expiresAtEpochS`. */
export interface QueueItemClaim {
  host: string;
  worker: string | null;
  expiresAtEpochS: number | null;
}

export interface QueueItemView {
  id: string;
  title: string;
  track: string;
  status: QueueItemStatus;
  priority: QueueItemPriority;
  prNumber?: number | null;
  gateState?: QueueGateState | null;
  updatedAtEpochS?: number | null;
  claim?: QueueItemClaim;
}

export type BookmarkVerdict = "build" | "bookmark";
export type BookmarkVerdictFilter = BookmarkVerdict | "all";

export interface BookmarkItemView {
  id: string;
  title: string;
  url: string;
  track: string;
  verdict: BookmarkVerdict;
  summary: string;
  savedAtEpochS?: number | null;
  tags: string[];
}

export interface QueueCounts {
  total: number;
  inProgress: number;
  needsReview: number;
  blocked: number;
  todo: number;
  done: number;
}

export const QUEUE_STATUS_ORDER: readonly QueueItemStatus[] = [
  "in_progress",
  "needs_review",
  "blocked",
  "todo",
  "done",
];

export const QUEUE_STATUS_LABELS: Readonly<Record<QueueItemStatus, string>> = {
  in_progress: "In Progress",
  needs_review: "Needs Review",
  blocked: "Blocked",
  todo: "To-Do",
  done: "Done",
};

export const QUEUE_PRIORITY_LABELS: Readonly<Record<QueueItemPriority, string>> = {
  p0: "P0",
  p1: "P1",
  p2: "P2",
  p3: "P3",
  p4: "P4",
  p5: "P5",
  p6: "P6",
  p7: "P7",
  p8: "P8",
  p9: "P9",
};

/** Mode-aware priority badge label: human labels in Default/Vibe/Creative, P0-P9 in Engineer/Complex/Pro. */
export function formatQueuePriorityLabel(
  priority: QueueItemPriority,
  mode: UiComplexityMode = "pro",
): string {
  return formatPriorityLabel(priority, mode);
}

export const QUEUE_GATE_LABELS: Readonly<Record<QueueGateState, string>> = {
  queued: "CORE Queued",
  running: "CORE Running",
  passed: "CORE Passed",
  failed: "CORE Failed",
};

export const BOOKMARK_VERDICT_LABELS: Readonly<Record<BookmarkVerdict, string>> = {
  build: "Build",
  bookmark: "Bookmark",
};

const PRIORITY_RANK: Readonly<Record<QueueItemPriority, number>> = {
  p0: 0,
  p1: 1,
  p2: 2,
  p3: 3,
  p4: 4,
  p5: 5,
  p6: 6,
  p7: 7,
  p8: 8,
  p9: 9,
};

const STATUS_RANK: Readonly<Record<QueueItemStatus, number>> = {
  in_progress: 0,
  needs_review: 1,
  blocked: 2,
  todo: 3,
  done: 4,
};

const VERDICT_RANK: Readonly<Record<BookmarkVerdict, number>> = {
  build: 0,
  bookmark: 1,
};

// Rejects ASCII control characters (0x00-0x1F, 0x7F) and whitespace in URLs to prevent
// protocol smuggling (e.g. "java\tscript:", " javascript:", embedded CR/LF).
const CONTROL_OR_WHITESPACE_RE = /[\u0000-\u001F\u007F\s]/;
const CONTROL_CHARS_GLOBAL_RE = /[\u0000-\u001F\u007F]/g;

/**
 * Fail-closed HTTP(S) URL validator.
 * Allows only well-formed `https://` or `http://` URLs with a non-empty hostname,
 * no embedded credentials, and no control characters or unencoded whitespace.
 */
export function isSafeHttpUrl(url: string): boolean {
  if (typeof url !== "string" || url.length === 0) return false;
  if (CONTROL_OR_WHITESPACE_RE.test(url)) return false;
  if (!/^https?:\/\//i.test(url)) return false;

  try {
    const parsed = new URL(url);
    if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
      return false;
    }
    if (!parsed.hostname || parsed.hostname.length === 0) {
      return false;
    }
    if (parsed.username || parsed.password) {
      return false;
    }
    return true;
  } catch {
    return false;
  }
}

/**
 * Strips control characters from an untrusted URL string so it can be displayed
 * safely as plain text when `isSafeHttpUrl` rejects it.
 */
export function sanitizeDisplayUrl(url: string): string {
  if (typeof url !== "string") return "";
  return url.replace(CONTROL_CHARS_GLOBAL_RE, "").trim();
}

function compareAscii(a: string, b: string): number {
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

/**
 * Deterministically sorts queue items by:
 * 1. Priority: p0 < p1 < p2
 * 2. Status: in_progress < needs_review < blocked < todo < done
 * 3. ID ascending (lexicographical, locale-independent)
 */
export function sortQueueItems(items: readonly QueueItemView[]): QueueItemView[] {
  return [...items].sort((a, b) => {
    const pDiff = PRIORITY_RANK[a.priority] - PRIORITY_RANK[b.priority];
    if (pDiff !== 0) return pDiff;

    const sDiff = STATUS_RANK[a.status] - STATUS_RANK[b.status];
    if (sDiff !== 0) return sDiff;

    return compareAscii(a.id, b.id);
  });
}

/**
 * Deterministically filters and sorts queue items by status, track, and search query.
 */
export function filterQueueItems(
  items: readonly QueueItemView[],
  statusFilter: QueueStatusFilter | "" = "all",
  trackFilter: string = "all",
  query: string = "",
): QueueItemView[] {
  const normalizedStatus = statusFilter || "all";
  const normalizedTrack = trackFilter.trim().toLowerCase();
  const matchAllTracks = normalizedTrack.length === 0 || normalizedTrack === "all";
  const normalizedQuery = query.trim().toLowerCase();

  const filtered = items.filter((item) => {
    if (normalizedStatus !== "all" && item.status !== normalizedStatus) {
      return false;
    }
    if (!matchAllTracks && item.track.trim().toLowerCase() !== normalizedTrack) {
      return false;
    }
    if (normalizedQuery.length > 0) {
      const prText = item.prNumber != null ? `pr #${item.prNumber}` : "";
      const haystack = `${item.title}\n${item.track}\n${item.id}\n${prText}`.toLowerCase();
      if (!haystack.includes(normalizedQuery)) {
        return false;
      }
    }
    return true;
  });

  return sortQueueItems(filtered);
}

/**
 * Deterministically filters and sorts bookmarks by track, verdict, and search query
 * (case-insensitive substring match on title, summary, tags, and track).
 */
export function filterBookmarks(
  bookmarks: readonly BookmarkItemView[],
  trackFilter: string = "all",
  verdictFilter: BookmarkVerdictFilter | "" = "all",
  query: string = "",
): BookmarkItemView[] {
  const normalizedTrack = trackFilter.trim().toLowerCase();
  const matchAllTracks = normalizedTrack.length === 0 || normalizedTrack === "all";
  const normalizedVerdict = verdictFilter || "all";
  const normalizedQuery = query.trim().toLowerCase();

  const filtered = bookmarks.filter((bookmark) => {
    if (!matchAllTracks && bookmark.track.trim().toLowerCase() !== normalizedTrack) {
      return false;
    }
    if (normalizedVerdict !== "all" && bookmark.verdict !== normalizedVerdict) {
      return false;
    }
    if (normalizedQuery.length > 0) {
      const inTitle = bookmark.title.toLowerCase().includes(normalizedQuery);
      const inSummary = bookmark.summary.toLowerCase().includes(normalizedQuery);
      const inTrack = bookmark.track.toLowerCase().includes(normalizedQuery);
      const inTags = bookmark.tags.some((tag) => tag.toLowerCase().includes(normalizedQuery));
      if (!inTitle && !inSummary && !inTrack && !inTags) {
        return false;
      }
    }
    return true;
  });

  return [...filtered].sort((a, b) => {
    const vDiff = VERDICT_RANK[a.verdict] - VERDICT_RANK[b.verdict];
    if (vDiff !== 0) return vDiff;

    const aTime = a.savedAtEpochS ?? -Infinity;
    const bTime = b.savedAtEpochS ?? -Infinity;
    if (aTime !== bTime) return bTime - aTime;

    return compareAscii(a.id, b.id);
  });
}

/**
 * Summarizes queue item counts across every status bucket.
 */
export function summarizeQueueCounts(items: readonly QueueItemView[]): QueueCounts {
  const counts: QueueCounts = {
    total: items.length,
    inProgress: 0,
    needsReview: 0,
    blocked: 0,
    todo: 0,
    done: 0,
  };

  for (const item of items) {
    switch (item.status) {
      case "in_progress":
        counts.inProgress += 1;
        break;
      case "needs_review":
        counts.needsReview += 1;
        break;
      case "blocked":
        counts.blocked += 1;
        break;
      case "todo":
        counts.todo += 1;
        break;
      case "done":
        counts.done += 1;
        break;
    }
  }

  return counts;
}

/**
 * Extracts a deterministic, sorted list of unique non-empty tracks.
 */
export function extractUniqueTracks(items: readonly { track: string }[]): string[] {
  const seen = new Map<string, string>();
  for (const item of items) {
    const trimmed = item.track.trim();
    if (!trimmed) continue;
    const key = trimmed.toLowerCase();
    if (!seen.has(key)) {
      seen.set(key, trimmed);
    }
  }
  return [...seen.values()].sort((a, b) => compareAscii(a.toLowerCase(), b.toLowerCase()));
}
