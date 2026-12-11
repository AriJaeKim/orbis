import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

import {
  extractUniqueTracks,
  filterBookmarks,
  filterQueueItems,
  isSafeHttpUrl,
  sanitizeDisplayUrl,
  sortQueueItems,
  summarizeQueueCounts,
  type BookmarkItemView,
  type QueueItemView,
} from "../queueBookmarksModel";
import {
  QueueBookmarksPanel,
  QueueBookmarksView,
  nextQueueBookmarksTab,
  type QueueBookmarksViewProps,
} from "../QueueBookmarksPanel";

const SAMPLE_QUEUE: QueueItemView[] = [
  {
    id: "q-05",
    title: "Archive completed release notes",
    track: "CUW",
    status: "done",
    priority: "p0",
    prNumber: 1098,
    gateState: "passed",
    updatedAtEpochS: 1700000100,
  },
  {
    id: "q-03",
    title: "Investigate flaky hook gate",
    track: "FW",
    status: "blocked",
    priority: "p0",
    prNumber: 1102,
    gateState: "failed",
    updatedAtEpochS: 1700000200,
  },
  {
    id: "q-02",
    title: "Add queue and bookmarks panel",
    track: "FW",
    status: "in_progress",
    priority: "p0",
    prNumber: 1112,
    gateState: "running",
    updatedAtEpochS: 1700000300,
  },
  {
    id: "q-04",
    title: "Review daemon status payload",
    track: "FW",
    status: "needs_review",
    priority: "p0",
    prNumber: 1109,
    gateState: "queued",
    updatedAtEpochS: 1700000250,
  },
  {
    id: "q-01",
    title: "Draft mobile layout polish",
    track: "MOBILE",
    status: "todo",
    priority: "p0",
    prNumber: null,
    gateState: null,
    updatedAtEpochS: 1700000150,
  },
  {
    id: "q-10",
    title: "Tune provider pacing tooltips",
    track: "CUW",
    status: "in_progress",
    priority: "p1",
    prNumber: 1115,
    gateState: "queued",
  },
  {
    id: "q-09",
    title: "Document local model setup",
    track: "CUW",
    status: "in_progress",
    priority: "p1",
  },
  {
    id: "q-20",
    title: "Clean up old demo fixtures",
    track: "MOBILE",
    status: "todo",
    priority: "p2",
  },
];

const SAMPLE_BOOKMARKS: BookmarkItemView[] = [
  {
    id: "b-1",
    title: "Tauri v2 Security Capabilities",
    url: "https://v2.tauri.app/security/capabilities/",
    track: "FW",
    verdict: "build",
    summary: "Reference for tightening IPC command permissions.",
    savedAtEpochS: 1700000500,
    tags: ["tauri", "security", "ipc"],
  },
  {
    id: "b-2",
    title: "Forced Colors Mode Guide",
    url: "http://example.com/a11y/forced-colors?ref=fw#borders",
    track: "CUW",
    verdict: "bookmark",
    summary: "Ensuring borders and outlines survive Windows High Contrast.",
    savedAtEpochS: 1700000400,
    tags: ["a11y", "css"],
  },
  {
    id: "b-3",
    title: "Malicious XSS Payload",
    url: "javascript:alert(1)",
    track: "FW",
    verdict: "bookmark",
    summary: "Must never become an anchor href.",
    savedAtEpochS: 1700000600,
    tags: ["xss", "security"],
  },
];

function expand(node: ReactNode): ReactElement[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") {
    return expand((el.type as (props: unknown) => ReactNode)(el.props));
  }
  return [el, ...expand(el.props.children as ReactNode)];
}

function byProp(tree: ReactElement[], prop: string, value: unknown): ReactElement<Record<string, unknown>> {
  const found = tree.find((el) => (el.props as Record<string, unknown>)[prop] === value);
  if (!found) {
    throw new Error(`Element with ${prop}=${String(value)} not found`);
  }
  return found as ReactElement<Record<string, unknown>>;
}

function buildViewProps(overrides: Partial<QueueBookmarksViewProps> = {}): QueueBookmarksViewProps {
  return {
    queueItems: SAMPLE_QUEUE,
    bookmarks: SAMPLE_BOOKMARKS,
    activeTab: "queue",
    onTabChange: vi.fn(),
    statusFilter: "all",
    onStatusFilterChange: vi.fn(),
    queueTrackFilter: "all",
    onQueueTrackFilterChange: vi.fn(),
    queueQuery: "",
    onQueueQueryChange: vi.fn(),
    bookmarkTrackFilter: "all",
    onBookmarkTrackFilterChange: vi.fn(),
    verdictFilter: "all",
    onVerdictFilterChange: vi.fn(),
    bookmarkQuery: "",
    onBookmarkQueryChange: vi.fn(),
    selectedQueueItemId: null,
    onSelectQueueItem: vi.fn(),
    ...overrides,
  };
}

describe("queueBookmarksModel: isSafeHttpUrl & sanitizeDisplayUrl", () => {
  it("allows valid https:// and http:// URLs", () => {
    expect(isSafeHttpUrl("https://v2.tauri.app/security/capabilities/")).toBe(true);
    expect(isSafeHttpUrl("http://localhost:1420/dashboard?tab=queue#top")).toBe(true);
    expect(isSafeHttpUrl("HTTPS://EXAMPLE.COM/path")).toBe(true);
  });

  it("fails closed on XSS protocols, control chars, whitespace, and empty strings", () => {
    const unsafeUrls = [
      "",
      "   ",
      "javascript:alert(1)",
      "JAVASCRIPT:alert(1)",
      "java\tscript:alert(1)",
      "java\nscript:alert(1)",
      "data:text/html,<script>alert(1)</script>",
      "vbscript:msgbox(1)",
      "file:///C:/Windows/System32/cmd.exe",
      "blob:https://example.com/123",
      "https://example.com/\u0000evil",
      "https://example.com/\r\nSet-Cookie:a=1",
      " https://example.com",
      "https://example.com/path with spaces",
      "https://",
      "https://trusted.example@evil.example",
      "https://user:pass@evil.example/path",
      "https://:secret@evil.example/path",
      "not-a-url",
      "//example.com/protocol-relative",
    ];
    for (const url of unsafeUrls) {
      expect(isSafeHttpUrl(url), `expected unsafe: ${JSON.stringify(url)}`).toBe(false);
    }
  });

  it("strips control characters when sanitizing display URLs", () => {
    expect(sanitizeDisplayUrl("java\tscript:\r\nalert(1)\u0000")).toBe("javascript:alert(1)");
  });
});

describe("queueBookmarksModel: sorting, filtering, and counts", () => {
  it("sorts queue items deterministically by priority, status order, then id asc without mutating input", () => {
    const snapshot = SAMPLE_QUEUE.map((i) => i.id);
    const sorted = sortQueueItems(SAMPLE_QUEUE);
    expect(SAMPLE_QUEUE.map((i) => i.id)).toEqual(snapshot);
    expect(sorted.map((i) => i.id)).toEqual([
      "q-02", // p0, in_progress
      "q-04", // p0, needs_review
      "q-03", // p0, blocked
      "q-01", // p0, todo
      "q-05", // p0, done
      "q-09", // p1, in_progress, id "q-09" < "q-10"
      "q-10", // p1, in_progress
      "q-20", // p2, todo
    ]);
  });

  it("filters queue items by status, track, and case-insensitive search query", () => {
    expect(filterQueueItems(SAMPLE_QUEUE, "in_progress", "all", "").map((i) => i.id)).toEqual([
      "q-02",
      "q-09",
      "q-10",
    ]);
    expect(filterQueueItems(SAMPLE_QUEUE, "all", "cuw", "").map((i) => i.id)).toEqual([
      "q-05",
      "q-09",
      "q-10",
    ]);
    expect(filterQueueItems(SAMPLE_QUEUE, "all", "all", "FLAKY").map((i) => i.id)).toEqual(["q-03"]);
    expect(filterQueueItems(SAMPLE_QUEUE, "all", "all", "PR #1112").map((i) => i.id)).toEqual(["q-02"]);
  });

  it("filters bookmarks by track, verdict, and case-insensitive match on title, summary, tags, and track", () => {
    expect(filterBookmarks(SAMPLE_BOOKMARKS, "all", "build", "").map((b) => b.id)).toEqual(["b-1"]);
    expect(filterBookmarks(SAMPLE_BOOKMARKS, "FW", "bookmark", "").map((b) => b.id)).toEqual(["b-3"]);
    expect(filterBookmarks(SAMPLE_BOOKMARKS, "all", "all", "HIGH CONTRAST").map((b) => b.id)).toEqual(["b-2"]);
    expect(filterBookmarks(SAMPLE_BOOKMARKS, "all", "all", "IPC").map((b) => b.id)).toEqual(["b-1"]);
    expect(filterBookmarks(SAMPLE_BOOKMARKS, "all", "all", "cuw").map((b) => b.id)).toEqual(["b-2"]);
  });

  it("summarizes queue counts accurately", () => {
    expect(summarizeQueueCounts(SAMPLE_QUEUE)).toEqual({
      total: 8,
      inProgress: 3,
      needsReview: 1,
      blocked: 1,
      todo: 2,
      done: 1,
    });
    expect(summarizeQueueCounts([])).toEqual({
      total: 0,
      inProgress: 0,
      needsReview: 0,
      blocked: 0,
      todo: 0,
      done: 0,
    });
  });

  it("extracts sorted unique tracks", () => {
    expect(extractUniqueTracks(SAMPLE_QUEUE)).toEqual(["CUW", "FW", "MOBILE"]);
  });
});

describe("QueueBookmarksPanel rendering (renderToStaticMarkup)", () => {
  it("renders accessible region, tablist with live counts, summary strip, and sorted queue items", () => {
    const html = renderToStaticMarkup(
      <QueueBookmarksPanel queueItems={SAMPLE_QUEUE} bookmarks={SAMPLE_BOOKMARKS} />,
    );
    expect(html).toContain('role="region"');
    expect(html).toContain('aria-label="Queue and bookmarks"');
    expect(html).toContain('role="tablist"');
    expect(html).toContain('aria-selected="true"');
    expect(html).toContain("Queue (8)");
    expect(html).toContain("Bookmarks (3)");

    // Summary strip labels
    expect(html).toContain("In Progress");
    expect(html).toContain("Needs Review");
    expect(html).toContain("Blocked");
    expect(html).toContain("To-Do");
    expect(html).toContain("Done");

    // Priority, track, PR #N, and gate state badges
    expect(html).toContain("P0");
    expect(html).toContain("PR #1112");
    expect(html).toContain("CORE Running");
    expect(html).toContain("CORE Failed");
    expect(html).toContain("CORE Queued");
    expect(html).toContain("CORE Passed");

    // Deterministic order in DOM: q-02 before q-04 before q-03 before q-01 before q-05
    const idx2 = html.indexOf('data-queue-item="q-02"');
    const idx4 = html.indexOf('data-queue-item="q-04"');
    const idx3 = html.indexOf('data-queue-item="q-03"');
    const idx1 = html.indexOf('data-queue-item="q-01"');
    const idx5 = html.indexOf('data-queue-item="q-05"');
    expect(idx2).toBeGreaterThan(-1);
    expect(idx2).toBeLessThan(idx4);
    expect(idx4).toBeLessThan(idx3);
    expect(idx3).toBeLessThan(idx1);
    expect(idx1).toBeLessThan(idx5);
  });

  it("renders Bookmarks view with safe links and never renders javascript: URLs as href", () => {
    const html = renderToStaticMarkup(
      <QueueBookmarksPanel
        queueItems={SAMPLE_QUEUE}
        bookmarks={SAMPLE_BOOKMARKS}
        initialTab="bookmarks"
      />,
    );
    expect(html).toContain('id="qb-panel-bookmarks"');
    expect(html).toContain('role="tabpanel"');
    expect(html).toContain('data-verdict-filter="build"');
    expect(html).toContain('data-verdict-filter="bookmark"');

    // Safe https and http links rendered with rel="noopener noreferrer"
    expect(html).toContain('href="https://v2.tauri.app/security/capabilities/"');
    expect(html).toContain('rel="noopener noreferrer"');
    expect(html).toContain('href="http://example.com/a11y/forced-colors?ref=fw#borders"');

    // XSS payload MUST NOT appear in any href attribute
    expect(html).not.toContain('href="javascript:');
    expect(html).not.toMatch(/href\s*=\s*"[^"]*javascript:/i);
    expect(html).toContain('data-unsafe-url="true"');
    expect(html).toContain("Blocked URL");
    expect(html).toContain("javascript:alert(1)");

    // Verdict, summary, and tags
    expect(html).toContain("Build");
    expect(html).toContain("Reference for tightening IPC command permissions.");
    expect(html).toContain("#tauri");
    expect(html).toContain("#security");
  });

  it("renders empty states for both Queue and Bookmarks views", () => {
    const emptyQueueHtml = renderToStaticMarkup(
      <QueueBookmarksPanel queueItems={[]} bookmarks={[]} initialTab="queue" />,
    );
    expect(emptyQueueHtml).toContain('role="status"');
    expect(emptyQueueHtml).toContain("No queue items yet.");

    const noMatchQueueHtml = renderToStaticMarkup(
      <QueueBookmarksPanel
        queueItems={SAMPLE_QUEUE}
        bookmarks={SAMPLE_BOOKMARKS}
        initialTab="queue"
        initialQueueQuery="nonexistent-xyz"
      />,
    );
    expect(noMatchQueueHtml).toContain("No queue items match the current filters.");

    const emptyBookmarksHtml = renderToStaticMarkup(
      <QueueBookmarksPanel queueItems={[]} bookmarks={[]} initialTab="bookmarks" />,
    );
    expect(emptyBookmarksHtml).toContain("No bookmarks saved yet.");

    const noMatchBookmarksHtml = renderToStaticMarkup(
      <QueueBookmarksPanel
        queueItems={SAMPLE_QUEUE}
        bookmarks={SAMPLE_BOOKMARKS}
        initialTab="bookmarks"
        initialBookmarkQuery="nonexistent-xyz"
      />,
    );
    expect(noMatchBookmarksHtml).toContain("No bookmarks match the current filters.");
  });

  it("uses forced-colors safe explicit borders, outlines, and non-color-only state markers", () => {
    const html = renderToStaticMarkup(
      <QueueBookmarksPanel
        queueItems={SAMPLE_QUEUE}
        bookmarks={SAMPLE_BOOKMARKS}
        selectedQueueItemId="q-02"
      />,
    );
    expect(html).toContain('data-forced-colors-safe="true"');
    expect(html).toContain("border:2px solid currentColor");
    expect(html).toContain("border:1px solid currentColor");
    expect(html).toContain("outline-offset:2px");
    // Explicit ARIA pressed state on the selected queue item
    expect(html).toMatch(/data-queue-item="q-02"[^>]*aria-pressed="true"/);
  });
});

describe("QueueBookmarksView interaction handlers", () => {
  it("switches tabs via click and keyboard navigation", () => {
    const props = buildViewProps({ activeTab: "queue" });
    const tree = expand(<QueueBookmarksView {...props} />);

    (byProp(tree, "data-tab", "bookmarks").props.onClick as () => void)();
    expect(props.onTabChange).toHaveBeenCalledWith("bookmarks");

    const tablist = byProp(tree, "role", "tablist");
    const preventDefault = vi.fn();
    (tablist.props.onKeyDown as (e: unknown) => void)({ key: "ArrowRight", preventDefault });
    expect(preventDefault).toHaveBeenCalled();
    expect(props.onTabChange).toHaveBeenLastCalledWith("bookmarks");

    expect(nextQueueBookmarksTab("ArrowLeft", "bookmarks")).toBe("queue");
    expect(nextQueueBookmarksTab("Home", "bookmarks")).toBe("queue");
    expect(nextQueueBookmarksTab("End", "queue")).toBe("bookmarks");
    expect(nextQueueBookmarksTab("a", "queue")).toBeNull();
  });

  it("moves document.activeElement to the newly selected tab button on ArrowRight and ArrowLeft", () => {
    const makeFakeTab = (id: string) => {
      const btn = {
        id,
        focus: vi.fn(() => {
          fakeDocument.activeElement = btn;
        }),
      };
      return btn;
    };

    const queueTab = makeFakeTab("qb-tab-queue");
    const bookmarksTab = makeFakeTab("qb-tab-bookmarks");
    const tabsById: Record<string, ReturnType<typeof makeFakeTab>> = {
      "qb-tab-queue": queueTab,
      "qb-tab-bookmarks": bookmarksTab,
    };

    const fakeDocument = {
      activeElement: queueTab as ReturnType<typeof makeFakeTab> | null,
      getElementById: (id: string) => tabsById[id] ?? null,
    };

    vi.stubGlobal("document", fakeDocument);
    try {
      // Starting on Queue tab: ArrowRight selects and focuses Bookmarks tab
      const queueProps = buildViewProps({ activeTab: "queue" });
      const queueTree = expand(<QueueBookmarksView {...queueProps} />);
      const queueTablist = byProp(queueTree, "role", "tablist");
      const preventRight = vi.fn();
      (queueTablist.props.onKeyDown as (e: unknown) => void)({
        key: "ArrowRight",
        preventDefault: preventRight,
      });

      expect(preventRight).toHaveBeenCalledTimes(1);
      expect(queueProps.onTabChange).toHaveBeenCalledWith("bookmarks");
      expect(bookmarksTab.focus).toHaveBeenCalledTimes(1);
      expect(document.activeElement).toBe(bookmarksTab);

      // Now on Bookmarks tab: ArrowLeft selects and focuses Queue tab
      const bookmarksProps = buildViewProps({ activeTab: "bookmarks" });
      const bookmarksTree = expand(<QueueBookmarksView {...bookmarksProps} />);
      const bookmarksTablist = byProp(bookmarksTree, "role", "tablist");
      const preventLeft = vi.fn();
      (bookmarksTablist.props.onKeyDown as (e: unknown) => void)({
        key: "ArrowLeft",
        preventDefault: preventLeft,
      });

      expect(preventLeft).toHaveBeenCalledTimes(1);
      expect(bookmarksProps.onTabChange).toHaveBeenCalledWith("queue");
      expect(queueTab.focus).toHaveBeenCalledTimes(1);
      expect(document.activeElement).toBe(queueTab);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("fires queue status filter, track filter, search, and onSelectQueueItem callbacks", () => {
    const props = buildViewProps({ activeTab: "queue" });
    const tree = expand(<QueueBookmarksView {...props} />);

    (byProp(tree, "data-status-filter", "blocked").props.onClick as () => void)();
    expect(props.onStatusFilterChange).toHaveBeenCalledWith("blocked");

    (byProp(tree, "data-queue-track-filter", "FW").props.onClick as () => void)();
    expect(props.onQueueTrackFilterChange).toHaveBeenCalledWith("FW");

    const searchInput = byProp(tree, "aria-label", "Filter queue items");
    (searchInput.props.onChange as (e: { target: { value: string } }) => void)({
      target: { value: "flaky" },
    });
    expect(props.onQueueQueryChange).toHaveBeenCalledWith("flaky");

    (byProp(tree, "data-queue-item", "q-02").props.onClick as () => void)();
    expect(props.onSelectQueueItem).toHaveBeenCalledWith(
      expect.objectContaining({ id: "q-02", prNumber: 1112 }),
    );
  });

  it("fires bookmark verdict filter, track filter, and search callbacks", () => {
    const props = buildViewProps({ activeTab: "bookmarks" });
    const tree = expand(<QueueBookmarksView {...props} />);

    (byProp(tree, "data-verdict-filter", "build").props.onClick as () => void)();
    expect(props.onVerdictFilterChange).toHaveBeenCalledWith("build");

    (byProp(tree, "data-bookmark-track-filter", "CUW").props.onClick as () => void)();
    expect(props.onBookmarkTrackFilterChange).toHaveBeenCalledWith("CUW");

    const searchInput = byProp(tree, "aria-label", "Filter bookmarks");
    (searchInput.props.onChange as (e: { target: { value: string } }) => void)({
      target: { value: "tauri" },
    });
    expect(props.onBookmarkQueryChange).toHaveBeenCalledWith("tauri");
  });
});
