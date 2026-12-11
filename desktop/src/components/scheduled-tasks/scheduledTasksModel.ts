export type ScheduledTaskStatus = "succeeded" | "failed" | "running" | "never" | "unknown";
export type ScheduledTaskFilter = "All" | "Enabled" | "Paused" | "Failed";

/** Display metadata only. Title and summary must come from scheduler display
 * fields, never from free-form execution inputs or credential values. */
export interface ScheduledTask {
  readonly id: string;
  readonly title: string;
  readonly enabled: boolean;
  readonly completed?: boolean;
  readonly scheduleSummary: string;
  /** Unix timestamps in milliseconds. */
  readonly nextRun: number | null;
  readonly lastRun: number | null;
  readonly status: ScheduledTaskStatus;
  readonly runCount: number | null;
}

export const scheduledTaskFilters: readonly ScheduledTaskFilter[] = [
  "All", "Enabled", "Paused", "Failed",
];

export const scheduledTaskStatusLabels: Record<ScheduledTaskStatus, string> = {
  succeeded: "Succeeded",
  failed: "Failed",
  running: "Running",
  never: "Never",
  unknown: "Unavailable",
};

function isTaskStatus(value: unknown): value is ScheduledTaskStatus {
  return typeof value === "string" &&
    Object.prototype.hasOwnProperty.call(scheduledTaskStatusLabels, value);
}

function isTimestamp(value: unknown): value is number | null {
  return value === null ||
    (typeof value === "number" && Number.isSafeInteger(value) && Math.abs(value) <= 8.64e15);
}

export interface ScheduledTasksSnapshot {
  readonly tasks: ScheduledTask[];
  readonly omittedCount: number;
}

function parseScheduledTaskRow(row: unknown, idCounts: ReadonlyMap<string, number>): ScheduledTask | null {
  if (!row || typeof row !== "object" || Array.isArray(row)) return null;
  const { id, title, enabled, completed, scheduleSummary, nextRun, lastRun, status, runCount } = row as Record<string, unknown>;
  if (typeof id !== "string" || !id.trim() || idCounts.get(id) !== 1 ||
      typeof title !== "string" || !title.trim() ||
      typeof enabled !== "boolean" ||
      (completed !== undefined && typeof completed !== "boolean") ||
      typeof scheduleSummary !== "string" || !scheduleSummary.trim() ||
      !isTimestamp(nextRun) || !isTimestamp(lastRun) ||
      !isTaskStatus(status) ||
      (runCount !== null && (typeof runCount !== "number" || !Number.isSafeInteger(runCount) || runCount < 0))) {
    return null;
  }
  return { id, title, enabled, ...(completed ? { completed: true } : {}), scheduleSummary, nextRun, lastRun, status, runCount };
}

/** Validate individual rows, omit malformed or duplicate-ID records, and copy only display fields. */
export function readScheduledTasksSnapshot(snapshot: unknown): ScheduledTasksSnapshot | null {
  if (!Array.isArray(snapshot)) return null;

  const idCounts = new Map<string, number>();
  for (const row of snapshot) {
    if (!row || typeof row !== "object" || Array.isArray(row)) continue;
    const { id } = row as Record<string, unknown>;
    if (typeof id === "string" && id.trim()) {
      idCounts.set(id, (idCounts.get(id) ?? 0) + 1);
    }
  }

  const tasks: ScheduledTask[] = [];
  let omittedCount = 0;
  for (const row of snapshot) {
    const task = parseScheduledTaskRow(row, idCounts);
    if (task === null) {
      omittedCount += 1;
    } else {
      tasks.push(task);
    }
  }
  return { tasks, omittedCount };
}

/** Return valid, uniquely identified tasks from a snapshot, or null for non-array responses. */
export function readScheduledTasks(snapshot: unknown): ScheduledTask[] | null {
  return readScheduledTasksSnapshot(snapshot)?.tasks ?? null;
}

export function filterScheduledTasks(
  tasks: readonly ScheduledTask[],
  filter: ScheduledTaskFilter,
): readonly ScheduledTask[] {
  switch (filter) {
    case "All": return tasks;
    case "Enabled": return tasks.filter((task) => task.enabled);
    case "Paused": return tasks.filter((task) => !task.enabled && !task.completed);
    case "Failed": return tasks.filter((task) => task.status === "failed");
  }
}
