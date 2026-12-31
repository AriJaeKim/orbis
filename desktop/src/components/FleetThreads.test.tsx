// @vitest-environment jsdom
import { Profiler } from "react";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../generated/v1-client";
import { ViewActive } from "../KeepAlive";
import { apiJson } from "../panelWorkbench/panelFeeds";
import { FleetThreads } from "./FleetThreads";

vi.mock("../panelWorkbench/panelFeeds", () => ({ apiJson: vi.fn() }));
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
  vi.mocked(apiJson).mockReset();
});

it.each(["Fleet view", "window"])("marks readings stale on %s resume and ignores an older completion", async target => {
  vi.useFakeTimers();
  const reading = (name: string) => ({
    hosts: [{ host_id: "desk", host_name: name, status: "online", threads: [] }],
  });
  let finishOld!: (value: ReturnType<typeof reading>) => void;
  vi.mocked(apiJson)
    .mockResolvedValueOnce(reading("Initial"))
    .mockImplementationOnce(() => new Promise(resolve => { finishOld = resolve; }))
    .mockResolvedValueOnce(reading("Current"));
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
  const fleet = (active: boolean) => <ViewActive.Provider value={active}><FleetThreads /></ViewActive.Provider>;
  const { rerender } = render(fleet(true));
  function show(visible: boolean) {
    if (target === "Fleet view") rerender(fleet(visible));
    else {
      hidden.mockReturnValue(!visible);
      fireEvent(document, new Event("visibilitychange"));
    }
  }
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  expect(screen.getByText("0 active")).toBeTruthy();
  show(false);
  await act(async () => { await vi.advanceTimersByTimeAsync(15000); });
  expect(apiJson).toHaveBeenCalledTimes(1);
  show(true);
  expect(screen.getByRole("status").textContent).toMatch(/refreshing/i);
  expect(screen.getByText("Initial")).toBeTruthy();
  expect(screen.queryByText("0 active")).toBeNull();
  show(false);
  show(true);
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  expect(screen.getByText("Current")).toBeTruthy();
  expect(screen.getByText("0 active")).toBeTruthy();
  expect(screen.queryByRole("status")).toBeNull();
  await act(async () => { finishOld(reading("Outdated")); });
  expect(screen.getByText("Current")).toBeTruthy();
  expect(screen.queryByText("Outdated")).toBeNull();
});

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

it("commits only changed poll results, including failure and recovery", async () => {
  vi.useFakeTimers();
  const commits = vi.fn();
  const host = { host_id: "desk", host_name: "Desk", status: "online" };
  const task = { thread_id: "1", source: "local", title: "Build", status: "running",
    provider: null, model: null, current_activity: "Starting" };
  let threads: typeof task[] = [];
  vi.mocked(apiJson).mockImplementation(async () => ({ hosts: [{ ...host, threads: structuredClone(threads) }] }));
  render(<Profiler id="fleet" onRender={commits}><FleetThreads /></Profiler>);
  const tick = (ms = 5000) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  await tick(0);
  expect(screen.getByText("0 active")).toBeTruthy();
  commits.mockClear();
  await tick();
  await tick();
  expect(apiJson).toHaveBeenCalledTimes(3);
  expect(commits).toHaveBeenCalledTimes(0);
  threads = [task];
  await tick();
  expect(screen.getByText("Starting")).toBeTruthy();
  task.current_activity = "Testing";
  await tick();
  expect(screen.getByText("Testing")).toBeTruthy();
  vi.mocked(apiJson).mockRejectedValueOnce(new Error("offline"));
  await tick();
  expect(screen.getByText(/unavailable/)).toBeTruthy();
  await tick();
  expect(screen.getByText("Testing")).toBeTruthy();
  expect(commits).toHaveBeenCalledTimes(4);
});
