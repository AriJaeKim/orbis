// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PanelWorkbench } from "./PanelWorkbench";

vi.mock("../components/rag-visualizer/RagVisualizerPanel", () => ({
  RagVisualizerPanel: () => { throw new Error("secret-token-should-not-render"); },
}));

afterEach(cleanup);

describe("panel failure isolation", () => {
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
