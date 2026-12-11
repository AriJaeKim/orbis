import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../../api";
import { browserScheduleRequest, shouldUseBrowserDaemonTransport } from "../../browserDaemonTransport";
import { readScheduledTasksSnapshot, type ScheduledTaskStatus } from "./scheduledTasksModel";

export type Cadence = { kind: "interval"; interval_secs: number } | { kind: "cron"; expression: string };
export interface ScheduleInput { name: string; prompt: string; cadence: Cadence }
export type SchedulePatch = Partial<ScheduleInput> & { status?: "active" | "paused" };

function object(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? value as Record<string, unknown> : {};
}

function readCadence(raw: unknown): Cadence | null {
  const { kind, interval_secs, expression } = object(raw);
  if (kind === "interval" && typeof interval_secs === "number" && Number.isInteger(interval_secs) &&
      interval_secs >= 60 && interval_secs <= 31536000) return { kind, interval_secs };
  if (kind === "cron" && typeof expression === "string" && expression.trim().split(/\s+/).length === 5) {
    return { kind, expression };
  }
  return null;
}

function runStatus(outcome: unknown, count: unknown): ScheduledTaskStatus {
  if (outcome === "ok" || outcome === "succeeded") return "succeeded";
  if (outcome === "failed" || (typeof outcome === "string" && outcome.startsWith("error:"))) return "failed";
  if (outcome === "running") return "running";
  return count === 0 && outcome == null ? "never" : "unknown";
}

export function parseScheduleList(response: unknown) {
  const { schedules } = object(response);
  if (!Array.isArray(schedules)) throw new Error("Invalid schedule list");
  const editors = new Map<string, ScheduleInput>();
  const rows = schedules.map(value => {
    const row = object(value);
    const { id, name, prompt, status } = row;
    const cadence = readCadence(row.cadence);
    if (typeof id !== "string" || !/^[a-zA-Z0-9][a-zA-Z0-9_-]*$/.test(id) || id === "preview" ||
        typeof name !== "string" || !name.trim() || typeof prompt !== "string" || !prompt.trim() ||
        !cadence || (status !== "active" && status !== "paused" && status !== "completed")) return { id };
    editors.set(id, { name, prompt, cadence });
    return { id, title: name, enabled: status === "active", completed: status === "completed",
      nextRun: status === "active" ? row.next_run_at_ms : null,
      lastRun: row.last_run_at_ms ?? null, runCount: row.run_count,
      status: runStatus(row.last_outcome, row.run_count),
      scheduleSummary: cadence.kind === "interval" ? `Every ${cadence.interval_secs} seconds` : `UTC cron: ${cadence.expression}` };
  });
  const snapshot = readScheduledTasksSnapshot(rows)!;
  const validIds = new Set(snapshot.tasks.map(task => task.id));
  for (const id of editors.keys()) if (!validIds.has(id)) editors.delete(id);
  return { snapshot, editors };
}

type ScheduleRequest =
  | { operation: "list" }
  | { operation: "create"; payload: ScheduleInput }
  | { operation: "edit"; id: string; payload: SchedulePatch }
  | { operation: "delete" | "run"; id: string }
  | { operation: "preview"; payload: { cadence: Cadence; time_zone: string; count: number } };

const request = (req: ScheduleRequest): Promise<unknown> => {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserScheduleRequest(req);
  }
  return invoke<unknown>("daemon_schedule", { request: req });
};

export const scheduleClient = {
  list: async () => parseScheduleList(await request({ operation: "list" })),
  create: (payload: ScheduleInput) => request({ operation: "create", payload }),
  edit: (id: string, payload: SchedulePatch) => request({ operation: "edit", id, payload }),
  remove: (id: string) => request({ operation: "delete", id }),
  run: (id: string) => request({ operation: "run", id }),
  async preview(cadence: Cadence, zone: string): Promise<string[]> {
    const { occurrences } = object(await request({ operation: "preview", payload: { cadence, time_zone: zone, count: 3 } }));
    if (!Array.isArray(occurrences) || occurrences.length !== 3) throw new Error("Invalid schedule preview");
    return occurrences.map(item => {
      const { display } = object(item);
      if (typeof display !== "string" || !display.trim()) throw new Error("Invalid preview occurrence");
      return display;
    });
  },
};
export type ScheduleClient = typeof scheduleClient;
export type ScheduleList = ReturnType<typeof parseScheduleList>;
