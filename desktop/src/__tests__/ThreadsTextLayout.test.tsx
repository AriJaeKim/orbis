// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ThreadsWorkspaceDrawer } from "../ThreadsWorkspace";
import { ThreadDensityToggle } from "../ThreadDensityToggle";
import {
  DEFAULT_THREAD_DENSITY,
  THREAD_CUSTOM_LAYOUT_STORAGE_KEY,
  THREAD_DENSITY_STORAGE_KEY,
  loadCustomThreadLayout,
  loadThreadDensity,
  nextThreadFocusIndex,
  parseCustomThreadLayout,
  parseThreadDensity,
  saveCustomThreadLayout,
  saveThreadDensity,
  useThreadDensity,
} from "../threadDensity";
import { LiveChatDensityView } from "../components/live-chat/LiveChatDensityFrame";
import { OrchestratorPageView } from "../components/orchestrator-page/OrchestratorPage";
import { activityPreview } from "../components/orchestrator-page/DelegateActivityRow";
import type { ThreadSummaryView } from "../threadsWorkspaceModel";

const NOW = 1_765_000_000;

function thread(id: string, extra: Partial<ThreadSummaryView> = {}): ThreadSummaryView {
  return {
    id, title: `Thread ${id}`, provider: "claude", model: "opus", createdAtEpochS: NOW - 3_600,
    updatedAtEpochS: NOW - 90, messageCount: 2, runState: "idle", parentThreadId: null, unreadCount: 0, ...extra,
  };
}

const threads = [
  thread("a", { runState: "working", unreadCount: 2, updatedAtEpochS: NOW - 30 }),
  thread("b", { runState: "failed", updatedAtEpochS: NOW - 60 }),
  thread("c", { updatedAtEpochS: NOW - 7_200 }),
];

const orchBase = {
  layout: "fullscreen" as const, state: { status: "running" as const, model: "opus", ctxPct: 50 },
  draft: "", clarify: false, delegateMode: "smart" as const, delegateStreams: 4 as const, readOnly: false,
};

beforeEach(() => window.localStorage.clear());
afterEach(cleanup);

describe("thread density preference", () => {
  it("defaults to the text layout and only accepts the cards fallback", () => {
    expect(DEFAULT_THREAD_DENSITY).toBe("text");
    expect(parseThreadDensity(null)).toBe("text");
    expect(parseThreadDensity("garbage")).toBe("text");
    expect(parseThreadDensity("cards")).toBe("cards");
    expect(loadThreadDensity()).toBe("text");
  });

  it("persists to localStorage and survives broken storage", () => {
    saveThreadDensity("cards");
    expect(window.localStorage.getItem(THREAD_DENSITY_STORAGE_KEY)).toBe("cards");
    expect(loadThreadDensity()).toBe("cards");
    const broken = { getItem: () => { throw new Error("x"); }, setItem: () => { throw new Error("x"); } };
    expect(loadThreadDensity(broken as unknown as Storage)).toBe("text");
    expect(() => saveThreadDensity("cards", broken as unknown as Storage)).not.toThrow();
  });

  it("syncs every useThreadDensity consumer when one toggles", () => {
    function Probe({ id }: { id: string }) {
      const [density, set] = useThreadDensity();
      return <ThreadDensityToggle density={density} onChange={set} className={id} />;
    }
    render(<><Probe id="one" /><Probe id="two" /></>);
    const [first, second] = screen.getAllByRole("button");
    expect(first.getAttribute("data-density")).toBe("text");
    act(() => { fireEvent.click(first); });
    expect(first.getAttribute("data-density")).toBe("cards");
    expect(second.getAttribute("data-density")).toBe("cards");
    expect(window.localStorage.getItem(THREAD_DENSITY_STORAGE_KEY)).toBe("cards");
    expect(second.textContent).toBe("Text");
  });
});

describe("keyboard navigation", () => {
  it("computes next focus index for arrows, j/k, Home and End", () => {
    expect(nextThreadFocusIndex(3, 0, "ArrowDown")).toBe(1);
    expect(nextThreadFocusIndex(3, 2, "ArrowDown")).toBe(2);
    expect(nextThreadFocusIndex(3, 1, "k")).toBe(0);
    expect(nextThreadFocusIndex(3, 0, "ArrowUp")).toBe(0);
    expect(nextThreadFocusIndex(3, 1, "Home")).toBe(0);
    expect(nextThreadFocusIndex(3, 0, "End")).toBe(2);
    expect(nextThreadFocusIndex(3, 0, "x")).toBeNull();
    expect(nextThreadFocusIndex(0, 0, "ArrowDown")).toBeNull();
  });

  it("moves focus between rows in the rendered drawer list", () => {
    render(<ThreadsWorkspaceDrawer threads={threads} selectedThreadId={null} nowEpochS={NOW}
      onSelectThread={() => undefined} onCreateThread={() => undefined} />);
    const rows = Array.from(document.querySelectorAll<HTMLButtonElement>("button[data-thread-id]"));
    expect(rows.map((row) => row.dataset.threadId)).toEqual(["a", "b", "c"]);
    rows[0].focus();
    fireEvent.keyDown(rows[0], { key: "ArrowDown" });
    expect(document.activeElement).toBe(rows[1]);
    fireEvent.keyDown(rows[1], { key: "End" });
    expect(document.activeElement).toBe(rows[2]);
    fireEvent.keyDown(rows[2], { key: "k" });
    expect(document.activeElement).toBe(rows[1]);
    fireEvent.keyDown(rows[1], { key: "ArrowDown", ctrlKey: true });
    expect(document.activeElement).toBe(rows[1]);
  });

  it("focuses the local search only for an unmodified slash on a row", () => {
    render(<ThreadsWorkspaceDrawer threads={threads} selectedThreadId={null} nowEpochS={NOW}
      onSearchChange={vi.fn()} onSelectThread={vi.fn()} onCreateThread={vi.fn()} />);
    const row = document.querySelector<HTMLButtonElement>("button[data-thread-id]")!;
    row.focus();
    expect(fireEvent.keyDown(row, { key: "/", ctrlKey: true })).toBe(true);
    expect(document.activeElement).toBe(row);
    expect(fireEvent.keyDown(row, { key: "/" })).toBe(false);
    expect(document.activeElement).toBe(screen.getByLabelText("Search threads"));
  });

  it("clears the quick filter on Escape", () => {
    const onSearch = vi.fn();
    render(<ThreadsWorkspaceDrawer threads={threads} selectedThreadId={null} nowEpochS={NOW} searchQuery="abc"
      onSearchChange={onSearch} onSelectThread={() => undefined} onCreateThread={() => undefined} />);
    fireEvent.keyDown(screen.getByLabelText("Search threads"), { key: "Escape" });
    expect(onSearch).toHaveBeenCalledWith("");
  });
});

describe("compact text rows", () => {
  it("renders status dot, title, unread indicator, relative age and meta line per row", () => {
    const html = renderToStaticMarkup(<ThreadsWorkspaceDrawer threads={threads} selectedThreadId="b"
      nowEpochS={NOW} onSelectThread={() => undefined} onCreateThread={() => undefined} />);
    expect(html).toContain('class="threads-workspace-drawer threads-density-text"');
    expect(html).toMatch(/threads-row-dot thread-status status-working" data-status="working"/);
    expect(html).toMatch(/threads-row-dot thread-status status-failed" data-status="failed"/);
    expect(html).toContain('<span class="threads-row-title">Thread a</span>');
    expect(html).toContain('data-unread-count="2"');
    expect(html).toContain('class="threads-item threads-row is-unread"');
    expect(html).toContain('data-relative-age="30s"');
    expect(html).toContain('data-relative-age="2h"');
    expect(html).toMatch(/class="threads-item threads-row selected" aria-current="true"[^>]*data-thread-id="b"/);
    expect(html).toContain('data-keyboard-nav="true"');
    expect(html).toContain('title="New thread"');
    // Text rows drop the heavy inline card styles.
    expect(html).not.toContain("border-radius:10px");
  });

  it("keeps the earlier card rows when density is cards and offers the toggle", () => {
    const onDensity = vi.fn();
    render(<ThreadsWorkspaceDrawer threads={threads} selectedThreadId={null} nowEpochS={NOW} density="cards"
      onDensityChange={onDensity} onSelectThread={() => undefined} onCreateThread={() => undefined} />);
    const drawer = screen.getByRole("region", { name: "Threads workspace" });
    expect(drawer.getAttribute("data-density")).toBe("cards");
    expect(drawer.querySelectorAll('button[data-thread-id][data-density="cards"]').length).toBe(3);
    expect(drawer.textContent).toContain("2 unread");
    fireEvent.click(screen.getByRole("button", { name: "Switch to Text layout" }));
    expect(onDensity).toHaveBeenCalledWith("text");
  });
});

describe("text-first conversation layout", () => {
  const entries = [
    { seq: 1, kind: "user" as const, text: "ship it" },
    { seq: 2, kind: "delegate" as const, agent: "t3del_0123456789abcdef", status: "working", text: "line one\nline two" },
    { seq: 3, kind: "orchestrator" as const, text: "Done." },
  ];

  it("renders delegate events as collapsible activity rows and tags the page density", () => {
    const html = renderToStaticMarkup(<OrchestratorPageView {...orchBase} entries={entries} onDensityChange={() => undefined} />);
    expect(html).toContain("orch-page orch-fullscreen orch-density-text");
    expect(html).toContain('data-density="text"');
    expect(html).toMatch(/<details class="orch-activity-row" data-status="working"><summary>/);
    expect(html).toContain("Sub · cdef (working): ");
    expect(html).toContain('<span class="orch-activity-preview">line one</span>');
    expect(html).toContain('data-action="toggle-density"');
    expect(html).toContain('<footer class="orch-composer">');
  });

  it("keeps delegates as collapsed pills when density is cards", () => {
    const html = renderToStaticMarkup(<OrchestratorPageView {...orchBase} entries={entries} density="cards" />);
    expect(html).toContain("orch-density-cards");
    expect(html).toContain("orch-activity-row");
    expect(html).not.toContain('open=""');
    expect(html).toContain("Sub · cdef (working): ");
    expect(html).not.toContain('data-action="toggle-density"');
  });

  it("trims activity previews to one line", () => {
    expect(activityPreview("\n  first  \nsecond")).toBe("first");
    expect(activityPreview("abcdef", 4)).toBe("abc…");
    expect(activityPreview("")).toBe("");
  });

  it("wraps live chat with the density frame and toggle", () => {
    const onDensity = vi.fn();
    render(<LiveChatDensityView density="text" onDensityChange={onDensity}><p>chat</p></LiveChatDensityView>);
    const frame = screen.getByText("chat").parentElement!;
    expect(frame.className).toBe("lc-density-frame lc-density-text");
    fireEvent.click(screen.getByRole("button", { name: "Switch to Cards layout" }));
    expect(onDensity).toHaveBeenCalledWith("cards");
  });

  it("supports a named editable custom thread layout with base density and row options", () => {
    expect(parseThreadDensity("custom")).toBe("custom");
    expect(parseCustomThreadLayout("{bad")).toEqual({
      name: "Custom", base: "text", showAge: true, showUnread: true, showMeta: true,
    });
    saveCustomThreadLayout({ name: "Compact Focus", base: "text", showAge: false, showUnread: false, showMeta: false });
    expect(JSON.parse(window.localStorage.getItem(THREAD_CUSTOM_LAYOUT_STORAGE_KEY) || "{}")).toMatchObject({
      name: "Compact Focus", showAge: false, showUnread: false, showMeta: false,
    });
    expect(loadCustomThreadLayout().name).toBe("Compact Focus");

    const onDensity = vi.fn();
    const onCustom = vi.fn();
    render(
      <ThreadsWorkspaceDrawer
        threads={threads}
        selectedThreadId={null}
        nowEpochS={NOW}
        density="custom"
        customLayout={{ name: "Compact Focus", base: "text", showAge: false, showUnread: false, showMeta: false }}
        onDensityChange={onDensity}
        onCustomLayoutChange={onCustom}
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );
    const drawer = screen.getByRole("region", { name: "Threads workspace" });
    expect(drawer.getAttribute("data-density")).toBe("custom");
    expect(drawer.getAttribute("data-layout-name")).toBe("Compact Focus");
    expect(drawer.querySelector(".threads-row-age")).toBeNull();
    expect(drawer.querySelector(".threads-row-unread")).toBeNull();
    expect(drawer.querySelector(".threads-row-meta")).toBeNull();

    const edit = screen.getByRole("button", { name: "Edit custom thread layout" });
    fireEvent.click(edit);
    expect(edit.getAttribute("aria-expanded")).toBe("true");
    const name = screen.getByLabelText("Layout name");
    expect(document.activeElement).toBe(name);
    fireEvent.change(name, { target: { value: "Discard" } });
    fireEvent.keyDown(name, { key: "Escape" });
    expect(onCustom).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(edit);
    expect(edit.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(edit);
    expect(screen.getByDisplayValue("Compact Focus")).toBe(document.activeElement);
    fireEvent.change(screen.getByLabelText("Layout name"), { target: { value: "Review Cards" } });
    fireEvent.change(screen.getByLabelText("Base density"), { target: { value: "cards" } });
    fireEvent.click(screen.getByLabelText("Show meta"));
    fireEvent.click(screen.getByRole("button", { name: "Save layout" }));
    expect(document.activeElement).toBe(edit);
    expect(onCustom).toHaveBeenCalledWith({
      name: "Review Cards", base: "cards", showAge: false, showUnread: false, showMeta: true,
    });
    expect(onDensity).toHaveBeenCalledWith("custom");
  });

  it("applies customLayout to child rows and keeps card age/unread visible when showMeta is false", () => {
    const parentAndChild = [
      ...threads,
      {
        id: "t-child",
        title: "Child worker",
        provider: "codex",
        model: "gpt-6.3-astra",
        runState: "working" as const,
        createdAtEpochS: NOW - 300,
        updatedAtEpochS: NOW - 120,
        messageCount: 4,
        unreadCount: 2,
        parentThreadId: threads[0].id,
      },
    ];
    render(
      <ThreadsWorkspaceDrawer
        threads={parentAndChild}
        selectedThreadId={null}
        nowEpochS={NOW}
        density="custom"
        customLayout={{ name: "Clean Cards", base: "cards", showAge: true, showUnread: true, showMeta: false }}
        onDensityChange={() => undefined}
        onCustomLayoutChange={() => undefined}
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );
    const childBtn = document.querySelector<HTMLElement>('button[data-thread-id="t-child"]');
    expect(childBtn).not.toBeNull();
    // Child row uses card layout (not threads-row) and hides meta while keeping age & unread
    expect(childBtn?.classList.contains("threads-row")).toBe(false);
    expect(childBtn?.querySelector(".thread-provider-model")).toBeNull();
    expect(childBtn?.querySelector("[data-message-count]")).toBeNull();
    expect(childBtn?.querySelector("[data-relative-age]")?.textContent).toBe("2m");
    expect(childBtn?.querySelector(".thread-unread-pill")?.getAttribute("data-unread-count")).toBe("2");
  });

  it("renders pinned threads above newer T3 threads in DOM order across layouts", () => {
    const ordered = [
      thread("t3-newest", { title: "T3 Newest", provider: "t3", model: "codex", updatedAtEpochS: NOW - 5 }),
      thread("pinned-older", { title: "Pinned Older", pinned: true, updatedAtEpochS: NOW - 500 }),
      thread("regular-mid", { title: "Regular Mid", updatedAtEpochS: NOW - 100 }),
    ];
    render(
      <ThreadsWorkspaceDrawer
        threads={ordered}
        selectedThreadId={null}
        nowEpochS={NOW}
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );
    const rows = Array.from(document.querySelectorAll<HTMLButtonElement>("button[data-thread-id]"));
    expect(rows.map((row) => row.dataset.threadId)).toEqual(["pinned-older", "t3-newest", "regular-mid"]);
    rows[0].focus();
    fireEvent.keyDown(rows[0], { key: "ArrowDown" });
    expect(document.activeElement).toBe(rows[1]);
  });
});
