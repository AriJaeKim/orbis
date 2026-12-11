import { invoke } from "@tauri-apps/api/core";
import { afterEach, describe, expect, it, vi } from "vitest";
import { parseScheduleList, scheduleClient } from "./scheduleClient";
import { filterScheduledTasks } from "./scheduledTasksModel";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
afterEach(() => vi.resetAllMocks());
const cadence = { kind: "cron", expression: "0 9 * * *" } as const;
const input = { name: "Morning", prompt: "Private prompt", cadence };
const row = { ...input, id: "sched-1", status: "active", next_run_at_ms: 1000, run_count: 0 };

describe("schedule bridge client", () => {
  it("sends all operations through the native command with daemon field names", async () => {
    const ipc = vi.mocked(invoke);
    ipc.mockResolvedValueOnce({ schedules: [row] }).mockResolvedValue({});
    const list = await scheduleClient.list();
    expect(list.snapshot.tasks[0]).toMatchObject({ title: "Morning", status: "never", enabled: true, nextRun: 1000 });
    expect(list.snapshot.tasks[0]).not.toHaveProperty("prompt");
    await scheduleClient.create(input);
    await scheduleClient.edit(row.id, { status: "paused" });
    await scheduleClient.run(row.id);
    await scheduleClient.remove(row.id);
    ipc.mockResolvedValueOnce({ occurrences: ["first", "second", "third"].map(display => ({ display })) });
    expect(await scheduleClient.preview(cadence, "Europe/Paris")).toEqual(["first", "second", "third"]);
    expect(ipc.mock.calls).toEqual([
      { operation: "list" }, { operation: "create", payload: input },
      { operation: "edit", id: row.id, payload: { status: "paused" } }, { operation: "run", id: row.id },
      { operation: "delete", id: row.id },
      { operation: "preview", payload: { cadence, time_zone: "Europe/Paris", count: 3 } },
    ].map(request => ["daemon_schedule", { request }]));
  });

  it("omits malformed records and every copy of colliding IDs from the list and edit controls", () => {
    const list = parseScheduleList({ schedules: [row, { ...row, cadence: false }, { ...row, id: "../test" },
      { ...row, id: "valid", run_count: 2, last_outcome: "unrecognized" }] });
    expect(list.snapshot.omittedCount).toBe(3);
    expect(list.snapshot.tasks.map(t => [t.id, t.status])).toEqual([["valid", "unknown"]]);
    expect([...list.editors.keys()]).toEqual(["valid"]);
  });

  it("rejects malformed list and preview envelopes", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({}).mockResolvedValueOnce({ occurrences: [{ display: "one" }] });
    await expect(scheduleClient.list()).rejects.toThrow();
    await expect(scheduleClient.preview(cadence, "UTC")).rejects.toThrow();
  });

  it("keeps completed records out of Paused and suppresses inactive next-run timestamps", () => {
    const list = parseScheduleList({ schedules: [{ ...row, status: "completed" }, { ...row, id: "paused", status: "paused" }] });
    expect(list.snapshot.tasks.map(t => t.nextRun)).toEqual([null, null]);
    expect(filterScheduledTasks(list.snapshot.tasks, "Paused").map(t => t.id)).toEqual(["paused"]);
  });

  it.each(["unreachable", "404", "503"])("propagates daemon failure %s without retrying a write", async code => {
    vi.mocked(invoke).mockRejectedValue({ code });
    await expect(scheduleClient.run(row.id)).rejects.toEqual({ code });
    expect(invoke).toHaveBeenCalledTimes(1);
  });
});
