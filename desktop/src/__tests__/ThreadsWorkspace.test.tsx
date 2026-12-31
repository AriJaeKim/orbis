import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import {
  DEFAULT_THREADS_DRAWER_ID,
  ThreadsToggleButton,
  ThreadsWorkspaceDrawer,
} from "../ThreadsWorkspace";
import {
  THREAD_STATUS_META,
  filterThreads,
  formatRelativeAge,
  fromDaemonDelegateRun,
  fromDaemonThreadSummary,
  fromDaemonThreads,
  groupThreadsByParent,
  summarizeThreadsBadge,
  type ThreadRunState,
  type ThreadSummaryView,
} from "../threadsWorkspaceModel";

const NOW = 1_765_000_000;

function makeThread(overrides: Partial<ThreadSummaryView> & { id: string }): ThreadSummaryView {
  return {
    title: `Thread ${overrides.id}`,
    provider: "claude",
    model: "claude-opus-4-6",
    createdAtEpochS: NOW - 3_600,
    updatedAtEpochS: NOW - 120,
    messageCount: 4,
    runState: "idle",
    parentThreadId: null,
    unreadCount: 0,
    ...overrides,
  };
}

/** Expand hook-free React elements so event handlers can be invoked in node tests without a DOM. */
function expand(node: ReactNode): ReactElement[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") {
    return expand((el.type as (props: unknown) => ReactNode)(el.props));
  }
  return [el, ...expand(el.props.children as ReactNode)];
}

function byProp(tree: ReactElement[], prop: string, value: string): ReactElement<Record<string, unknown>> {
  const match = tree.find((el) => el.props[prop] === value);
  if (!match) {
    throw new Error(`No element found with ${prop}="${value}"`);
  }
  return match;
}

describe("groupThreadsByParent", () => {
  it("sorts top-level threads by updatedAtEpochS desc then id asc and nests children deterministically", () => {
    const threads: ThreadSummaryView[] = [
      makeThread({ id: "t-b", updatedAtEpochS: NOW - 100 }),
      makeThread({ id: "t-a", updatedAtEpochS: NOW - 100 }),
      makeThread({ id: "t-newest", updatedAtEpochS: NOW - 10 }),
      makeThread({ id: "c-2", parentThreadId: "t-newest", updatedAtEpochS: NOW - 20 }),
      makeThread({ id: "c-1", parentThreadId: "t-newest", updatedAtEpochS: NOW - 20 }),
      makeThread({ id: "c-3", parentThreadId: "t-newest", updatedAtEpochS: NOW - 5 }),
    ];

    const groups = groupThreadsByParent(threads);
    expect(groups.map((g) => g.thread.id)).toEqual(["t-newest", "t-a", "t-b"]);
    expect(groups[0].children.map((c) => c.id)).toEqual(["c-3", "c-1", "c-2"]);
    expect(groups[1].children).toEqual([]);
  });

  it("promotes orphan children, self-parented threads, and cycles to top-level so nothing disappears", () => {
    const threads: ThreadSummaryView[] = [
      makeThread({ id: "orphan", parentThreadId: "missing-parent", updatedAtEpochS: NOW - 30 }),
      makeThread({ id: "self", parentThreadId: "self", updatedAtEpochS: NOW - 40 }),
      makeThread({ id: "cyc-a", parentThreadId: "cyc-b", updatedAtEpochS: NOW - 50 }),
      makeThread({ id: "cyc-b", parentThreadId: "cyc-a", updatedAtEpochS: NOW - 60 }),
    ];

    const groups = groupThreadsByParent(threads);
    expect(groups.map((g) => g.thread.id)).toEqual(["orphan", "self", "cyc-a", "cyc-b"]);
    expect(groups.every((g) => g.children.length === 0)).toBe(true);
  });

  it("attaches grandchildren to their top-level ancestor instead of dropping them", () => {
    const threads: ThreadSummaryView[] = [
      makeThread({ id: "root", updatedAtEpochS: NOW - 100 }),
      makeThread({ id: "child", parentThreadId: "root", updatedAtEpochS: NOW - 50 }),
      makeThread({ id: "grandchild", parentThreadId: "child", updatedAtEpochS: NOW - 10 }),
    ];

    const groups = groupThreadsByParent(threads);
    expect(groups).toHaveLength(1);
    expect(groups[0].thread.id).toBe("root");
    expect(groups[0].children.map((c) => c.id)).toEqual(["grandchild", "child"]);
  });
});

describe("filterThreads", () => {
  const sample: ThreadSummaryView[] = [
    makeThread({ id: "w", title: "Build Runner", provider: "codex", model: "gpt-5.4", runState: "working", category: "ci" }),
    makeThread({ id: "wait", title: "Review PR", provider: "claude", model: "claude-opus-4-6", runState: "waiting", category: "review" }),
    makeThread({ id: "done", title: "Deploy Notes", provider: "gemini", model: "gemini-2.5-pro", runState: "completed", category: "release" }),
    makeThread({ id: "fail", title: "Broken Hook", provider: "claude", model: "claude-sonnet-4-6", runState: "failed" }),
    makeThread({ id: "idle", title: "Scratchpad", provider: "openrouter", model: "deepseek-r1", runState: "idle" }),
  ];

  it("filters by all, active (working/waiting), and completed", () => {
    expect(filterThreads(sample, "all", "").map((t) => t.id)).toEqual(["w", "wait", "done", "fail", "idle"]);
    expect(filterThreads(sample, "active", "").map((t) => t.id)).toEqual(["w", "wait"]);
    expect(filterThreads(sample, "completed", "").map((t) => t.id)).toEqual(["done"]);
  });

  it("matches case-insensitive substrings across title, provider, model, and category", () => {
    expect(filterThreads(sample, "all", "RUNNER").map((t) => t.id)).toEqual(["w"]);
    expect(filterThreads(sample, "all", "GeMiNi").map((t) => t.id)).toEqual(["done"]);
    expect(filterThreads(sample, "all", "opus-4-6").map((t) => t.id)).toEqual(["wait"]);
    expect(filterThreads(sample, "all", "REL").map((t) => t.id)).toEqual(["done"]);
    expect(filterThreads(sample, "active", "codex").map((t) => t.id)).toEqual(["w"]);
    expect(filterThreads(sample, "completed", "codex")).toEqual([]);
  });
});

describe("summarizeThreadsBadge", () => {
  it("computes total, workingCount, and unreadCount while clamping invalid unread values", () => {
    const threads: ThreadSummaryView[] = [
      makeThread({ id: "1", runState: "working", unreadCount: 2 }),
      makeThread({ id: "2", runState: "working", unreadCount: 3 }),
      makeThread({ id: "3", runState: "waiting", unreadCount: 1 }),
      makeThread({ id: "4", runState: "completed", unreadCount: -5 }),
      makeThread({ id: "5", runState: "idle", unreadCount: Number.NaN }),
    ];

    expect(summarizeThreadsBadge(threads)).toEqual({
      total: 5,
      workingCount: 2,
      unreadCount: 6,
    });
    expect(summarizeThreadsBadge([])).toEqual({
      total: 0,
      workingCount: 0,
      unreadCount: 0,
    });
  });
});

describe("formatRelativeAge", () => {
  it("formats valid elapsed seconds, minutes, hours, and days", () => {
    expect(formatRelativeAge(NOW, NOW)).toBe("0s");
    expect(formatRelativeAge(NOW, NOW - 45)).toBe("45s");
    expect(formatRelativeAge(NOW, NOW - 125)).toBe("2m");
    expect(formatRelativeAge(NOW, NOW - 7_200)).toBe("2h");
    expect(formatRelativeAge(NOW, NOW - 172_800)).toBe("2d");
  });

  it("fails closed to Unknown on invalid, non-finite, non-positive, or future timestamps (never 0s)", () => {
    const invalidCases: Array<[number, number]> = [
      [NOW, Number.NaN],
      [Number.NaN, NOW],
      [NOW, Number.POSITIVE_INFINITY],
      [NOW, Number.NEGATIVE_INFINITY],
      [NOW, 0],
      [NOW, -100],
      [0, NOW - 10],
      [NOW, NOW + 1],
      [NOW, NOW + 3_600],
    ];
    for (const [nowS, updatedS] of invalidCases) {
      const result = formatRelativeAge(nowS, updatedS);
      expect(result).toBe("Unknown");
      expect(result).not.toBe("0s");
    }
  });
});

describe("fromDaemonThreadSummary", () => {
  it("adapts fw-daemon summary payloads and fails closed on malformed timestamps", () => {
    const valid = fromDaemonThreadSummary({
      id: "thr_1",
      title: "Daemon Thread",
      provider: "claude",
      model: "claude-opus-4-6",
      created_at: "2026-12-06T12:00:00Z",
      updated_at: "2026-12-06T12:05:00Z",
      message_count: 7,
      run_state: "working",
      parent_thread_id: "thr_0",
      unread_count: 2,
      category: "ops",
    });
    expect(valid).not.toBeNull();
    expect(valid!.id).toBe("thr_1");
    expect(valid!.messageCount).toBe(7);
    expect(valid!.runState).toBe("working");
    expect(valid!.parentThreadId).toBe("thr_0");
    expect(valid!.unreadCount).toBe(2);
    expect(valid!.category).toBe("ops");
    expect(Number.isFinite(valid!.updatedAtEpochS)).toBe(true);

    const badTs = fromDaemonThreadSummary({
      id: "thr_bad",
      title: "Bad Timestamp",
      provider: "codex",
      model: "gpt-5.4",
      created_at: "not-a-date",
      updated_at: "",
      message_count: 1,
    });
    expect(badTs).not.toBeNull();
    expect(formatRelativeAge(NOW, badTs!.updatedAtEpochS)).toBe("Unknown");
  });

  it("derives messageCount from real fw-daemon GET /v1/threads messages[] and preserves null when count is unknown", () => {
    const withMessages = fromDaemonThreadSummary({
      id: "thr_real",
      title: "Real Daemon Thread",
      provider: "claude",
      model: "claude-opus-4-6",
      created_at: "2026-12-06T12:00:00Z",
      updated_at: "2026-12-06T12:05:00Z",
      messages: [
        { id: "m1", role: "user", content: "hi", created_at: "2026-12-06T12:00:00Z" },
        { id: "m2", role: "assistant", content: "hello", created_at: "2026-12-06T12:01:00Z" },
      ],
    });
    expect(withMessages).not.toBeNull();
    expect(withMessages!.messageCount).toBe(2);

    const emptyMessages = fromDaemonThreadSummary({
      id: "thr_empty",
      title: "Empty Thread",
      provider: "claude",
      model: "claude-opus-4-6",
      created_at: "2026-12-06T12:00:00Z",
      updated_at: "2026-12-06T12:05:00Z",
      messages: [],
    });
    expect(emptyMessages!.messageCount).toBe(0);

    const missingCount = fromDaemonThreadSummary({
      id: "thr_unknown_count",
      title: "No Count Field",
      provider: "claude",
      model: "claude-opus-4-6",
      created_at: "2026-12-06T12:00:00Z",
      updated_at: "2026-12-06T12:05:00Z",
    });
    expect(missingCount!.messageCount).toBeNull();

    const invalidCount = fromDaemonThreadSummary({
      id: "thr_bad_count",
      title: "Bad Count Field",
      provider: "claude",
      model: "claude-opus-4-6",
      created_at: "2026-12-06T12:00:00Z",
      updated_at: "2026-12-06T12:05:00Z",
      message_count: Number.NaN,
    });
    expect(invalidCount!.messageCount).toBeNull();
  });

  it("supports real daemon delegate states (starting, cancelled, running, completed, failed, idle) without collapsing starting/cancelled to idle", () => {
    const starting = fromDaemonThreadSummary({ id: "s1", state: "starting" });
    const cancelled = fromDaemonThreadSummary({ id: "s2", state: "cancelled" });
    const running = fromDaemonThreadSummary({ id: "s3", state: "running" });
    const completed = fromDaemonThreadSummary({ id: "s4", run_state: "completed" });
    const failed = fromDaemonThreadSummary({ id: "s5", run_state: "failed" });
    const idle = fromDaemonThreadSummary({ id: "s6", run_state: "idle" });

    expect(starting!.runState).toBe("starting");
    expect(cancelled!.runState).toBe("cancelled");
    expect(running!.runState).toBe("working");
    expect(completed!.runState).toBe("completed");
    expect(failed!.runState).toBe("failed");
    expect(idle!.runState).toBe("idle");

    const all = [starting!, cancelled!, running!, completed!, failed!, idle!];
    expect(filterThreads(all, "active").map((t) => t.id)).toEqual(["s1", "s3"]);
    expect(summarizeThreadsBadge(all).workingCount).toBe(2);
  });

  it("drops records without valid string id and safely defaults non-string title/provider/model so search and render never throw", () => {
    expect(fromDaemonThreadSummary(null)).toBeNull();
    expect(fromDaemonThreadSummary("not-an-object")).toBeNull();
    expect(fromDaemonThreadSummary({ id: "" })).toBeNull();
    expect(fromDaemonThreadSummary({ id: "   " })).toBeNull();
    expect(fromDaemonThreadSummary({ id: 123 })).toBeNull();
    expect(fromDaemonThreadSummary({ id: { nested: true } })).toBeNull();

    const malformed = fromDaemonThreadSummary({
      id: "thr_malformed",
      title: null,
      provider: 42,
      model: { name: "bad" },
      category: ["invalid"],
      created_at: null,
      updated_at: undefined,
    });
    expect(malformed).not.toBeNull();
    expect(malformed!.title).toBe("Untitled thread");
    expect(malformed!.provider).toBe("Unknown");
    expect(malformed!.model).toBe("Unknown");
    expect(malformed!.category).toBeUndefined();
    expect(malformed!.messageCount).toBeNull();

    expect(() => filterThreads([malformed!], "all", "untitled")).not.toThrow();
    expect(filterThreads([malformed!], "all", "untitled").map((t) => t.id)).toEqual(["thr_malformed"]);

    const html = renderToStaticMarkup(
      <ThreadsWorkspaceDrawer
        threads={[malformed!]}
        selectedThreadId={null}
        nowEpochS={NOW}
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );
    expect(html).toContain("Untitled thread");
    expect(html).toContain("Unknown / Unknown");
    expect(html).toContain("Unknown msgs");
    expect(html).not.toContain("0 msgs");
  });

  it("merges optional delegate lineage records when parent_thread_id is absent and deduplicates thread IDs", () => {
    const adapted = fromDaemonThreads(
      [
        {
          id: "thr_parent",
          title: "Older Parent Snapshot",
          provider: "claude",
          model: "claude-opus-4-6",
          created_at: "2026-12-06T12:00:00Z",
          updated_at: "2026-12-06T12:01:00Z",
          messages: [{ id: "m1", role: "user", content: "go", created_at: "2026-12-06T12:00:00Z" }],
        },
        {
          id: "thr_parent",
          title: "Latest Parent Snapshot",
          provider: "claude",
          model: "claude-opus-4-6",
          created_at: "2026-12-06T12:00:00Z",
          updated_at: "2026-12-06T12:05:00Z",
          messages: [
            { id: "m1", role: "user", content: "go", created_at: "2026-12-06T12:00:00Z" },
            { id: "m2", role: "assistant", content: "done", created_at: "2026-12-06T12:05:00Z" },
          ],
        },
        { id: null, title: "Dropped" },
      ],
      [
        {
          id: "del_child",
          parent_thread_id: "thr_parent",
          provider: "gemini",
          model: "gemini-2.5-pro",
          state: "starting",
          summary: "Verify adapter",
          updated_at: "2026-12-06T12:06:00Z",
        },
      ],
    );

    expect(adapted).toHaveLength(2);
    const groups = groupThreadsByParent(adapted);
    expect(groups).toHaveLength(1);
    expect(groups[0].thread.id).toBe("thr_parent");
    expect(groups[0].thread.title).toBe("Latest Parent Snapshot");
    expect(groups[0].thread.messageCount).toBe(2);
    expect(groups[0].children).toHaveLength(1);
    expect(groups[0].children[0].id).toBe("del_child");
    expect(groups[0].children[0].runState).toBe("starting");
    expect(groups[0].children[0].messageCount).toBeNull();

    const standaloneDelegate = fromDaemonDelegateRun({
      id: "del_cancel",
      parent_thread_id: "thr_parent",
      provider: "codex",
      model: "gpt-5.4",
      state: "cancelled",
      updated_at: "2026-12-06T12:07:00Z",
    });
    expect(standaloneDelegate!.runState).toBe("cancelled");
    expect(standaloneDelegate!.messageCount).toBeNull();
  });

  it("deduplicates duplicate root and child IDs in groupThreadsByParent with zero duplicate React keys", () => {
    const dupes: ThreadSummaryView[] = [
      makeThread({ id: "root", title: "Old Root", updatedAtEpochS: NOW - 200 }),
      makeThread({ id: "root", title: "New Root", updatedAtEpochS: NOW - 100 }),
      makeThread({ id: "child", parentThreadId: "root", title: "Old Child", updatedAtEpochS: NOW - 90 }),
      makeThread({ id: "child", parentThreadId: "root", title: "New Child", updatedAtEpochS: NOW - 10 }),
    ];

    const groups = groupThreadsByParent(dupes);
    expect(groups).toHaveLength(1);
    expect(groups[0].thread.title).toBe("New Root");
    expect(groups[0].children).toHaveLength(1);
    expect(groups[0].children[0].title).toBe("New Child");
  });
});

describe("ThreadsToggleButton", () => {
  const threads: ThreadSummaryView[] = [
    makeThread({ id: "a", runState: "working", unreadCount: 2 }),
    makeThread({ id: "b", runState: "completed", unreadCount: 1 }),
  ];

  it("renders aria-expanded, aria-controls, live working/unread badges, and forced-colors border", () => {
    const closedHtml = renderToStaticMarkup(
      <ThreadsToggleButton open={false} threads={threads} onToggle={() => undefined} />,
    );
    expect(closedHtml).toContain('aria-expanded="false"');
    expect(closedHtml).toContain(`aria-controls="${DEFAULT_THREADS_DRAWER_ID}"`);
    expect(closedHtml).toContain("2");
    expect(closedHtml).toContain("1 working");
    expect(closedHtml).toContain("3 unread");
    expect(closedHtml).toContain("border:");

    const openHtml = renderToStaticMarkup(
      <ThreadsToggleButton open={true} controlsId="custom-drawer" threads={[]} onToggle={() => undefined} />,
    );
    expect(openHtml).toContain('aria-expanded="true"');
    expect(openHtml).toContain('aria-controls="custom-drawer"');
    expect(openHtml).not.toContain("working");
    expect(openHtml).not.toContain("unread");
  });

  it("invokes onToggle when clicked", () => {
    const onToggle = vi.fn();
    const tree = expand(<ThreadsToggleButton open={false} threads={threads} onToggle={onToggle} />);
    const btn = byProp(tree, "data-threads-toggle", "true");
    (btn.props.onClick as () => void)();
    expect(onToggle).toHaveBeenCalledTimes(1);
  });
});

describe("ThreadsWorkspaceDrawer", () => {
  const threads: ThreadSummaryView[] = [
    makeThread({
      id: "root-1",
      title: "Fleet Watch Desktop",
      provider: "claude",
      model: "claude-opus-4-6",
      updatedAtEpochS: NOW - 90,
      messageCount: 12,
      runState: "working",
      unreadCount: 3,
      category: "desktop",
    }),
    makeThread({
      id: "child-1",
      title: "Threads Drawer Delegate",
      provider: "gemini",
      model: "gemini-2.5-pro",
      updatedAtEpochS: NOW - 30,
      messageCount: 1,
      runState: "waiting",
      parentThreadId: "root-1",
      unreadCount: 1,
    }),
    makeThread({
      id: "root-2",
      title: "Release Checklist",
      provider: "codex",
      model: "gpt-5.4",
      updatedAtEpochS: NOW - 7_200,
      messageCount: 5,
      runState: "completed",
      unreadCount: 0,
    }),
  ];

  it("renders region landmark, filter pills, nested children, status symbol+label, metadata, and aria-current", () => {
    const html = renderToStaticMarkup(
      <ThreadsWorkspaceDrawer
        threads={threads}
        selectedThreadId="child-1"
        nowEpochS={NOW}
        filter="all"
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );

    expect(html).toContain('role="region"');
    expect(html).toContain('aria-label="Threads workspace"');
    expect(html).toContain('data-filter="all"');
    expect(html).toContain('aria-pressed="true"');
    expect(html).toContain('data-filter="active"');
    expect(html).toContain('data-filter="completed"');
    expect(html).toContain("+ New Thread");

    // Top-level and nested child list
    expect(html).toContain('data-thread-id="root-1"');
    expect(html).toContain('data-thread-level="root"');
    expect(html).toContain('data-child-list-for="root-1"');
    expect(html).toContain('data-thread-id="child-1"');
    expect(html).toContain('data-thread-level="child"');

    // Non-color-only status symbol + label
    expect(html).toContain(THREAD_STATUS_META.working.symbol);
    expect(html).toContain(THREAD_STATUS_META.working.label);
    expect(html).toContain(THREAD_STATUS_META.waiting.symbol);
    expect(html).toContain(THREAD_STATUS_META.waiting.label);
    expect(html).toContain(THREAD_STATUS_META.completed.symbol);
    expect(html).toContain(THREAD_STATUS_META.completed.label);

    // Provider/model pill, message count, relative age, unread pill
    expect(html).toContain("claude / claude-opus-4-6");
    expect(html).toContain("gemini / gemini-2.5-pro");
    expect(html).toContain("12 msgs");
    expect(html).toContain("1 msg");
    expect(html).toContain("1m");
    expect(html).toContain("30s");
    expect(html).toContain("2h");
    expect(html).toContain('data-unread-count="3">3<span class="sr-only"> unread</span>');
    expect(html).toContain('data-unread-count="1">1<span class="sr-only"> unread</span>');

    // Selected state
    expect(html).toMatch(/aria-current="true"[^>]*data-thread-id="child-1"/);
  });

  it("renders an empty state when no threads exist or none match the filter", () => {
    const noThreadsHtml = renderToStaticMarkup(
      <ThreadsWorkspaceDrawer
        threads={[]}
        selectedThreadId={null}
        nowEpochS={NOW}
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );
    expect(noThreadsHtml).toContain('data-empty="true"');
    expect(noThreadsHtml).toContain("No threads yet.");

    const noMatchHtml = renderToStaticMarkup(
      <ThreadsWorkspaceDrawer
        threads={threads}
        selectedThreadId={null}
        nowEpochS={NOW}
        filter="completed"
        searchQuery="nonexistent"
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );
    expect(noMatchHtml).toContain('data-empty="true"');
    expect(noMatchHtml).toContain("No threads match your current filter.");
  });

  it("renders nothing when collapsed (open=false)", () => {
    const html = renderToStaticMarkup(
      <ThreadsWorkspaceDrawer
        open={false}
        threads={threads}
        selectedThreadId={null}
        nowEpochS={NOW}
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );
    expect(html).toBe("");
  });

  it("invokes onSelectThread, onCreateThread, onFilterChange, and onSearchChange callbacks", () => {
    const onSelectThread = vi.fn();
    const onCreateThread = vi.fn();
    const onFilterChange = vi.fn();
    const onSearchChange = vi.fn();

    const tree = expand(
      <ThreadsWorkspaceDrawer
        threads={threads}
        selectedThreadId="root-1"
        nowEpochS={NOW}
        filter="all"
        searchQuery=""
        onSelectThread={onSelectThread}
        onCreateThread={onCreateThread}
        onFilterChange={onFilterChange}
        onSearchChange={onSearchChange}
      />,
    );

    (byProp(tree, "data-action", "new-thread").props.onClick as () => void)();
    expect(onCreateThread).toHaveBeenCalledTimes(1);

    (byProp(tree, "data-thread-id", "child-1").props.onClick as () => void)();
    expect(onSelectThread).toHaveBeenCalledWith("child-1");

    (byProp(tree, "data-filter", "active").props.onClick as () => void)();
    expect(onFilterChange).toHaveBeenCalledWith("active");

    const searchInput = byProp(tree, "aria-label", "Search threads");
    (searchInput.props.onChange as (e: { target: { value: string } }) => void)({
      target: { value: "gemini" },
    });
    expect(onSearchChange).toHaveBeenCalledWith("gemini");
  });

  it("renders Unknown msgs for null messageCount, starting/cancelled statuses, and falls back safely on unknown runState", () => {
    const edgeThreads: ThreadSummaryView[] = [
      makeThread({ id: "t-start", title: "Starting Run", runState: "starting", messageCount: null }),
      makeThread({ id: "t-cancel", title: "Cancelled Run", runState: "cancelled", messageCount: null }),
      makeThread({
        id: "t-bogus",
        title: "Unknown State Run",
        runState: "unexpected_state" as ThreadRunState,
        messageCount: null,
      }),
    ];

    const html = renderToStaticMarkup(
      <ThreadsWorkspaceDrawer
        threads={edgeThreads}
        selectedThreadId={null}
        nowEpochS={NOW}
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );

    expect(html).toContain(THREAD_STATUS_META.starting.symbol);
    expect(html).toContain(THREAD_STATUS_META.starting.label);
    expect(html).toContain(THREAD_STATUS_META.cancelled.symbol);
    expect(html).toContain(THREAD_STATUS_META.cancelled.label);
    expect(html).toContain(THREAD_STATUS_META.idle.symbol);
    expect(html).toContain(THREAD_STATUS_META.idle.label);
    expect(html).toContain('data-message-count="unknown"');
    expect(html).toContain("Unknown msgs");
    expect(html).not.toContain("0 msgs");
  });
});
