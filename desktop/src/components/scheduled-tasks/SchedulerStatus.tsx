import type { LoopScheduler } from "./loopsClient";

/// The daemon scheduler's live state, as `GET /v1/schedules` or `GET /v1/loops/catalog` report it under `scheduler`.
/// Only `executes: true` is shown as active; any other or missing state says that nothing is launched.

export interface SchedulerSummary {
  tone: "active" | "inactive" | "unknown";
  label: string;
  detail: string;
}

const INACTIVE: Readonly<Record<string, Omit<SchedulerSummary, "tone">>> = {
  disabled: { label: "Disabled", detail: "Daemon scheduling is turned off, so no schedule runs." },
  store_unavailable: { label: "Unavailable", detail: "The daemon cannot read its schedule store, so nothing is scheduled." },
  edit_only: { label: "Not running", detail: "Schedules can be edited, but this daemon runs no scheduler tick." },
  record_only: { label: "Not launching", detail: "Due runs are recorded, but the daemon launches nothing." },
};

export function schedulerSummary(scheduler: LoopScheduler | null): SchedulerSummary {
  if (!scheduler) {
    return { tone: "unknown", label: "Unknown", detail: "The daemon did not report its scheduler state. Check that it is running." };
  }
  if (scheduler.executes && scheduler.mode === "executing") {
    return scheduler.degraded
      ? { tone: "active", label: "Active, degraded", detail: scheduler.reason ?? "The latest scheduler tick hit an error." }
      : { tone: "active", label: "Active", detail: "Due schedules launch on this daemon." };
  }
  const known = INACTIVE[scheduler.mode];
  return known
    ? { tone: "inactive", ...known }
    : { tone: "unknown", label: "Unknown", detail: `The daemon reported scheduler mode "${scheduler.mode}", so runs are not assumed to launch.` };
}

export function SchedulerStatus({ scheduler }: { scheduler: LoopScheduler | null }) {
  const summary = schedulerSummary(scheduler);
  return (
    <p className="scheduled-tasks__scheduler" role="status" data-testid="daemon-scheduler-state" data-tone={summary.tone}
      data-mode={scheduler?.mode ?? "unknown"}>
      <strong>Daemon scheduler: {summary.label}.</strong> {summary.detail}
    </p>
  );
}
