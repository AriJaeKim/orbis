// Standalone Work Queue & Bookmarks Explorer for Fleet Watch (Desktop & Phone-first UI).
// Zero-conflict component: uses existing utility classes plus explicit forced-colors-safe
// borders/outlines so no state is ever communicated by color alone.

import { useMemo, useState, type CSSProperties, type KeyboardEvent } from "react";
import { ForceReleaseButton, LeaseBadge } from "./BacklogLease";
import {
  BOOKMARK_VERDICT_LABELS,
  QUEUE_GATE_LABELS,
  QUEUE_STATUS_LABELS,
  QUEUE_STATUS_ORDER,
  extractUniqueTracks,
  filterBookmarks,
  filterQueueItems,
  formatQueuePriorityLabel,
  isSafeHttpUrl,
  sanitizeDisplayUrl,
  summarizeQueueCounts,
  type BookmarkItemView,
  type BookmarkVerdict,
  type BookmarkVerdictFilter,
  type QueueItemView,
  type QueueStatusFilter,
} from "./queueBookmarksModel";
import type { UiComplexityMode } from "./releaseUx";

export type QueueBookmarksTab = "queue" | "bookmarks";

export interface QueueBookmarksPanelProps {
  queueItems: readonly QueueItemView[];
  bookmarks: readonly BookmarkItemView[];
  initialTab?: QueueBookmarksTab;
  activeTab?: QueueBookmarksTab;
  onTabChange?: (tab: QueueBookmarksTab) => void;
  selectedQueueItemId?: string | null;
  onSelectQueueItem?: (item: QueueItemView) => void;
  /** Ends another computer's lease. The button is hidden without it. */
  onForceRelease?: (id: string) => Promise<unknown>;
  initialStatusFilter?: QueueStatusFilter;
  initialQueueTrackFilter?: string;
  initialQueueQuery?: string;
  /** A backlog ID that a link named: the queue starts filtered to it, with that item marked. */
  initialItemId?: string;
  initialBookmarkTrackFilter?: string;
  initialVerdictFilter?: BookmarkVerdictFilter;
  initialBookmarkQuery?: string;
  /** Active UI mode: Default/Creative/Vibe uses plain human priority labels; Engineer/Complex/Pro preserves P0-P9. */
  mode?: UiComplexityMode;
}

export interface QueueBookmarksViewProps {
  queueItems: readonly QueueItemView[];
  bookmarks: readonly BookmarkItemView[];
  activeTab: QueueBookmarksTab;
  onTabChange: (tab: QueueBookmarksTab) => void;
  statusFilter: QueueStatusFilter;
  onStatusFilterChange: (status: QueueStatusFilter) => void;
  queueTrackFilter: string;
  onQueueTrackFilterChange: (track: string) => void;
  queueQuery: string;
  onQueueQueryChange: (query: string) => void;
  bookmarkTrackFilter: string;
  onBookmarkTrackFilterChange: (track: string) => void;
  verdictFilter: BookmarkVerdictFilter;
  onVerdictFilterChange: (verdict: BookmarkVerdictFilter) => void;
  bookmarkQuery: string;
  onBookmarkQueryChange: (query: string) => void;
  selectedQueueItemId?: string | null;
  onSelectQueueItem?: (item: QueueItemView) => void;
  /** Ends another computer's lease. The button is hidden without it. */
  onForceRelease?: (id: string) => Promise<unknown>;
  mode?: UiComplexityMode;
}

const REGION_STYLE: CSSProperties = {
  border: "1px solid var(--line, currentColor)",
  borderRadius: "var(--radius, 12px)",
  padding: "16px",
  background: "var(--panel, transparent)",
};

const TABLIST_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  gap: "8px",
  marginBottom: "16px",
};

const PILL_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  gap: "6px",
  alignItems: "center",
  marginBottom: "12px",
};

const SUMMARY_GRID_STYLE: CSSProperties = {
  display: "grid",
  gridTemplateColumns: "repeat(auto-fit, minmax(112px, 1fr))",
  gap: "8px",
  marginBottom: "14px",
};

const STAT_BOX_STYLE: CSSProperties = {
  border: "1px solid var(--line, currentColor)",
  borderRadius: "10px",
  padding: "10px 12px",
  background: "var(--panel-2, transparent)",
};

const SEARCH_INPUT_STYLE: CSSProperties = {
  width: "100%",
  maxWidth: "360px",
  padding: "7px 10px",
  borderRadius: "8px",
  border: "1px solid var(--line, currentColor)",
  background: "var(--panel-2, transparent)",
  color: "inherit",
  font: "inherit",
  marginBottom: "12px",
};

const LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: 0,
  padding: 0,
  display: "grid",
  gap: "10px",
};

const BADGE_STYLE: CSSProperties = {
  border: "1px solid currentColor",
  borderRadius: "999px",
  padding: "2px 9px",
  fontSize: "12px",
  fontWeight: 600,
  display: "inline-block",
};

const CHIP_STYLE: CSSProperties = {
  border: "1px solid var(--line, currentColor)",
  borderRadius: "999px",
  padding: "2px 9px",
  fontSize: "12px",
  display: "inline-block",
};

function pillStyle(active: boolean): CSSProperties {
  return {
    border: active ? "2px solid currentColor" : "1px solid var(--line, currentColor)",
    borderRadius: "999px",
    padding: "5px 12px",
    background: active ? "var(--panel-2, transparent)" : "transparent",
    fontWeight: active ? 700 : 500,
    cursor: "pointer",
    outlineOffset: "2px",
  };
}

function tabStyle(selected: boolean): CSSProperties {
  return {
    border: selected ? "2px solid currentColor" : "1px solid var(--line, currentColor)",
    borderRadius: "8px",
    padding: "7px 14px",
    background: selected ? "var(--panel-2, transparent)" : "transparent",
    fontWeight: selected ? 700 : 500,
    cursor: "pointer",
    outlineOffset: "2px",
  };
}

function itemButtonStyle(selected: boolean): CSSProperties {
  return {
    width: "100%",
    textAlign: "left",
    border: selected ? "2px solid currentColor" : "1px solid var(--line, currentColor)",
    borderRadius: "10px",
    padding: "12px 14px",
    background: "var(--panel-2, transparent)",
    cursor: "pointer",
    display: "flex",
    flexDirection: "column",
    gap: "8px",
    outlineOffset: "2px",
  };
}

const BOOKMARK_CARD_STYLE: CSSProperties = {
  border: "1px solid var(--line, currentColor)",
  borderRadius: "10px",
  padding: "12px 14px",
  background: "var(--panel-2, transparent)",
  display: "flex",
  flexDirection: "column",
  gap: "8px",
};

const EMPTY_STYLE: CSSProperties = {
  border: "1px dashed var(--line, currentColor)",
  borderRadius: "10px",
  padding: "16px",
  textAlign: "center",
};

const TAB_ORDER: readonly QueueBookmarksTab[] = ["queue", "bookmarks"];
const VERDICT_FILTERS: readonly BookmarkVerdictFilter[] = ["all", "build", "bookmark"];
const STATUS_FILTERS: readonly QueueStatusFilter[] = ["all", ...QUEUE_STATUS_ORDER];

export function nextQueueBookmarksTab(key: string, activeTab: QueueBookmarksTab): QueueBookmarksTab | null {
  const idx = TAB_ORDER.indexOf(activeTab);
  if (key === "ArrowRight" || key === "ArrowDown") {
    return TAB_ORDER[(idx + 1) % TAB_ORDER.length];
  }
  if (key === "ArrowLeft" || key === "ArrowUp") {
    return TAB_ORDER[(idx - 1 + TAB_ORDER.length) % TAB_ORDER.length];
  }
  if (key === "Home") return TAB_ORDER[0];
  if (key === "End") return TAB_ORDER[TAB_ORDER.length - 1];
  return null;
}

/**
 * Stateful wrapper managing active tab and filter inputs, with optional controlled props.
 */
export function QueueBookmarksPanel({
  queueItems,
  bookmarks,
  initialTab = "queue",
  activeTab: controlledTab,
  onTabChange,
  initialItemId,
  selectedQueueItemId = initialItemId ?? null,
  onSelectQueueItem,
  onForceRelease,
  initialStatusFilter = "all",
  initialQueueTrackFilter = "all",
  initialQueueQuery = initialItemId ?? "",
  initialBookmarkTrackFilter = "all",
  initialVerdictFilter = "all",
  initialBookmarkQuery = "",
  mode = "pro",
}: QueueBookmarksPanelProps) {
  const [internalTab, setInternalTab] = useState<QueueBookmarksTab>(initialTab);
  const [statusFilter, setStatusFilter] = useState<QueueStatusFilter>(initialStatusFilter);
  const [queueTrackFilter, setQueueTrackFilter] = useState<string>(initialQueueTrackFilter);
  const [queueQuery, setQueueQuery] = useState<string>(initialQueueQuery);
  const [bookmarkTrackFilter, setBookmarkTrackFilter] = useState<string>(initialBookmarkTrackFilter);
  const [verdictFilter, setVerdictFilter] = useState<BookmarkVerdictFilter>(initialVerdictFilter);
  const [bookmarkQuery, setBookmarkQuery] = useState<string>(initialBookmarkQuery);

  const activeTab = controlledTab ?? internalTab;
  const handleTabChange = (next: QueueBookmarksTab) => {
    setInternalTab(next);
    onTabChange?.(next);
  };

  const memoQueue = useMemo(() => queueItems, [queueItems]);
  const memoBookmarks = useMemo(() => bookmarks, [bookmarks]);

  return (
    <QueueBookmarksView
      queueItems={memoQueue}
      bookmarks={memoBookmarks}
      activeTab={activeTab}
      onTabChange={handleTabChange}
      statusFilter={statusFilter}
      onStatusFilterChange={setStatusFilter}
      queueTrackFilter={queueTrackFilter}
      onQueueTrackFilterChange={setQueueTrackFilter}
      queueQuery={queueQuery}
      onQueueQueryChange={setQueueQuery}
      bookmarkTrackFilter={bookmarkTrackFilter}
      onBookmarkTrackFilterChange={setBookmarkTrackFilter}
      verdictFilter={verdictFilter}
      onVerdictFilterChange={setVerdictFilter}
      bookmarkQuery={bookmarkQuery}
      onBookmarkQueryChange={setBookmarkQuery}
      selectedQueueItemId={selectedQueueItemId}
      onSelectQueueItem={onSelectQueueItem}
      onForceRelease={onForceRelease}
      mode={mode}
    />
  );
}

/**
 * Pure, hook-free view for Queue & Bookmarks so static rendering and direct handler tests
 * behave deterministically without a browser DOM.
 */
export function QueueBookmarksView({
  queueItems,
  bookmarks,
  activeTab,
  onTabChange,
  statusFilter,
  onStatusFilterChange,
  queueTrackFilter,
  onQueueTrackFilterChange,
  queueQuery,
  onQueueQueryChange,
  bookmarkTrackFilter,
  onBookmarkTrackFilterChange,
  verdictFilter,
  onVerdictFilterChange,
  bookmarkQuery,
  onBookmarkQueryChange,
  selectedQueueItemId = null,
  onSelectQueueItem,
  onForceRelease,
  mode = "pro",
}: QueueBookmarksViewProps) {
  const counts = summarizeQueueCounts(queueItems);
  const queueTracks = extractUniqueTracks(queueItems);
  const bookmarkTracks = extractUniqueTracks(bookmarks);

  const visibleQueue = filterQueueItems(queueItems, statusFilter, queueTrackFilter, queueQuery);
  const visibleBookmarks = filterBookmarks(bookmarks, bookmarkTrackFilter, verdictFilter, bookmarkQuery);

  const onTabKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const next = nextQueueBookmarksTab(e.key, activeTab);
    if (!next) return;
    e.preventDefault();
    onTabChange(next);
    const nextTabEl =
      e.currentTarget?.querySelector?.<HTMLElement>(`#qb-tab-${next}`) ??
      (typeof document !== "undefined" ? document.getElementById(`qb-tab-${next}`) : null);
    nextTabEl?.focus();
  };

  const summaryItems: ReadonlyArray<{ key: string; label: string; count: number }> = [
    { key: "in_progress", label: "In Progress", count: counts.inProgress },
    { key: "needs_review", label: "Needs Review", count: counts.needsReview },
    { key: "blocked", label: "Blocked", count: counts.blocked },
    { key: "todo", label: "To-Do", count: counts.todo },
    { key: "done", label: "Done", count: counts.done },
  ];

  return (
    <section
      role="region"
      aria-label="Queue and bookmarks"
      className="queue-bookmarks-panel"
      data-forced-colors-safe="true"
      style={REGION_STYLE}
    >
      <header className="head" style={{ marginBottom: "12px" }}>
        <div>
          <h2>Work Queue &amp; Bookmarks</h2>
          <p className="muted small">
            Inspect live work/gate queue status and saved link-triage items.
          </p>
        </div>
      </header>

      <div
        role="tablist"
        aria-label="Queue and bookmarks views"
        style={TABLIST_STYLE}
        onKeyDown={onTabKeyDown}
      >
        <button
          type="button"
          role="tab"
          id="qb-tab-queue"
          data-tab="queue"
          aria-selected={activeTab === "queue"}
          aria-controls="qb-panel-queue"
          tabIndex={activeTab === "queue" ? 0 : -1}
          style={tabStyle(activeTab === "queue")}
          onClick={() => onTabChange("queue")}
        >
          Queue ({counts.total})
        </button>
        <button
          type="button"
          role="tab"
          id="qb-tab-bookmarks"
          data-tab="bookmarks"
          aria-selected={activeTab === "bookmarks"}
          aria-controls="qb-panel-bookmarks"
          tabIndex={activeTab === "bookmarks" ? 0 : -1}
          style={tabStyle(activeTab === "bookmarks")}
          onClick={() => onTabChange("bookmarks")}
        >
          Bookmarks ({bookmarks.length})
        </button>
      </div>

      {activeTab === "queue" ? (
        <div
          id="qb-panel-queue"
          role="tabpanel"
          aria-labelledby="qb-tab-queue"
        >
          <div className="summary" aria-label="Queue summary counts" style={SUMMARY_GRID_STYLE}>
            {summaryItems.map((entry) => (
              <div key={entry.key} className="stat" data-summary-status={entry.key} style={STAT_BOX_STYLE}>
                <div className="stat-label">{entry.label}</div>
                <div className="stat-value">{entry.count}</div>
              </div>
            ))}
          </div>

          <div role="group" aria-label="Filter queue by status" style={PILL_ROW_STYLE}>
            {STATUS_FILTERS.map((status) => {
              const pressed = statusFilter === status;
              const label = status === "all" ? "All" : QUEUE_STATUS_LABELS[status];
              return (
                <button
                  key={status}
                  type="button"
                  data-status-filter={status}
                  aria-pressed={pressed}
                  style={pillStyle(pressed)}
                  onClick={() => onStatusFilterChange(status)}
                >
                  {label}
                </button>
              );
            })}
          </div>

          {queueTracks.length > 0 && (
            <div role="group" aria-label="Filter queue by track" style={PILL_ROW_STYLE}>
              {["all", ...queueTracks].map((track) => {
                const pressed = queueTrackFilter.toLowerCase() === track.toLowerCase();
                return (
                  <button
                    key={track}
                    type="button"
                    data-queue-track-filter={track}
                    aria-pressed={pressed}
                    style={pillStyle(pressed)}
                    onClick={() => onQueueTrackFilterChange(track)}
                  >
                    {track === "all" ? "All Tracks" : track}
                  </button>
                );
              })}
            </div>
          )}

          <div>
            <input
              type="search"
              aria-label="Filter queue items"
              placeholder="Search queue by title, track, or PR…"
              value={queueQuery}
              style={SEARCH_INPUT_STYLE}
              onChange={(e) => onQueueQueryChange(e.target.value)}
            />
          </div>

          {visibleQueue.length === 0 ? (
            <div className="empty" role="status" aria-live="polite" style={EMPTY_STYLE}>
              {queueItems.length === 0
                ? "No queue items yet."
                : "No queue items match the current filters."}
            </div>
          ) : (
            <ul style={LIST_STYLE} aria-label="Queue items">
              {visibleQueue.map((item) => {
                const isSelected = selectedQueueItemId === item.id;
                return (
                  <li key={item.id}>
                    <button
                      type="button"
                      data-queue-item={item.id}
                      aria-pressed={isSelected}
                      style={itemButtonStyle(isSelected)}
                      onClick={() => onSelectQueueItem?.(item)}
                    >
                      <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
                        <span className="strong">{item.title}</span>
                        <span className="chips" style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
                          <span className="badge" data-priority={item.priority} style={BADGE_STYLE}>
                            {formatQueuePriorityLabel(item.priority, mode)}
                          </span>
                          <span className="badge" data-status={item.status} style={BADGE_STYLE}>
                            {QUEUE_STATUS_LABELS[item.status]}
                          </span>
                        </span>
                      </div>
                      <div className="chips" style={{ display: "flex", gap: "6px", flexWrap: "wrap", justifyContent: "flex-start" }}>
                        <span className="chip" data-track={item.track} style={CHIP_STYLE}>
                          {item.track}
                        </span>
                        {item.prNumber != null && (
                          <span className="chip" data-pr={item.prNumber} style={CHIP_STYLE}>
                            PR #{item.prNumber}
                          </span>
                        )}
                        {item.gateState != null && (
                          <span className="badge" data-gate={item.gateState} style={BADGE_STYLE}>
                            {QUEUE_GATE_LABELS[item.gateState]}
                          </span>
                        )}
                        {item.claim && <LeaseBadge claim={item.claim} />}
                      </div>
                    </button>
                    {item.claim && onForceRelease && <ForceReleaseButton id={item.id} onRelease={onForceRelease} />}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      ) : (
        <div
          id="qb-panel-bookmarks"
          role="tabpanel"
          aria-labelledby="qb-tab-bookmarks"
        >
          <div role="group" aria-label="Filter bookmarks by verdict" style={PILL_ROW_STYLE}>
            {VERDICT_FILTERS.map((verdict) => {
              const pressed = verdictFilter === verdict;
              const label = verdict === "all" ? "All" : BOOKMARK_VERDICT_LABELS[verdict as BookmarkVerdict];
              return (
                <button
                  key={verdict}
                  type="button"
                  data-verdict-filter={verdict}
                  aria-pressed={pressed}
                  style={pillStyle(pressed)}
                  onClick={() => onVerdictFilterChange(verdict)}
                >
                  {label}
                </button>
              );
            })}
          </div>

          {bookmarkTracks.length > 0 && (
            <div role="group" aria-label="Filter bookmarks by track" style={PILL_ROW_STYLE}>
              {["all", ...bookmarkTracks].map((track) => {
                const pressed = bookmarkTrackFilter.toLowerCase() === track.toLowerCase();
                return (
                  <button
                    key={track}
                    type="button"
                    data-bookmark-track-filter={track}
                    aria-pressed={pressed}
                    style={pillStyle(pressed)}
                    onClick={() => onBookmarkTrackFilterChange(track)}
                  >
                    {track === "all" ? "All Tracks" : track}
                  </button>
                );
              })}
            </div>
          )}

          <div>
            <input
              type="search"
              aria-label="Filter bookmarks"
              placeholder="Search bookmarks by title, summary, tag, or track…"
              value={bookmarkQuery}
              style={SEARCH_INPUT_STYLE}
              onChange={(e) => onBookmarkQueryChange(e.target.value)}
            />
          </div>

          {visibleBookmarks.length === 0 ? (
            <div className="empty" role="status" aria-live="polite" style={EMPTY_STYLE}>
              {bookmarks.length === 0
                ? "No bookmarks saved yet."
                : "No bookmarks match the current filters."}
            </div>
          ) : (
            <ul style={LIST_STYLE} aria-label="Saved bookmarks">
              {visibleBookmarks.map((bookmark) => {
                const safeUrl = isSafeHttpUrl(bookmark.url);
                const displayUrl = sanitizeDisplayUrl(bookmark.url);
                return (
                  <li key={bookmark.id} data-bookmark-item={bookmark.id} style={BOOKMARK_CARD_STYLE}>
                    <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
                      <span className="strong">{bookmark.title}</span>
                      <span className="chips" style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
                        <span className="badge" data-verdict={bookmark.verdict} style={BADGE_STYLE}>
                          {BOOKMARK_VERDICT_LABELS[bookmark.verdict]}
                        </span>
                        <span className="chip" data-track={bookmark.track} style={CHIP_STYLE}>
                          {bookmark.track}
                        </span>
                      </span>
                    </div>

                    <div className="small wrap">
                      {safeUrl ? (
                        <a
                          href={bookmark.url}
                          target="_blank"
                          rel="noopener noreferrer"
                          style={{ textDecoration: "underline", outlineOffset: "2px" }}
                        >
                          {bookmark.url}
                        </a>
                      ) : (
                        <span data-unsafe-url="true" style={{ display: "inline-flex", gap: "6px", alignItems: "center", flexWrap: "wrap" }}>
                          <span className="badge" style={BADGE_STYLE}>Blocked URL</span>
                          <span>{displayUrl || "Invalid URL"}</span>
                        </span>
                      )}
                    </div>

                    {bookmark.summary && (
                      <p className="muted small" style={{ margin: 0 }}>
                        {bookmark.summary}
                      </p>
                    )}

                    {bookmark.tags.length > 0 && (
                      <div className="chips" style={{ display: "flex", gap: "6px", flexWrap: "wrap", justifyContent: "flex-start" }}>
                        {bookmark.tags.map((tag) => (
                          <span key={tag} className="chip" data-tag={tag} style={CHIP_STYLE}>
                            #{tag}
                          </span>
                        ))}
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}
    </section>
  );
}
