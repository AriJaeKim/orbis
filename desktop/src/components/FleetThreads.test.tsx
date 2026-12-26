// @vitest-environment jsdom
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../generated/v1-client";
import { apiJson } from "../panelWorkbench/panelFeeds";
import { FleetThreads } from "./FleetThreads";

vi.mock("../panelWorkbench/panelFeeds", () => ({ apiJson: vi.fn() }));
afterEach(cleanup);

it("groups live work by computer and keeps offline counts unknown", async () => {
  vi.mocked(apiJson).mockResolvedValue({
    hosts: [
      { host_id: "local", host_name: "Local", status: "online", is_local: true, threads: [] },
      { host_id: "desk.net", host_name: "Desk", status: "online", threads: [{
        thread_id: "work", title: "Review", model: "Model A", provider: "codex", source: "t3",
        status: "running", current_activity: "Checking callers",
      }] },
      { host_id: "busy.net", host_name: "Busy", status: "pending", threads: null },
      { host_id: "other.net", host_name: "Other", status: "offline", threads: null },
    ],
  });
  render(<FleetThreads />);
  const desk = await screen.findByRole("region", { name: "Desk" });
  expect(apiJson).toHaveBeenCalledWith("GET", V1_ROUTES.getFleetThreads);
  expect(desk.querySelector("[data-host-name=Desk]")).toBeTruthy();
  for (const text of ["1 active", "Review", "Model A", "running", "Checking callers"]) {
    expect(within(desk).getByText(text)).toBeTruthy();
  }
  const busy = screen.getByRole("region", { name: "Busy" });
  expect(within(busy).getByText("pending")).toBeTruthy();
  expect(busy.textContent).not.toContain("0 active");
  const other = screen.getByRole("region", { name: "Other" });
  expect(within(other).getByText("offline")).toBeTruthy();
  expect(other.textContent).not.toContain("0 active");
});
