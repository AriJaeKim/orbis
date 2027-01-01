// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  DEFAULT_MASTER_PX,
  MasterDetailPane,
  MAX_MASTER_PX,
  MIN_MASTER_PX,
} from "./MasterDetailPane";
import { ApprovalInboxPanel } from "./approval-inbox/ApprovalInboxPanel";

interface SampleItem {
  id: string;
  title: string;
  summary: string;
}

const SAMPLE_ITEMS: SampleItem[] = [
  { id: "item-1", title: "Worktree Alpha", summary: "Branch feat/alpha at 153d981" },
  { id: "item-2", title: "Worktree Beta", summary: "Branch feat/beta at 9a04c12" },
  { id: "item-3", title: "Worktree Gamma", summary: "Branch fix/gamma at 3b8e201" },
];

beforeEach(() => {
  window.localStorage.clear();
});

afterEach(() => {
  cleanup();
});

describe("MasterDetailPane", () => {
  it("renders master list rows with .fw-hairline-row and detail pane for selected item", () => {
    render(
      <MasterDetailPane
        items={SAMPLE_ITEMS}
        getKey={(item) => item.id}
        masterTitle="Worktrees"
        detailTitle={(item) => item.title}
        renderMasterItem={(item) => <span>{item.title}</span>}
        renderDetail={(item) => <p data-testid="detail-summary">{item.summary}</p>}
      />,
    );

    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(3);
    expect(options[0].classList.contains("fw-hairline-row")).toBe(true);
    expect(options[0].getAttribute("aria-selected")).toBe("true");
    expect(options[1].getAttribute("aria-selected")).toBe("false");
    expect(screen.getByTestId("detail-summary").textContent).toBe("Branch feat/alpha at 153d981");
  });

  it("navigates with ArrowDown, ArrowUp, Home, and End and updates detail content immediately", () => {
    const onSelectKey = vi.fn();
    render(
      <MasterDetailPane
        items={SAMPLE_ITEMS}
        getKey={(item) => item.id}
        onSelectKey={onSelectKey}
        renderMasterItem={(item) => <span>{item.title}</span>}
        renderDetail={(item) => <p data-testid="detail-summary">{item.summary}</p>}
      />,
    );

    const listbox = screen.getByRole("listbox", { name: "Master list" });
    const options = screen.getAllByRole("option");

    fireEvent.keyDown(listbox, { key: "ArrowDown" });
    expect(options[1].getAttribute("aria-selected")).toBe("true");
    expect(screen.getByTestId("detail-summary").textContent).toBe("Branch feat/beta at 9a04c12");

    fireEvent.keyDown(listbox, { key: "End" });
    expect(options[2].getAttribute("aria-selected")).toBe("true");
    expect(screen.getByTestId("detail-summary").textContent).toBe("Branch fix/gamma at 3b8e201");

    // Clamps at end
    fireEvent.keyDown(listbox, { key: "ArrowDown" });
    expect(options[2].getAttribute("aria-selected")).toBe("true");

    fireEvent.keyDown(listbox, { key: "ArrowUp" });
    expect(options[1].getAttribute("aria-selected")).toBe("true");
    expect(screen.getByTestId("detail-summary").textContent).toBe("Branch feat/beta at 9a04c12");

    fireEvent.keyDown(listbox, { key: "Home" });
    expect(options[0].getAttribute("aria-selected")).toBe("true");
    expect(screen.getByTestId("detail-summary").textContent).toBe("Branch feat/alpha at 153d981");

    // Clamps at start
    fireEvent.keyDown(listbox, { key: "ArrowUp" });
    expect(options[0].getAttribute("aria-selected")).toBe("true");
    expect(onSelectKey).toHaveBeenCalled();
  });

  it("triggers onCloseDetail and collapses detail pane on Escape, and re-opens on item click", () => {
    const onCloseDetail = vi.fn();
    render(
      <MasterDetailPane
        items={SAMPLE_ITEMS}
        getKey={(item) => item.id}
        onCloseDetail={onCloseDetail}
        renderMasterItem={(item) => <span>{item.title}</span>}
        renderDetail={(item) => <p data-testid="detail-summary">{item.summary}</p>}
      />,
    );

    expect(screen.getByRole("complementary", { name: "Detail inspector" })).toBeTruthy();

    const listbox = screen.getByRole("listbox", { name: "Master list" });
    fireEvent.keyDown(listbox, { key: "Escape" });

    expect(onCloseDetail).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("complementary", { name: "Detail inspector" })).toBeNull();

    // Selecting an item re-opens the detail drawer
    fireEvent.click(screen.getAllByRole("option")[1]);
    expect(screen.getByRole("complementary", { name: "Detail inspector" })).toBeTruthy();
    expect(screen.getByTestId("detail-summary").textContent).toBe("Branch feat/beta at 9a04c12");
  });

  it("persists drag resize width to localStorage and clamps to [MIN_MASTER_PX, MAX_MASTER_PX]", () => {
    const storageKey = "fw:test-master-width";
    render(
      <MasterDetailPane
        items={SAMPLE_ITEMS}
        getKey={(item) => item.id}
        storageKey={storageKey}
        renderMasterItem={(item) => <span>{item.title}</span>}
        renderDetail={(item) => <p>{item.summary}</p>}
      />,
    );

    const masterPane = screen.getByRole("region", { name: "Master list" });
    const divider = screen.getByRole("separator", { name: "Resize master pane" });
    expect(masterPane.style.width).toBe(`${DEFAULT_MASTER_PX}px`);

    // Drag +80px -> 420px
    fireEvent.mouseDown(divider, { clientX: 340 });
    fireEvent.mouseMove(window, { clientX: 420 });
    fireEvent.mouseUp(window, { clientX: 420 });

    expect(masterPane.style.width).toBe("420px");
    expect(window.localStorage.getItem(storageKey)).toBe("420");

    // Drag far right -> clamps to MAX_MASTER_PX
    fireEvent.mouseDown(divider, { clientX: 420 });
    fireEvent.mouseMove(window, { clientX: 900 });
    fireEvent.mouseUp(window, { clientX: 900 });

    expect(masterPane.style.width).toBe(`${MAX_MASTER_PX}px`);
    expect(window.localStorage.getItem(storageKey)).toBe(String(MAX_MASTER_PX));

    // Drag far left -> clamps to MIN_MASTER_PX
    fireEvent.mouseDown(divider, { clientX: 520 });
    fireEvent.mouseMove(window, { clientX: 100 });
    fireEvent.mouseUp(window, { clientX: 100 });

    expect(masterPane.style.width).toBe(`${MIN_MASTER_PX}px`);
    expect(window.localStorage.getItem(storageKey)).toBe(String(MIN_MASTER_PX));
  });

  it("renders honest empty and loading states without emoji decor", () => {
    const { rerender } = render(
      <MasterDetailPane
        items={[]}
        getKey={(item: SampleItem) => item.id}
        loading={true}
        loadingRowCount={3}
        renderMasterItem={(item) => <span>{item.title}</span>}
        renderDetail={(item) => <p>{item.summary}</p>}
      />,
    );

    const loadingStatus = screen.getByRole("status", { name: "Loading items" });
    expect(loadingStatus.querySelectorAll(".fw-master-skeleton-row")).toHaveLength(3);

    rerender(
      <MasterDetailPane
        items={[]}
        getKey={(item: SampleItem) => item.id}
        loading={false}
        emptyMessage="No active worktrees"
        renderMasterItem={(item) => <span>{item.title}</span>}
        renderDetail={(item) => <p>{item.summary}</p>}
      />,
    );

    const statuses = screen.getAllByRole("status");
    expect(statuses.some((el) => el.textContent === "No active worktrees")).toBe(true);
  });
});

describe("MasterDetailPane in the approval inbox", () => {
  const request = (id: string, title: string) => ({
    id, revision: `rev-${id}`, category: "policy_change", risk: "low", title, preview: `preview ${id}`,
    requestedBy: "agent", requestedAt: "2026-12-07T00:00:00Z",
  });

  it("inspects the selected request's revision without adding decision controls", () => {
    const { container } = render(
      <ApprovalInboxPanel requests={[request("one", "First"), request("two", "Second")]} />,
    );
    const inspector = container.querySelector<HTMLDetailsElement>("details.ai-inspector")!;
    expect(inspector.open).toBe(false);
    fireEvent.click(inspector.querySelector("summary")!);
    fireEvent.click(within(inspector).getByRole("option", { name: /Second/ }));
    expect(inspector.textContent).toContain("rev-two");
    expect(inspector.textContent).toContain("preview two");
    expect(within(inspector).queryByRole("button", { name: /Approve|Reject/ })).toBeNull();
  });
});
