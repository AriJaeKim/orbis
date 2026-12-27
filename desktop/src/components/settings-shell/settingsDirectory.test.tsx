// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { PanelWorkbench } from "../../panelWorkbench/PanelWorkbench";
import { WORKBENCH_GROUPS, WORKBENCH_PANELS } from "../../panelWorkbench/panelRegistry";
import { LocalEstop } from "./LocalEstop";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), isTauri: () => true }));
const ipc = vi.mocked(invoke);
afterEach(() => { cleanup(); ipc.mockReset(); });

describe("Settings directory", () => {
  it("keeps each panel reachable once, filters by category and searches summaries", () => {
    render(<PanelWorkbench sourceKind="demo" />);
    const nav = within(screen.getByRole("navigation", { name: "Panel directory" }));
    expect(WORKBENCH_GROUPS.map(g => g.label)).toEqual([
      "General", "Appearance", "Providers", "Routing", "Agents", "Safety & Hooks", "Integrations", "Devices", "System",
    ]);
    expect(nav.getAllByRole("button")).toHaveLength(27);
    const select = nav.getByRole("combobox");
    for (const group of WORKBENCH_GROUPS) {
      fireEvent.change(select, { target: { value: group.id } });
      const ids = nav.getAllByRole("button").map(button => button.dataset.panelId);
      expect(ids).toEqual(WORKBENCH_PANELS.filter(p => p.group === group.id).map(p => p.id));
    }
    fireEvent.change(select, { target: { value: "" } });
    const input = nav.getByRole("searchbox");
    fireEvent.change(input, { target: { value: "thresholds compaction" } });
    expect(nav.getAllByRole("button")).toHaveLength(1);
    expect(nav.getByRole("button", { name: "Context window" })).toBeTruthy();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(nav.getAllByRole("button")).toHaveLength(27);
  });
});

describe("Local emergency stop", () => {
  it("requires confirmation for stop and resume and reads back each result locally", async () => {
    let active = false;
    ipc.mockImplementation(async (_command, args) => {
      const { method } = (args as { request: { method: string } }).request;
      if (method !== "GET") active = method === "POST";
      return { active };
    });
    render(<LocalEstop connected />);
    const action = await screen.findByText("Stop new work on this computer");
    fireEvent.click(action);
    fireEvent.click(screen.getByText("Cancel"));
    expect(ipc).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByText("Stop new work on this computer"));
    fireEvent.click(screen.getByText("Confirm stop"));
    fireEvent.click(await screen.findByText("Resume new work on this computer"));
    fireEvent.click(screen.getByText("Confirm resume"));
    await screen.findByText("Local stop inactive");
    expect(ipc.mock.calls).toEqual(["GET", "POST", "GET", "DELETE", "GET"].map(method => [
      "daemon_panel_request", { request: { method, route: "/v1/estop", ...(method === "POST" ? { body: {} } : {}) } },
    ]));
  });

  it("rejects a successful POST contradicted by GET, and disables actions on read failure or disconnect", async () => {
    ipc.mockResolvedValueOnce({ active: false }).mockResolvedValueOnce({ active: true })
      .mockResolvedValueOnce({ active: false }).mockRejectedValueOnce(Error());
    const view = render(<LocalEstop connected />);
    fireEvent.click(await screen.findByText("Stop new work on this computer"));
    fireEvent.click(screen.getByText("Confirm stop"));
    await screen.findByText(/Change unconfirmed/);
    expect(screen.queryByText(/Resume new/)).toBeNull();
    fireEvent.click(screen.getByText("Refresh emergency stop"));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("status unknown"));
    expect(screen.queryByText(/Stop new/)).toBeNull();
    view.rerender(<LocalEstop connected={false} />);
    expect(screen.queryByRole("button")).toBeNull();
  });
});
