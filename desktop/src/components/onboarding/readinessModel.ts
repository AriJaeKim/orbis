// Onboarding readiness model: turns the daemon's GET /v1/doctor reply into the rows of the
// "Check this computer" card, and builds the first project for "Pick a project folder & start".
// Anything the daemon did not report is shown as "unknown", never as 0.
import type { DoctorResource, DoctorResponse } from "../../generated/v1-contract";
import type { CreatedProjectPayload } from "../project-create";

export const UNKNOWN = "unknown";
const BYTES_PER_GIB = 1024 ** 3;
const FALLBACK_CLIS = [
  { id: "claude", label: "Claude Code" }, { id: "codex", label: "Codex" }, { id: "gemini", label: "Gemini" },
] as const;
const STATUS_TEXT: Readonly<Record<string, string>> = {
  connected: "connected", ready: "ready", not_ready: "starting up", ok: "ok", low: "low",
  found: "installed", missing: "not installed",
};

/** connected: doctor answered. locked: the daemon answered but refused this window. unreachable: no answer. */
export type DaemonReach = "connected" | "locked" | "unreachable";

export interface ReadinessRow {
  id: string;
  label: string;
  value: string;
}

export function gib(bytes: unknown): string {
  return typeof bytes === "number" && Number.isFinite(bytes) && bytes >= 0
    ? `${(bytes / BYTES_PER_GIB).toFixed(1)} GB` : UNKNOWN;
}

const word = (status: unknown): string => (typeof status === "string" && STATUS_TEXT[status]) || UNKNOWN;

function resourceText(part: DoctorResource | undefined): string {
  if (!part || !STATUS_TEXT[part.status]) return UNKNOWN;
  return `${word(part.status)} · ${gib(part.available_bytes)} free of ${gib(part.total_bytes)}`;
}

export function readinessRows(doctor: DoctorResponse | null, reach: DaemonReach): ReadinessRow[] {
  const d = reach === "connected" ? doctor : null;
  const daemon = reach === "connected" ? word(d?.daemon?.status)
    : reach === "locked" ? "connected · sign in to see details" : "not reachable";
  const version = d?.daemon?.version ? ` · v${d.daemon.version}` : "";
  const clis = d?.provider_clis?.length ? d.provider_clis : FALLBACK_CLIS.map((cli) => ({ ...cli, status: UNKNOWN }));
  return [
    { id: "daemon", label: "Orbis on this computer", value: daemon + version },
    ...clis.map((cli) => ({ id: `cli-${cli.id}`, label: cli.label || cli.id, value: word(cli.status) })),
    { id: "memory", label: "Memory", value: resourceText(d?.memory) },
    { id: "disk", label: "Disk", value: resourceText(d?.disk) },
  ];
}

export function folderName(path: string): string {
  return path.split(/[\\/]+/).filter(Boolean).pop() ?? "";
}

export function firstProjectPayload(workspace: string, id: string): CreatedProjectPayload {
  return {
    id, name: folderName(workspace) || "My first project", goal: "", priority: "p2", orchestrator: "auto",
    ...(workspace ? { workspace } : {}),
  };
}
