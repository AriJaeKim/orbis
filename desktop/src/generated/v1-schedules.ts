// GENERATED â€” DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type { V1Queries } from "./v1-threads";
import type { ActionsMode } from "./v1-work";
export type CreateScheduleRequest = {
  actions_mode?: ActionsMode;
  auto_retire?: boolean;
  backlog_repo?: string | null;
  cadence: ScheduleCadence;
  category?: ScheduleCategory | null;
  client_request_id?: string;
  compute?: Record<string, unknown> | null;
  core_id?: string | null;
  execution_mode?: ExecutionMode;
  max_iterations?: number | null;
  model?: string | null;
  monitor?: ScheduleMonitor | null;
  name: string;
  prompt: string;
  provider?: string | null;
  read_only?: boolean;
  reasoning_effort?: string | null;
  route?: RunRoute;
  status?: InitialScheduleStatus | null;
  target_node?: string | null;
  target_thread_id?: string | null;
  timezone?: string | null;
  use_schedule_provider?: boolean;
};
export type ExecutionMode = "console" | "delegate" | "direct";
export type InitialScheduleStatus = "active" | "paused";
export type LoopCatalogResponse = {
  calibration: unknown;
  groups: LoopGroups;
  loops: Array<LoopEntry>;
  scheduler: Scheduler;
  schema_version: number;
  updated_at_ms: number;
};
export type LoopCategory = "improvement" | "autopilot";
export type LoopEdit = {
  actions_mode?: ActionsMode;
  cadence?: string | null;
  category?: LoopCategory;
  compute?: Record<string, unknown> | null;
  enabled?: boolean;
  id: string;
  name?: string;
  prompt?: string;
  provider?: string | null;
} & (
  { "actions_mode": ActionsMode }
  | { "cadence": string | null }
  | { "category": LoopCategory }
  | { "compute": Record<string, unknown> | null }
  | { "enabled": boolean }
  | { "name": string }
  | { "prompt": string }
  | { "provider": string | null }
);
export type LoopEntry = {
  cadence: string;
  category: string;
  effective_active: boolean;
  enabled: boolean;
  id: string;
  name: string;
  opted_in: boolean;
  prompt: string;
  provider: string;
  updated_at_ms: number;
  [key: string]: unknown;
};
export type LoopGroups = {
  autopilot: Array<LoopEntry>;
  improvement: Array<LoopEntry>;
};
export type LoopRequest = {
  id: string;
  run_now: true;
} | {
  id: string;
  reset: true;
} | LoopEdit;
export type LoopResponse = {
  id: string;
  occurrence_id: string;
  ok: boolean;
  queued: boolean;
  schema_version: number;
} | {
  groups: LoopGroups;
  loop: LoopEntry;
  ok: boolean;
  scheduler: Scheduler;
  schema_version: number;
  updated_at_ms: number;
};
export type NotepadEntry = {
  key: string;
  updated_at_ms: number;
  value: string;
};
export type RunRoute = "thread" | "work_thread" | "backlog";
export type RunScheduleRequest = Record<string, never>;
export type Schedule = {
  cadence: ScheduleCadence;
  category: ScheduleCategory;
  created_at_ms: number;
  execution_mode: ExecutionMode;
  id: string;
  model?: string | null;
  name: string;
  next_run_at_ms?: number | null;
  prompt?: string | null;
  prompt_len?: number | null;
  prompt_preview?: string | null;
  provider?: string | null;
  run_count: number;
  status: ScheduleStatus;
  [key: string]: unknown;
};
export type ScheduleCadence = {
  interval_secs: number;
  kind: "interval";
} | {
  expression: string;
  kind: "cron";
};
export type ScheduleCategory = "autopilot" | "custom_loop_improvement" | "custom_loop_autopilot" | "model_calibration" | "custom";
export type ScheduleCounts = {
  active: number;
  completed: number;
  paused: number;
  total: number;
};
export type ScheduleIncident = {
  acknowledged_at_ms?: number | null;
  failure_count: number;
  id: number;
  kind: ScheduleIncidentKind;
  last_failure_at_ms: number;
  occurrence_id: string;
  opened_at_ms: number;
  reason?: string | null;
  resolution?: ScheduleIncidentResolution | null;
  resolved_at_ms?: number | null;
  run_number: number;
  schedule_id: string;
  schedule_name: string;
  status: ScheduleIncidentStatus;
};
export type ScheduleIncidentKind = "failure" | "timeout" | "monitor_failure" | "stalled";
export type ScheduleIncidentResolution = "recovered" | "manual";
export type ScheduleIncidentResponse = {
  incident: ScheduleIncident;
  schema_version: number;
};
export type ScheduleIncidentStatus = "open" | "acknowledged" | "resolved";
export type ScheduleIncidentUpdate = "acknowledged" | "resolved";
export type ScheduleIncidentsResponse = {
  incidents: Array<ScheduleIncident>;
  schema_version: number;
  unresolved_count: number;
};
export type ScheduleMonitor = {
  args?: Array<string>;
  command: string;
  timeout_ms?: number | null;
  working_dir?: string | null;
};
export type ScheduleNotepad = {
  entries: Array<NotepadEntry>;
  max_key_chars: number;
  max_total_bytes: number;
  max_value_bytes: number;
  schedule_id: string;
  total_bytes: number;
};
export type ScheduleNotepadResponse = {
  notepad: ScheduleNotepad;
  schema_version: number;
};
export type ScheduleQueued = {
  occurrence_id?: string | null;
  queued: boolean;
  run_status: string;
  schedule: Schedule;
  schema_version: number;
};
export type ScheduleResponse = {
  schedule: Schedule;
  schema_version: number;
};
export type ScheduleStatus = "active" | "paused" | "completed";
export type Scheduler = {
  degraded: boolean;
  executes: boolean;
  last_tick?: unknown;
  mode: string;
  reason?: string | null;
};
export type SchedulesResponse = {
  compact?: boolean | null;
  counts: ScheduleCounts;
  scheduler: Scheduler;
  schedules: Array<Schedule>;
  schema_version: number;
};
export type SetScheduleNote = {
  key: string;
  value: string;
};
export type UpdateScheduleIncident = {
  status: ScheduleIncidentUpdate;
};

type Query = Record<string, string | number | boolean | undefined>;
type Request<M, P, T> = (method: M, path: P) => Promise<T>;
export function scheduleClient(
  V1_ROUTES: typeof import("./v1-client").V1_ROUTES,
  bind: (path: string, id: string) => string,
  withQuery: (path: string, query?: Query) => string,
) {
  return {
    async getSchedules<T>(request: Request<"GET", typeof V1_ROUTES.getSchedules, T>) {
      return request("GET", V1_ROUTES.getSchedules); },
    async postSchedules<T>(request: Request<"POST", typeof V1_ROUTES.postSchedules, T>) {
      return request("POST", V1_ROUTES.postSchedules); },
    async getSchedulesBlueprints<T>(request: Request<"GET", typeof V1_ROUTES.getSchedulesBlueprints, T>) {
      return request("GET", V1_ROUTES.getSchedulesBlueprints); },
    async postSchedulesBlueprints<T>(request: Request<"POST", typeof V1_ROUTES.postSchedulesBlueprints, T>) {
      return request("POST", V1_ROUTES.postSchedulesBlueprints); },
    async deleteSchedulesBlueprintsId<T>(request: Request<"DELETE", string, T>, id: string) {
      return request("DELETE", bind(V1_ROUTES.deleteSchedulesBlueprintsId, id)); },
    async putSchedulesBlueprintsId<T>(request: Request<"PUT", string, T>, id: string) {
      return request("PUT", bind(V1_ROUTES.putSchedulesBlueprintsId, id)); },
    async postSchedulesBlueprintsIdInstantiate<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postSchedulesBlueprintsIdInstantiate, id)); },
    async getSchedulesIncidents<T>(request: Request<"GET", typeof V1_ROUTES.getSchedulesIncidents, T>) {
      return request("GET", V1_ROUTES.getSchedulesIncidents); },
    async patchSchedulesIncidentsId<T>(request: Request<"PATCH", string, T>, id: string) {
      return request("PATCH", bind(V1_ROUTES.patchSchedulesIncidentsId, id)); },
    async deleteSchedulesId<T>(request: Request<"DELETE", string, T>, id: string) {
      return request("DELETE", bind(V1_ROUTES.deleteSchedulesId, id)); },
    async getSchedulesId<T>(request: Request<"GET", string, T>, id: string) {
      return request("GET", bind(V1_ROUTES.getSchedulesId, id)); },
    async patchSchedulesId<T>(request: Request<"PATCH", string, T>, id: string) {
      return request("PATCH", bind(V1_ROUTES.patchSchedulesId, id)); },
    async deleteSchedulesIdNotepad<T>(request: Request<"DELETE", string, T>, id: string, query?: V1Queries["deleteSchedulesIdNotepad"]) {
      return request("DELETE", withQuery(bind(V1_ROUTES.deleteSchedulesIdNotepad, id), query)); },
    async getSchedulesIdNotepad<T>(request: Request<"GET", string, T>, id: string) {
      return request("GET", bind(V1_ROUTES.getSchedulesIdNotepad, id)); },
    async putSchedulesIdNotepad<T>(request: Request<"PUT", string, T>, id: string) {
      return request("PUT", bind(V1_ROUTES.putSchedulesIdNotepad, id)); },
    async postSchedulesIdRun<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postSchedulesIdRun, id)); },
    async getSchedulesIdRunsRunArtifact<T>(request: Request<"GET", string, T>, id: string, runId: string) {
      return request("GET", bind(V1_ROUTES.getSchedulesIdRunsRunArtifact, id).replace("{run}", bind("{id}", runId))); },
  };
}
