// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "../../App";
import { ScheduledTasksPanel } from "./ScheduledTasksPanel";
import type { ScheduledTask } from "./scheduledTasksModel";
import { parseScheduleList, type ScheduleInput, type SchedulePatch } from "./scheduleClient";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn((command: string) => command === "daemon_schedule" ? new Promise(() => {}) : Promise.resolve()),
}));

const baseTask: ScheduledTask = {
  id: "daily",
  title: "Daily report",
  enabled: true,
  scheduleSummary: "Every day at 09:00",
  nextRun: Date.UTC(2026, 11, 8, 9),
  lastRun: null,
  status: "never",
  runCount: 0,
};

afterEach(cleanup);

describe("ScheduledTasksPanel interaction", () => {
  it("mounts the live panel from Work with a loading state", async () => {
    localStorage.setItem("fw_desktop_onboarding_v1", JSON.stringify({ completed: true }));
    try {
      render(<App />);
      fireEvent.click(screen.getByRole("tab", { name: "Work" }));
      fireEvent.click(screen.getByRole("button", { name: "Schedules & loops" }));
      expect(await screen.findByText("Loading schedules…")).toBeTruthy();
      const panel = screen.getByRole("tabpanel");
      expect(panel.id).toBe("panel-work");
      expect(panel.textContent).toContain("Scheduled Tasks");
      expect(screen.getByRole("button", { name: "+ New Schedule" })).toBeTruthy();
    } finally {
      localStorage.removeItem("fw_desktop_onboarding_v1");
    }
  });

  it("keeps invalid and colliding-ID rows out of action controls with zero callbacks for rejected IDs", () => {
    const onEnabledChange = vi.fn();
    const fixture: unknown[] = [
      { ...baseTask, id: "valid-1", title: "Valid Task", enabled: true },
      { ...baseTask, id: "shared-id", title: "Valid Colliding", enabled: true },
      { ...baseTask, id: "shared-id", title: "Malformed Colliding", status: "invalid" },
      { ...baseTask, id: "bad-row", title: "Malformed Row", enabled: "true" },
    ];

    render(
      <ScheduledTasksPanel
        tasks={fixture as readonly ScheduledTask[]}
        onEnabledChange={onEnabledChange}
      />,
    );

    const checkboxes = screen.getAllByRole("checkbox");
    expect(checkboxes).toHaveLength(1);
    expect(screen.getByLabelText("Enabled for Valid Task")).toBeTruthy();
    expect(screen.queryByLabelText("Enabled for Valid Colliding")).toBeNull();
    expect(screen.queryByLabelText("Enabled for Malformed Colliding")).toBeNull();
    expect(screen.queryByLabelText("Enabled for Malformed Row")).toBeNull();

    fireEvent.click(checkboxes[0]);
    expect(onEnabledChange).toHaveBeenCalledTimes(1);
    expect(onEnabledChange).toHaveBeenCalledWith("valid-1", false);
    for (const [calledId] of onEnabledChange.mock.calls) {
      expect(calledId).not.toBe("shared-id");
      expect(calledId).not.toBe("bad-row");
    }

    const notices = document.querySelectorAll(".scheduled-tasks__notice");
    expect(notices).toHaveLength(1);
    expect(notices[0].textContent).toContain("3 records omitted");
    expect(notices[0].textContent).toContain("Refresh");
  });

  it("renders 96 valid tasks and 1 notice for a 100-row fixture in the DOM", () => {
    const onEnabledChange = vi.fn();
    const validRows = Array.from({ length: 96 }, (_, index) => ({
      ...baseTask,
      id: `task-${index + 1}`,
      title: `Task ${index + 1}`,
    }));
    const fixture: unknown[] = [
      ...validRows,
      { ...baseTask, id: "bad-1", nextRun: Number.NaN },
      { ...baseTask, id: "bad-2", scheduleSummary: "   " },
      { ...baseTask, id: "dup", title: "Dup 1" },
      { ...baseTask, id: "dup", title: "Dup 2" },
    ];

    render(
      <ScheduledTasksPanel
        tasks={fixture as readonly ScheduledTask[]}
        onEnabledChange={onEnabledChange}
      />,
    );

    expect(screen.getAllByRole("checkbox")).toHaveLength(96);
    const notices = document.querySelectorAll(".scheduled-tasks__notice");
    expect(notices).toHaveLength(1);
    expect(notices[0].textContent).toContain("4 records omitted");
    expect(notices[0].textContent).toContain("Refresh");
  });
});

function harness() {
  const cadence = { kind: "interval", interval_secs: 120 } as const;
  const seed = { id: "a", name: "Report", prompt: "original prompt", cadence, status: "active", run_count: 0, next_run_at_ms: 1000 };
  let records: (ScheduleInput & Pick<typeof seed, "id" | "status" | "run_count" | "next_run_at_ms">)[] = [seed];
  const client = {
    list: vi.fn(async () => parseScheduleList({ schedules: records })),
    create: vi.fn(async (input: ScheduleInput) => { records.push({ ...seed, ...input, id: "b" }); }),
    edit: vi.fn(async (id: string, patch: SchedulePatch) => {
      records = records.map(record => record.id === id ? { ...record, ...patch } : record);
    }),
    remove: vi.fn(async (id: string) => { records = records.filter(record => record.id !== id); }),
    run: vi.fn(async (_id: string) => {}),
    preview: vi.fn(async (_cadence: ScheduleInput["cadence"], zone: string) => [1, 2, 3].map(n => zone + " run " + n)),
  };
  return client;
}

const click = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
const change = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });

describe("live schedule controls", () => {
  it("edits and clears an existing schedule's compute context", async () => {
    const client = harness();
    render(<ScheduledTasksPanel client={client} />);
    await screen.findByText("Report");
    click("Edit");
    change("Auto compute phase", "audit");
    change("Consecutive stalls", "1");
    fireEvent.click(screen.getByLabelText("blind review"));
    change("Author provider", "claude");
    await screen.findByText(/run 3$/);
    click("Save");
    await waitFor(() => expect(client.edit).toHaveBeenCalledWith("a", { compute: {
      phase: "audit", stall_count: 1, high_risk: false, conflict: false, blind_review: true, author_provider: "claude",
    } }));
    click("Edit");
    expect((screen.getByLabelText("Auto compute phase") as HTMLSelectElement).value).toBe("audit");
    click("Clear compute context");
    await screen.findByText(/run 3$/);
    click("Save");
    await waitFor(() => expect(client.edit).toHaveBeenLastCalledWith("a", { compute: null }));
  });

  it("creates an interval in minutes, edits only the changed fields, and previews UTC cron in the chosen timezone", async () => {
    const client = harness();
    render(<ScheduledTasksPanel client={client} />);
    await screen.findByText("Report");
    click("+ New Schedule");
    change("Title", "Lunch");
    change("Every", "15");
    change("Prompt", "make report");
    change("Preview timezone", "UTC");
    await screen.findByText("UTC run 3");
    click("Save");
    await screen.findByText("Lunch");
    expect(client.create).toHaveBeenCalledWith({ name: "Lunch", prompt: "make report", cadence: { kind: "interval", interval_secs: 900 } });
    fireEvent.click(screen.getAllByRole("button", { name: "Edit" })[1]);
    expect((screen.getByLabelText("Prompt") as HTMLTextAreaElement).value).toBe("make report");
    change("Cadence", "cron");
    change("Cron expression (5 fields, UTC)", "0 12 * * 1");
    change("Preview timezone", "America/Los_Angeles");
    await screen.findByText("America/Los_Angeles run 3");
    expect(client.preview).toHaveBeenLastCalledWith({ kind: "cron", expression: "0 12 * * 1" }, "America/Los_Angeles");
    click("Save");
    await screen.findByText("UTC cron: 0 12 * * 1");
    expect(client.edit).toHaveBeenCalledWith("b", { cadence: { kind: "cron", expression: "0 12 * * 1" } });
  });

  it("pauses and resumes under filters, locks Run Now in flight, and only deletes after confirmation", async () => {
    const client = harness();
    let finish!: () => void;
    client.run.mockImplementationOnce(() => new Promise<void>(resolve => { finish = resolve; }));
    render(<ScheduledTasksPanel client={client} />);
    await screen.findByText("Report");
    click("Pause");
    await screen.findByRole("button", { name: "Resume" });
    click("Paused"); click("Resume");
    await screen.findByText("No tasks match this filter.");
    expect(client.edit.mock.calls).toEqual([["a", { status: "paused" }], ["a", { status: "active" }]]);
    click("All"); click("Run Now");
    expect((screen.getByRole("button", { name: "Running…" }) as HTMLButtonElement).disabled).toBe(true);
    await act(async () => finish());
    expect(client.run).toHaveBeenCalledExactlyOnceWith("a");
    click("Delete"); click("Cancel");
    expect(client.remove).not.toHaveBeenCalled();
    click("Delete"); click("Confirm delete");
    await screen.findByText("No scheduled tasks.");
    expect(client.remove).toHaveBeenCalledExactlyOnceWith("a");
  });

  it("supports retry after an unavailable list and preserves the draft after a save error", async () => {
    const client = harness();
    client.list.mockRejectedValueOnce({ code: "unreachable" });
    client.create.mockRejectedValueOnce({ code: "http_error" });
    render(<ScheduledTasksPanel client={client} />);
    await screen.findByText(/Scheduled tasks are unavailable/);
    click("Refresh"); await screen.findByText("Report"); click("+ New Schedule");
    change("Title", "Keep draft"); change("Prompt", "keep body"); change("Preview timezone", "UTC");
    await screen.findByText("UTC run 3");
    click("Save");
    await screen.findByRole("alert");
    expect(screen.getByDisplayValue("keep body")).toBeTruthy();
    click("Cancel");
    expect(screen.queryByRole("form")).toBeNull();
  });

  it("ignores a stale preview and disables save for invalid or unavailable previews", async () => {
    const client = harness();
    let finish!: (runs: string[]) => void;
    client.preview.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    render(<ScheduledTasksPanel client={client} />);
    await screen.findByText("Report"); click("+ New Schedule");
    await waitFor(() => expect(client.preview).toHaveBeenCalledTimes(1));
    change("Unit", "seconds"); change("Every", "75"); change("Preview timezone", "Asia/Tokyo");
    await screen.findByText("Asia/Tokyo run 3");
    await act(async () => finish(["old 1", "old 2", "old 3"]));
    expect(screen.queryByText("old 1")).toBeNull();
    expect(client.preview).toHaveBeenLastCalledWith({ kind: "interval", interval_secs: 75 }, "Asia/Tokyo");
    client.preview.mockRejectedValueOnce({ code: "http_error" });
    change("Preview timezone", "unknown");
    await screen.findByText(/Preview unavailable/);
    change("Title", "Test"); change("Prompt", "Test");
    expect((screen.getByRole("button", { name: "Save" }) as HTMLButtonElement).disabled).toBe(true);
    click("Retry preview");
    await screen.findByText("unknown run 3");
    expect((screen.getByRole("button", { name: "Save" }) as HTMLButtonElement).disabled).toBe(false);
    change("Every", "5"); await screen.findByText(/60 seconds to 365 days/);
    expect(client.create).not.toHaveBeenCalled();
  });
});
