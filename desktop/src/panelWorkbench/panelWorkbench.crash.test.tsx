// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { lazyPanel } from "../lazyPanels";
import { PanelWorkbench } from "./PanelWorkbench";
import * as registry from "./panelRegistry";

vi.mock("../components/rag-visualizer/RagVisualizerPanel", () => ({
  RagVisualizerPanel: () => { throw new Error("secret-token-should-not-render"); },
}));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("panel failure isolation", () => {
  it.each([
    ["context-window", "Retry"],
    ["context-window", "reopen"],
    ["live-chat", "reopen"],
  ])("loads %s after a rejected import on %s", async (panelId, action) => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const load = vi.fn<() => Promise<{ default: () => JSX.Element }>>()
      .mockRejectedValueOnce(new Error("private chunk URL"))
      .mockResolvedValue({ default: () => <p>Recovered panel</p> });
    const { Panel } = lazyPanel(load);
    vi.spyOn(registry, "WorkbenchPanelHost").mockImplementation(Panel);
    const workbench = (visible: boolean) => (
      <PanelWorkbench sourceKind="live" initialPanelId={panelId} visible={visible} />
    );
    const view = render(workbench(true));
    const alert = await screen.findByTestId("workbench-panel-error");
    expect(alert.textContent).not.toContain("private chunk URL");
    if (action === "Retry") {
      fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    } else {
      view.rerender(workbench(false));
      view.rerender(workbench(true));
    }
    expect(await screen.findByText("Recovered panel")).toBeTruthy();
    expect(screen.queryByTestId("workbench-panel-error")).toBeNull();
    expect(load).toHaveBeenCalledTimes(2);
  });

  it("contains a throwing panel, hides the raw error and lets the user pick another panel", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    render(<PanelWorkbench sourceKind="live" initialPanelId="rag-visualizer" />);
    const alert = await screen.findByTestId("workbench-panel-error");
    expect(alert.textContent).not.toContain("secret-token-should-not-render");

    fireEvent.click(within(screen.getByRole("navigation", { name: "Panel directory" })).getByRole("button", { name: "Context window" }));
    expect(await screen.findByRole("heading", { name: /context/i })).toBeTruthy();
    expect(screen.queryByTestId("workbench-panel-error")).toBeNull();
  });
});
