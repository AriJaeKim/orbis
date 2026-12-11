// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DraggableDashboardGrid } from "./DraggableDashboardGrid";

const cards = [
  { id: "queue", title: "CORE Gate Queue" },
  { id: "prs", title: "Open PRs" },
  { id: "shipped", title: "Shipped", colSpan: 2 as const },
];
const storageKey = "dashboard-grid-interaction-test";

function renderGrid() {
  window.localStorage.removeItem(storageKey);
  return render(
    <DraggableDashboardGrid
      cards={cards}
      storageKey={storageKey}
      renderCard={card => <div data-testid={`body-${card.id}`}>{card.title} content</div>}
    />,
  );
}

function card(id: string) {
  return document.querySelector<HTMLElement>(`.dashboard-grid__card [data-testid="body-${id}"]`)?.parentElement;
}

function pointer(type: "pointerDown" | "pointerMove" | "pointerUp", target: Element, pointerId: number, x: number, y: number) {
  const event = new Event(type.toLowerCase(), { bubbles: true });
  Object.defineProperties(event, {
    pointerId: { value: pointerId }, isPrimary: { value: true }, button: { value: 0 },
    clientX: { value: x }, clientY: { value: y },
  });
  fireEvent(target, event);
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  window.localStorage.clear();
});

describe("dashboard grid interactions", () => {
  it("does not attach a non-passive touchmove listener to window or card bodies", () => {
    const addEventListener = vi.spyOn(EventTarget.prototype, "addEventListener");
    renderGrid();

    const blockingTouchMoves = addEventListener.mock.calls.flatMap((args, index) => {
      const [type, , options] = args;
      const context = addEventListener.mock.contexts[index];
      const nonPassive = typeof options === "object" && options !== null && options.passive === false;
      return type === "touchmove" && nonPassive &&
        (context === window || cards.some(item => context === screen.getByTestId(`body-${item.id}`)))
        ? [{ context, type }]
        : [];
    });

    expect(blockingTouchMoves).toEqual([]);
    expect(document.querySelectorAll(".dashboard-grid__reorder-handle")).toHaveLength(3);
    expect(screen.getByRole("button", { name: "Reorder CORE Gate Queue" }).classList.contains("dashboard-grid__reorder-handle")).toBe(true);
  });

  it("keeps ten body swipes from starting or committing a reorder", () => {
    vi.useFakeTimers();
    renderGrid();

    for (let swipe = 0; swipe < 10; swipe += 1) {
      const body = document.querySelector('[data-testid="body-queue"]')!;
      pointer("pointerDown", body, swipe + 1, 0, 0);
      pointer("pointerMove", body, swipe + 1, 40, 0);
      pointer("pointerUp", body, swipe + 1, 40, 0);
      act(() => { vi.advanceTimersByTime(400); });
    }

    expect(Array.from(document.querySelectorAll(".dashboard-grid__card"), item => item.getAttribute("aria-label")))
      .toEqual(["CORE Gate Queue", "Open PRs", "Shipped"]);
    expect(window.localStorage.getItem(storageKey)).toBeNull();
  });

  it("reorders from the handle, saves order, and restores focus after pointer and keyboard moves", async () => {
    vi.useFakeTimers();
    renderGrid();
    const handle = screen.getByRole("button", { name: "Reorder CORE Gate Queue" });
    const target = card("prs")!;
    Object.defineProperty(document, "elementFromPoint", { configurable: true, value: vi.fn(() => target) });

    handle.focus();
    pointer("pointerDown", handle, 17, 0, 0);
    await act(async () => { await vi.advanceTimersByTimeAsync(350); });
    pointer("pointerMove", handle, 17, 20, 0);
    pointer("pointerUp", handle, 17, 20, 0);

    expect(Array.from(document.querySelectorAll(".dashboard-grid__card"), item => item.getAttribute("aria-label")))
      .toEqual(["Open PRs", "CORE Gate Queue", "Shipped"]);
    expect(window.localStorage.getItem(storageKey)).toBe('["prs","queue","shipped"]');
    act(() => { vi.advanceTimersToNextFrame(); });

    const queueCard = screen.getByRole("group", { name: "CORE Gate Queue" });
    expect(document.activeElement).toBe(queueCard);
    queueCard.focus();
    fireEvent.keyDown(queueCard, { key: "ArrowDown", altKey: true });
    act(() => { vi.advanceTimersToNextFrame(); });

    expect(Array.from(document.querySelectorAll(".dashboard-grid__card"), item => item.getAttribute("aria-label")))
      .toEqual(["Open PRs", "Shipped", "CORE Gate Queue"]);
    expect(window.localStorage.getItem(storageKey)).toBe('["prs","shipped","queue"]');
    expect(document.activeElement).toBe(screen.getByRole("group", { name: "CORE Gate Queue" }));
  });
});
