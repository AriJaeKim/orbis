// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { OrchestratorPage } from "./OrchestratorPage";
import { ORCHESTRATOR_PAGE_CONFIG } from "./orchestratorPageModel";

const STATE = { status: "running" as const, model: "opus", ctxPct: 48 };
const STAGE = {
  title: "Execution Stage",
  phase: "Running",
  items: [
    { id: "t3del_abcdef012345", label: "t3del_abcdef012345", status: "working", detail: "running typecheck", isSubagent: true },
  ],
};

describe("OrchestratorPage inline execution stage toggle persistence", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  afterEach(() => {
    cleanup();
  });

  it("defaults collapsed on mobile, expands on click, persists across remount, and collapses again", () => {
    const first = render(
      <OrchestratorPage
        state={STATE}
        entries={[{ seq: 1, kind: "orchestrator", text: "Reply visible first" }]}
        executionStage={STAGE}
        viewportWidthPx={390}
      />,
    );

    const expandBtn = screen.getByRole("button", { name: "Expand" });
    expect(expandBtn.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("running typecheck")).toBeNull();

    fireEvent.click(expandBtn);
    expect(window.localStorage.getItem(ORCHESTRATOR_PAGE_CONFIG.stageCollapsedStorageKey)).toBe("false");
    expect(screen.getByRole("button", { name: "Collapse" }).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("running typecheck")).toBeTruthy();
    expect(screen.getByText("Sub · 2345").getAttribute("title")).toBe("t3del_abcdef012345");

    first.unmount();

    // Remount on mobile: persisted expanded preference stays expanded
    render(
      <OrchestratorPage
        state={STATE}
        entries={[{ seq: 1, kind: "orchestrator", text: "Reply visible first" }]}
        executionStage={STAGE}
        viewportWidthPx={390}
      />,
    );

    const collapseBtn = screen.getByRole("button", { name: "Collapse" });
    expect(collapseBtn.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("running typecheck")).toBeTruthy();

    fireEvent.click(collapseBtn);
    expect(window.localStorage.getItem(ORCHESTRATOR_PAGE_CONFIG.stageCollapsedStorageKey)).toBe("true");
    expect(screen.getByRole("button", { name: "Expand" }).getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("running typecheck")).toBeNull();
  });
});
