// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ScheduledTasksPanel } from "./ScheduledTasksPanel";
import { parseScheduleList, type ScheduleClient } from "./scheduleClient";
import { schedulerSummary } from "./SchedulerStatus";

afterEach(cleanup);

const executing = { mode: "executing", executes: true, degraded: false, reason: null };

function client(list: ScheduleClient["list"], scheduler?: ScheduleClient["scheduler"]): ScheduleClient {
  const unused = vi.fn(() => Promise.reject(new Error("unused")));
  return { list, scheduler, create: unused, edit: unused, run: unused, remove: unused, preview: unused } as ScheduleClient;
}

async function state() {
  return screen.findByTestId("daemon-scheduler-state");
}

describe("daemon scheduler state", () => {
  it("only calls an executing scheduler active", () => {
    expect(schedulerSummary(executing)).toMatchObject({ tone: "active", label: "Active" });
    expect(schedulerSummary({ ...executing, degraded: true, reason: "tick failed" }))
      .toMatchObject({ tone: "active", label: "Active, degraded", detail: "tick failed" });
    expect(schedulerSummary({ ...executing, executes: false })).toMatchObject({ tone: "unknown" });
    expect(schedulerSummary({ ...executing, mode: "disabled", executes: false })).toMatchObject({ tone: "inactive", label: "Disabled" });
    expect(schedulerSummary({ ...executing, mode: "record_only", executes: false })).toMatchObject({ label: "Not launching" });
    expect(schedulerSummary({ ...executing, mode: "edit_only", executes: false })).toMatchObject({ label: "Not running" });
    expect(schedulerSummary({ ...executing, mode: "future_mode", executes: true })).toMatchObject({ tone: "unknown" });
    expect(schedulerSummary(null)).toMatchObject({ tone: "unknown", label: "Unknown" });
  });

  it("shows the scheduler state the schedule list reports", async () => {
    const list = vi.fn(async () => parseScheduleList({ schedules: [], scheduler: executing }));
    const fallback = vi.fn();
    render(<ScheduledTasksPanel client={client(list, fallback)} />);
    const status = await state();
    expect(status.textContent).toContain("Daemon scheduler: Active.");
    expect(status.dataset.tone).toBe("active");
    expect(fallback).not.toHaveBeenCalled();
  });

  it("asks the loop catalog when scheduling is disabled and the list is unavailable", async () => {
    const list = vi.fn(() => Promise.reject(new Error("endpoint_unavailable")));
    const scheduler = vi.fn(async () => ({ mode: "disabled", executes: false, degraded: false, reason: null }));
    render(<ScheduledTasksPanel client={client(list, scheduler)} />);
    const status = await state();
    expect(status.textContent).toContain("Daemon scheduler: Disabled.");
    expect(status.dataset.mode).toBe("disabled");
    expect(scheduler).toHaveBeenCalledTimes(1);
  });

  it("reports an unknown state when the daemon is unreachable", async () => {
    const list = vi.fn(() => Promise.reject(new Error("offline")));
    const scheduler = vi.fn(() => Promise.reject(new Error("offline")));
    render(<ScheduledTasksPanel client={client(list, scheduler)} />);
    const status = await state();
    expect(status.textContent).toContain("Daemon scheduler: Unknown.");
    expect(status.dataset.tone).toBe("unknown");
  });
});
