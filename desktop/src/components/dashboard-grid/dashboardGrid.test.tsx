import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DraggableDashboardGrid } from "./DraggableDashboardGrid";
import {
  GRID_ORDER_KEY,
  GridHold,
  LONG_PRESS_MS,
  loadOrder,
  moveCard,
  moveCardDown,
  moveCardUp,
  resetOrder,
  saveOrder,
} from "./draggableGridModel";
import { ShippedFeedCard } from "./ShippedFeedCard";
import {
  allowShippedUrl,
  filterShippedEntries,
  groupShippedEntries,
  type ShippedEntry,
} from "./shippedFeedModel";

const cards = [
  { id: "queue", title: "CORE Gate Queue" },
  { id: "prs", title: "Open PRs" },
  { id: "shipped", title: "Shipped", colSpan: 2 as const },
  { id: "hidden", title: "Hidden widget", visible: false },
];
const defaults = resetOrder(cards);

function storage(initial: string | null) {
  let value = initial;
  const localStorage = {
    getItem: vi.fn(() => value),
    setItem: vi.fn((_key: string, next: string) => { value = next; }),
  };
  vi.stubGlobal("window", { localStorage });
  return localStorage;
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("dashboard grid", () => {
  it("activates at 350 ms and reorders immutably and persists on drop", () => {
    vi.useFakeTimers();
    const localStorage = storage(null);
    const change = vi.fn();
    const hold = new GridHold(change);
    hold.pointerDown("queue", 0, { x: 0, y: 0 });
    hold.pointerMove({ x: 8, y: 0 }, 2);
    vi.advanceTimersByTime(349);
    expect(hold.dragging).toBe(false);
    expect(change).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(change).toHaveBeenLastCalledWith({ id: "queue", targetIndex: 0 });
    expect(localStorage.setItem).not.toHaveBeenCalled();
    hold.pointerMove({ x: 20, y: 10 }, 1);
    const drop = hold.drop()!;
    saveOrder(moveCard(defaults, drop.id, drop.targetIndex));
    expect(change).toHaveBeenLastCalledWith(null);
    expect(defaults).toEqual(["queue", "prs", "shipped", "hidden"]);
    expect(localStorage.setItem).toHaveBeenCalledWith(GRID_ORDER_KEY, '["prs","queue","shipped","hidden"]');
    expect(loadOrder(defaults)).toEqual(["prs", "queue", "shipped", "hidden"]);
  });

  it.each(["click", "scroll", "cancel"])("leaves order intact on %s before activation", action => {
    vi.useFakeTimers();
    const change = vi.fn();
    const hold = new GridHold(change);
    hold.pointerDown("queue", 0, { x: 0, y: 0 });
    vi.advanceTimersByTime(100);
    if (action === "click") expect(hold.drop()).toBeNull();
    if (action === "scroll") hold.pointerMove({ x: 6, y: 6 }, 1);
    if (action === "cancel") hold.cancel();
    vi.advanceTimersByTime(LONG_PRESS_MS);
    expect(change).not.toHaveBeenCalled();
    expect(hold.drop()).toBeNull();
  });

  it("drops nothing after cancellation of an active drag", () => {
    vi.useFakeTimers();
    const change = vi.fn();
    const hold = new GridHold(change);
    hold.pointerDown("queue", 0, { x: 0, y: 0 });
    vi.advanceTimersByTime(LONG_PRESS_MS);
    hold.cancel();
    expect(change).toHaveBeenLastCalledWith(null);
    expect(hold.drop()).toBeNull();
  });

  it.each(["{broken", '["queue","unknown"]', '["prs","prs"]', "[1]", "{}"])(
    "falls back to defaults for invalid storage %s",
    value => {
      storage(value);
      expect(loadOrder(defaults)).toEqual(defaults);
    },
  );

  it("appends newly introduced cards and persists reset order", () => {
    storage('["prs","queue"]');
    expect(loadOrder(defaults)).toEqual(["prs", "queue", "shipped", "hidden"]);
    saveOrder(resetOrder(cards));
    expect(loadOrder(defaults)).toEqual(defaults);
  });

  it("tolerates inaccessible localStorage", () => {
    vi.stubGlobal("window", { get localStorage() { throw new Error("denied"); } });
    expect(loadOrder(defaults)).toEqual(defaults);
    expect(() => saveOrder(defaults)).not.toThrow();
  });

  it("supports keyboard reorder and leaves boundary and unknown IDs in place", () => {
    expect(moveCardUp(defaults, "prs")).toEqual(["prs", "queue", "shipped", "hidden"]);
    expect(moveCardDown(defaults, "queue")).toEqual(["prs", "queue", "shipped", "hidden"]);
    expect(moveCardUp(defaults, "queue")).toEqual(defaults);
    expect(moveCardDown(defaults, "hidden")).toEqual(defaults);
    expect(moveCardDown(defaults, "unknown")).toEqual(defaults);
  });

  it("renders independent columns, focusable cards, and layout controls", () => {
    const html = renderToStaticMarkup(<DraggableDashboardGrid cards={cards} renderCard={card => <p>{card.title}</p>} />);
    expect(html).toMatch(/dashboard-grid__column[^]*CORE Gate Queue[^]*dashboard-grid__column[^]*Open PRs/);
    expect(html).toContain('tabindex="0"');
    expect(html).toContain('aria-grabbed="false"');
    expect(html).toContain("Hold card to rearrange");
    expect(html).toContain("Reset layout");
    expect(html).not.toContain("Hidden widget");
  });
});

const entry: ShippedEntry = {
  prNumber: 1163,
  title: "Dashboard scheduling",
  goal: "Desktop release",
  feature: "Queue",
  mergedAt: "2026-12-07T00:00:00Z",
  sha: "b1a05df",
  url: "https://github.com/example/fleet/pull/1163",
};

describe("shipped feed", () => {
  it("renders the specific PR, title, goal and feature", () => {
    const html = renderToStaticMarkup(<ShippedFeedCard entries={[entry]} />);
    expect(html).toContain('href="https://github.com/example/fleet/pull/1163">#1163</a>');
    expect(html).toContain("Dashboard scheduling");
    expect(html).toContain("Goal: Desktop release");
    expect(html).toContain("Feature: Queue");
  });

  it("renders unsafe URLs as plain text and escapes payloads", () => {
    const html = renderToStaticMarkup(<ShippedFeedCard entries={[
      { ...entry, title: "<img src=x onerror=alert(1)>", url: "javascript:alert(1)" },
    ]} />);
    expect(html).toContain("<span>#1163</span>");
    expect(html).toContain("&lt;img");
    expect(html).not.toMatch(/<img|href=/);
  });

  it.each([
    null, "/pull/1", "//github.com/pull/1", "http://github.com", "javascript:alert(1)",
    "data:text/html,test", "https:github.com", "https:///github.com", "https://",
    "https://user:pass@github.com", "https://example.com\\@github.com", " https://github.com",
  ])("rejects %s as a PR URL", value => {
    expect(allowShippedUrl(value)).toBeNull();
  });

  it("groups and filters by goal and feature", () => {
    const second = { ...entry, prNumber: 1164, feature: "Timeline" };
    expect(groupShippedEntries([entry, second], "goal")?.get(entry.goal)).toEqual([entry, second]);
    expect(groupShippedEntries([entry, second], "feature")?.get(entry.feature)).toEqual([entry]);
    expect(filterShippedEntries([entry, second], { goal: entry.goal, feature: "Timeline" })).toEqual([second]);
    expect(filterShippedEntries([entry], { goal: "Other" })).toEqual([]);
  });

  it("preserves unavailable separately from a known empty feed", () => {
    expect(groupShippedEntries(null, "goal")).toBeNull();
    expect(filterShippedEntries(null, {})).toBeNull();
    const unavailable = renderToStaticMarkup(<ShippedFeedCard entries={null} />);
    expect(unavailable).toContain("Shipped feed unavailable.");
    expect(unavailable).not.toMatch(/>\s*0\b|No shipped pull requests/);
    expect(renderToStaticMarkup(<ShippedFeedCard entries={[]} />)).toContain("No shipped pull requests.");
  });
});
