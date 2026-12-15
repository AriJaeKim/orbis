import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../../api";
import { browserScheduleRequest, shouldUseBrowserDaemonTransport } from "../../browserDaemonTransport";
import { loopsClient, readScheduler, type LoopScheduler } from "./loopsClient";
import { readScheduledTasksSnapshot, type ScheduledTaskStatus } from "./scheduledTasksModel";

export type Cadence = { kind: "interval"; interval_secs: number } | { kind: "cron"; expression: string };
/// How a run is delivered: posted to a console thread, handed to a delegate agent, or sent straight to a provider.
export type ScheduleRoute = "console" | "delegate" | "direct";
export const SCHEDULE_ROUTES: readonly ScheduleRoute[] = ["console", "delegate", "direct"];
export const COMPUTE_PHASES = ["observe", "dedup", "audit", "triage", "build"] as const;
export const AUTHOR_PROVIDERS = ["claude", "codex", "antigravity", "bonsai"] as const;
export const MAX_STALL_COUNT = 0xffffffff;
export interface ComputeContext {
  phase: typeof COMPUTE_PHASES[number];
  stall_count: number;
  conflict: boolean;
  high_risk: boolean;
  blind_review: boolean;
  author_provider?: typeof AUTHOR_PROVIDERS[number];
}

export function readCompute(value: unknown): ComputeContext | undefined {
  if (value == null) return;
  const raw = object(value);
  const phase = COMPUTE_PHASES.find(p => p === (raw.phase ?? "triage"));
  const author = AUTHOR_PROVIDERS.find(p => p === raw.author_provider);
  const count = raw.stall_count ?? 0;
  if (!phase || typeof count !== "number" || !Number.isInteger(count) || count < 0 || count > MAX_STALL_COUNT ||
      (raw.author_provider != null && !author) || typeof value !== "object" || Array.isArray(value) ||
      ["conflict", "high_risk", "blind_review"].some(k => k in raw && typeof raw[k] !== "boolean")) {
    throw new Error("Invalid schedule compute context");
  }
  return { phase, stall_count: count, conflict: raw.conflict === true, high_risk: raw.high_risk === true,
    blind_review: raw.blind_review === true, ...(author && { author_provider: author }) };
}

export interface ScheduleInput {
  compute?: ComputeContext | null;
  name: string;
  prompt: string;
  cadence: Cadence;
  /// Provider and model ids. Empty or absent means the daemon default.
  provider?: string;
  model?: string;
  /// Sent to the daemon as `execution_mode`.
  route?: ScheduleRoute;
}
export type SchedulePatch = Partial<Omit<ScheduleInput, "route">> & { status?: "active" | "paused"; execution_mode?: ScheduleRoute };

/// Daemon rule for provider and model ids: up to 128 of `A-Z a-z 0-9 - _ : .`.
export const SCHEDULE_ID_PATTERN = /^[A-Za-z0-9_:.-]{1,128}$/;
/// Local providers cannot take a delegate run (the daemon rejects them).
export const NON_DELEGATE_PROVIDERS = new Set(["bonsai", "ollama", "freehand"]);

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
  const { schedules, scheduler } = object(response);
  if (!Array.isArray(schedules)) throw new Error("Invalid schedule list");
  const editors = new Map<string, ScheduleInput>();
  const rows = schedules.map(value => {
    const row = object(value);
    const { id, name, prompt, status } = row;
    const cadence = readCadence(row.cadence);
    if (typeof id !== "string" || !/^[a-zA-Z0-9][a-zA-Z0-9_-]*$/.test(id) || id === "preview" ||
        typeof name !== "string" || !name.trim() || typeof prompt !== "string" || !prompt.trim() ||
        !cadence || (status !== "active" && status !== "paused" && status !== "completed")) return { id };
    const editor: ScheduleInput = { name, prompt, cadence };
    if (typeof row.provider === "string" && row.provider) editor.provider = row.provider;
    if (typeof row.model === "string" && row.model) editor.model = row.model;
    if (row.execution_mode === "console" || row.execution_mode === "delegate" || row.execution_mode === "direct") {
      editor.route = row.execution_mode;
    }
    if (row.compute != null) editor.compute = readCompute(row.compute);
    editors.set(id, editor);
    return { id, title: name, enabled: status === "active", completed: status === "completed",
      nextRun: status === "active" ? row.next_run_at_ms : null,
      lastRun: row.last_run_at_ms ?? null, runCount: row.run_count,
      status: runStatus(row.last_outcome, row.run_count),
      scheduleSummary: cadence.kind === "interval" ? `Every ${cadence.interval_secs} seconds` : `UTC cron: ${cadence.expression}` };
  });
  const snapshot = readScheduledTasksSnapshot(rows)!;
  const validIds = new Set(snapshot.tasks.map(task => task.id));
  for (const id of editors.keys()) if (!validIds.has(id)) editors.delete(id);
  return { snapshot, editors, scheduler: readScheduler(scheduler) };
}

type ScheduleRequest =
  | { operation: "list" }
  | { operation: "create"; payload: CreatePayload }
  | { operation: "edit"; id: string; payload: SchedulePatch }
  | { operation: "delete" | "run"; id: string }
  | { operation: "preview"; payload: { cadence: Cadence; time_zone: string; count: number } };

type CreatePayload = Omit<ScheduleInput, "route"> & { execution_mode?: ScheduleRoute };

/// Builds the create body: blank provider and model are left out so the daemon applies its defaults.
export function createPayload({ route, provider, model, ...rest }: ScheduleInput): CreatePayload {
  const payload: CreatePayload = { ...rest };
  if (provider?.trim()) payload.provider = provider.trim();
  if (model?.trim()) payload.model = model.trim();
  if (route) payload.execution_mode = route;
  return payload;
}

/// Builds the edit body from the fields that changed. A cleared provider or model is sent as "", which the
/// daemon stores as "use the default".
export function schedulePatch(before: ScheduleInput, after: ScheduleInput): SchedulePatch {
  const patch: SchedulePatch = {};
  if (JSON.stringify(before.compute ?? null) !== JSON.stringify(after.compute ?? null)) patch.compute = after.compute ?? null;
  if (after.name !== before.name) patch.name = after.name;
  if (after.prompt !== before.prompt) patch.prompt = after.prompt;
  if (JSON.stringify(after.cadence) !== JSON.stringify(before.cadence)) patch.cadence = after.cadence;
  if ((after.provider ?? "") !== (before.provider ?? "")) patch.provider = after.provider ?? "";
  if ((after.model ?? "") !== (before.model ?? "")) patch.model = after.model ?? "";
  if ((after.route ?? "console") !== (before.route ?? "console")) patch.execution_mode = after.route ?? "console";
  return patch;
}

const request = (req: ScheduleRequest): Promise<unknown> => {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserScheduleRequest(req);
  }
  return invoke<unknown>("daemon_schedule", { request: req });
};

export const scheduleClient = {
  list: async () => parseScheduleList(await request({ operation: "list" })),
  create: (input: ScheduleInput) => request({ operation: "create", payload: createPayload(input) }),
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
  /// The scheduler state when the schedule list itself fails, for example because daemon scheduling is disabled
  /// (`503`). The loops catalog still reports the scheduler mode then.
  scheduler: async (): Promise<LoopScheduler | null> => (await loopsClient.list()).scheduler,
};
export type ScheduleClient = Omit<typeof scheduleClient, "scheduler"> & Partial<Pick<typeof scheduleClient, "scheduler">>;
export type ScheduleList = ReturnType<typeof parseScheduleList>;
