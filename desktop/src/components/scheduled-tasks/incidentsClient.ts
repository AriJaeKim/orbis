import { V1_ROUTES } from "../../generated/v1-client";
import { apiJson } from "../../panelWorkbench/panelFeeds";

export type IncidentStatus = "open" | "acknowledged" | "resolved";
export interface ScheduleIncident {
  id: number;
  scheduleId: string;
  scheduleName: string;
  kind: string;
  status: IncidentStatus;
  reason: string | null;
  failureCount: number;
  openedAtMs: number;
  lastFailureAtMs: number;
  acknowledgedAtMs: number | null;
  resolvedAtMs: number | null;
  recovered: boolean;
}

const STATUSES: readonly IncidentStatus[] = ["open", "acknowledged", "resolved"];

function record(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new Error("Invalid incident list");
  return value as Record<string, unknown>;
}

function integer(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value)) throw new Error("Invalid incident list");
  return value;
}

const optional = (value: unknown) => (value === null || value === undefined ? null : integer(value));

function readIncident(value: unknown): ScheduleIncident {
  const raw = record(value);
  const status = STATUSES.find(known => known === raw.status);
  if (typeof raw.schedule_id !== "string" || typeof raw.schedule_name !== "string" || typeof raw.kind !== "string" || !status) {
    throw new Error("Invalid incident list");
  }
  return {
    id: integer(raw.id),
    scheduleId: raw.schedule_id,
    scheduleName: raw.schedule_name,
    kind: raw.kind,
    status,
    reason: typeof raw.reason === "string" ? raw.reason : null,
    failureCount: integer(raw.failure_count),
    openedAtMs: integer(raw.opened_at_ms),
    lastFailureAtMs: integer(raw.last_failure_at_ms),
    acknowledgedAtMs: optional(raw.acknowledged_at_ms),
    resolvedAtMs: optional(raw.resolved_at_ms),
    recovered: raw.resolution === "recovered",
  };
}

export function parseIncidents(reply: unknown): ScheduleIncident[] {
  const { incidents } = record(reply);
  if (!Array.isArray(incidents)) throw new Error("Invalid incident list");
  return incidents.map(readIncident);
}

export const incidentsClient = {
  list: async () => parseIncidents(await apiJson("GET", V1_ROUTES.getSchedulesIncidents)),
  async update(id: number, status: "acknowledged" | "resolved"): Promise<ScheduleIncident> {
    const route = V1_ROUTES.patchSchedulesIncidentsId.replace("{id}", String(id));
    return readIncident(record(await apiJson("PATCH", route, { status })).incident);
  },
};
export type IncidentsClient = typeof incidentsClient;
