// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { V1_ROUTES } from "../../generated/v1-client";
import { PanelWorkbench } from "../../panelWorkbench/PanelWorkbench";
import { WORKBENCH_GROUPS, WORKBENCH_PANELS } from "../../panelWorkbench/panelRegistry";
import { LocalEstopBanner, useLocalEstop } from "./LocalEstop";

function LocalEstop({ connected, visible = true }: { connected: boolean; visible?: boolean }) {
  return useLocalEstop(connected, visible);
}
const identity = { activated_at: "2026-12-27T01:00:00Z", activated_by: "local_api" };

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
      return { active, ...identity };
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
    expect(ipc.mock.calls).toEqual(["GET", "POST", "GET", "GET", "DELETE", "GET"].map(method => [
      "daemon_panel_request", { request: { method, route: V1_ROUTES.getEstop, ...(method === "POST" ? { body: {} } : method === "DELETE" ? { body: identity } : {}) } },
    ]));
  });

  it.each([{ activated_by: "another" }, { activated_at: "later" }])("never resumes a replacement stop %o", async change => {
    const stop = { active: true, ...identity };
    ipc.mockResolvedValueOnce(stop).mockResolvedValueOnce({ ...stop, ...change });
    render(<LocalEstop connected />);
    fireEvent.click(await screen.findByText("Resume new work on this computer"));
    fireEvent.click(screen.getByText("Confirm resume"));
    await screen.findByText(/Stop changed/);
    expect(ipc.mock.calls.map(([, args]) => (args as { request: { method: string } }).request.method)).toEqual(["GET", "GET"]);
    expect(screen.queryByText("Confirm resume")).toBeNull();
  });

  it("reads an externally activated stop when returning to Settings", async () => {
    let active = false;
    ipc.mockImplementation(async (_command, args) =>
      (args as { request?: { route: string } })?.request?.route === V1_ROUTES.getEstop ? { active, ...identity } : null);
    const shell = (visible: boolean) => <PanelWorkbench sourceKind="live" visible={visible} live />;
    const view = render(shell(true));
    await screen.findByText("Local stop inactive");
    view.rerender(shell(false));
    active = true;
    view.rerender(shell(true));
    await screen.findByText("Resume new work on this computer");
    expect(screen.queryByText("Local stop inactive")).toBeNull();
  });

  it("reads again if a pre-navigation response arrives after returning", async () => {
    let resolve!: (value: unknown) => void;
    ipc.mockImplementationOnce(() => new Promise(done => { resolve = done; }))
      .mockResolvedValueOnce({ active: true, ...identity });
    const view = render(<LocalEstop connected />);
    view.rerender(<LocalEstop connected visible={false} />);
    view.rerender(<LocalEstop connected />);
    await act(async () => resolve({ active: false }));
    expect(screen.getByText("Resume new work on this computer")).toBeTruthy();
    expect(ipc).toHaveBeenCalledTimes(2);
  });

  it("ignores an old read rejection after disconnect", async () => {
    let reject!: () => void;
    ipc.mockImplementationOnce(() => new Promise((_, fail) => { reject = fail; }));
    const view = render(<LocalEstop connected />);
    view.rerender(<LocalEstop connected={false} />);
    await act(async () => reject());
    expect(screen.getByRole("alert").textContent).toMatch(/Reconnect/);
    expect(screen.queryByText(/Refresh to check/)).toBeNull();
  });

  it("keeps a pending stop through navigation and a failed reconnect until readback", async () => {
    let reject!: () => void;
    const estop = vi.fn().mockResolvedValueOnce({ active: false })
      .mockImplementationOnce(() => new Promise((_, fail) => { reject = fail; }))
      .mockRejectedValueOnce(Error()).mockResolvedValueOnce({ active: true, ...identity });
    ipc.mockImplementation(async (_command, args) =>
      (args as { request?: { route: string } })?.request?.route === V1_ROUTES.getEstop ? estop() : null);
    const shell = (visible: boolean, live: boolean) => <PanelWorkbench sourceKind="live" visible={visible} live={live} />;
    const view = render(shell(true, true));
    fireEvent.click(await screen.findByText("Stop new work on this computer"));
    fireEvent.click(screen.getByText("Confirm stop"));
    view.rerender(shell(false, true));
    view.rerender(shell(true, true));
    expect(screen.getByText(/Checking local daemon/)).toBeTruthy();
    view.rerender(shell(true, false));
    expect(screen.getByText(/Change unconfirmed/)).toBeTruthy();
    view.rerender(shell(true, true));
    reject();
    await screen.findByText(/status unknown/);
    fireEvent.click(screen.getByText("Refresh emergency stop"));
    await screen.findByText("Resume new work on this computer");
    expect(screen.queryByText(/status unknown/)).toBeNull();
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

  it("renders a host-specific persistent banner outside Settings when active or corrupt", async () => {
    const onOpenSettings = vi.fn();
    ipc.mockResolvedValueOnce({ active: false });
    const view = render(<LocalEstopBanner connected onOpenSettings={onOpenSettings} />);
    await waitFor(() => expect(ipc).toHaveBeenCalledTimes(1));
    expect(screen.queryByTestId("local-estop-banner")).toBeNull();

    ipc.mockResolvedValueOnce({ active: true, reason: "maintenance", ...identity });
    view.rerender(<LocalEstopBanner connected={false} onOpenSettings={onOpenSettings} />);
    view.rerender(<LocalEstopBanner connected onOpenSettings={onOpenSettings} />);
    const banner = await screen.findByTestId("local-estop-banner");
    expect(banner.textContent).toContain("this computer");
    expect(banner.textContent).toContain("maintenance");
    expect(banner.textContent).toContain("Other computers are unaffected.");
    fireEvent.click(screen.getByRole("button", { name: "Review in Settings" }));
    expect(onOpenSettings).toHaveBeenCalledTimes(1);

    ipc.mockResolvedValueOnce({ active: true, corrupt: true });
    fireEvent(window, new Event("focus"));
    await waitFor(() => expect(screen.getByTestId("local-estop-banner").textContent).toContain("unreadable on this computer"));
  });

  it("updates LocalEstopBanner immediately when useLocalEstop toggles stop status without focus", async () => {
    let active = false;
    ipc.mockImplementation(async (_command, args) => {
      const { method } = (args as { request: { method: string } }).request;
      if (method !== "GET") active = method === "POST";
      return active ? { active: true, reason: "drill", ...identity } : { active: false, ...identity };
    });
    render(
      <>
        <LocalEstopBanner connected />
        <LocalEstop connected />
      </>,
    );
    await screen.findByText("Local stop inactive");
    expect(screen.queryByTestId("local-estop-banner")).toBeNull();
    const initialCalls = ipc.mock.calls.length;

    fireEvent.click(screen.getByText("Stop new work on this computer"));
    fireEvent.click(screen.getByText("Confirm stop"));
    const banner = await screen.findByTestId("local-estop-banner");
    expect(banner.textContent).toContain("drill");
    // Only POST + useLocalEstop readback GET; banner updated via subscriber without re-polling.
    expect(ipc).toHaveBeenCalledTimes(initialCalls + 2);

    fireEvent.click(await screen.findByText("Resume new work on this computer"));
    fireEvent.click(screen.getByText("Confirm resume"));
    await waitFor(() => expect(screen.queryByTestId("local-estop-banner")).toBeNull());
    // Only resume safety GET + DELETE + useLocalEstop readback GET.
    expect(ipc).toHaveBeenCalledTimes(initialCalls + 5);
  });
});
