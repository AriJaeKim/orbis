/**
 * Active Agents & Fleet Telemetry Bar: pure model.
 *
 * Every field may be `null` or missing (unknown). Unknown is never rendered as `0`, never counted as healthy and
 * never treated as below a floor: each derived value carries an explicit `unknown` state instead.
 */

/** RAM % at which the badge turns to a warning. */
export const RAM_WARN_PCT = 85;
/** RAM % at which the badge shows a halt (new work is held). */
export const RAM_HALT_PCT = 90;

export const UNKNOWN_TEXT = "—";
export const UNLIMITED_TEXT = "∞ Unlimited";

/** `"unknown"` when the host did not report a kind: never guessed as local. */
export type HostKind = "local" | "remote" | "unknown";

export interface FleetAgentInput {
  /** Stable identity; the same id on two hosts is one agent. */
  id?: string | null;
  label?: string | null;
  /** `true` active, `false` idle, `null`/missing unknown. */
  active?: boolean | null;
}

export interface FleetHostInput {
  id?: string | null;
  label?: string | null;
  kind?: "local" | "remote" | null;
  /** `null`/missing: unknown whether the link is up. */
  linked?: boolean | null;
  /** `null`/missing: the host did not report its agents. */
  agents?: readonly (FleetAgentInput | null)[] | null;
  ramPct?: number | null;
}

export interface FleetTelemetryInput {
  hosts?: readonly (FleetHostInput | null)[] | null;
  /** Streams currently running across the fleet. */
  activeStreams?: number | null;
  /** Refill floor: dispatch tops streams back up when active falls below this. */
  minActiveStreams?: number | null;
  /** Missing = default Unlimited; `"unlimited"` = Unlimited; `null` = unknown; number = finite cap. */
  maxActiveStreams?: number | "unlimited" | null;
  burnMode?: boolean | null;
}

export type RamLevel = "ok" | "warn" | "halt" | "unknown";
export type RefillState = "ok" | "below-floor" | "unknown";
export type BurnState = "on" | "off" | "unknown";

export interface HostSummary {
  key: string;
  label: string;
  kind: HostKind;
  /** `null` = unknown. */
  linked: boolean | null;
  /** Distinct active agents this host reports; `null` = host did not report. */
  activeAgents: number | null;
  /** Reported agents whose active state is unknown. */
  unknownAgents: number;
  ramPct: number | null;
  ramLevel: RamLevel;
}

export interface AgentsSummary {
  /** Distinct active agents across hosts; `null` when no host reported any agent list. */
  count: number | null;
  /** True when some host or agent state is unknown, so `count` is a lower bound. */
  partial: boolean;
  names: string[];
}

export interface StreamsSummary {
  active: number | null;
  min: number | null;
  max: number | "unlimited" | null;
  refill: RefillState;
}

export interface RamSummary {
  /** Highest reported RAM % across hosts; `null` when none reported. */
  pct: number | null;
  level: RamLevel;
  /** True when some host did not report, so a non-warning level is not a clean bill of health. */
  partial: boolean;
}

export interface FleetTelemetryModel {
  hosts: HostSummary[];
  agents: AgentsSummary;
  streams: StreamsSummary;
  ram: RamSummary;
  burn: BurnState;
  /** True when the input was missing altogether. */
  empty: boolean;
}

function validCount(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 ? value : null;
}

function validPct(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= 100 ? value : null;
}

function cleanText(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed === "" ? null : trimmed;
}

export function ramLevelFor(pct: number | null): RamLevel {
  if (pct === null) return "unknown";
  if (pct >= RAM_HALT_PCT) return "halt";
  if (pct >= RAM_WARN_PCT) return "warn";
  return "ok";
}

export function refillStateFor(active: number | null, min: number | null): RefillState {
  if (active === null || min === null) return "unknown";
  return active < min ? "below-floor" : "ok";
}

function summarizeMax(value: FleetTelemetryInput["maxActiveStreams"]): number | "unlimited" | null {
  if (value === undefined || value === "unlimited") return "unlimited";
  return validCount(value);
}

function agentKey(rawId: string | null, hostIndex: number, agentIndex: number): string {
  return rawId !== null ? `id:${rawId}` : `anon:${hostIndex}:${agentIndex}`;
}

function summarizeHost(host: FleetHostInput, index: number): HostSummary {
  const kind: HostKind = host.kind === "remote" || host.kind === "local" ? host.kind : "unknown";
  const ramPct = validPct(host.ramPct);
  const reported = Array.isArray(host.agents) ? host.agents : null;
  let activeAgents: number | null = null;
  let unknownAgents = 0;
  if (reported) {
    const active = new Set<string>();
    const unknown = new Set<string>();
    reported.forEach((agent, i) => {
      const key = agentKey(cleanText(agent?.id), index, i);
      if (agent?.active === true) active.add(key);
      else if (agent?.active !== false) unknown.add(key);
    });
    activeAgents = active.size;
    unknownAgents = [...unknown].filter((key) => !active.has(key)).length;
  }
  return {
    key: cleanText(host.id) ?? `host-${index}`,
    label:
      cleanText(host.label) ??
      (kind === "local" ? "Local PC" : kind === "remote" ? `Remote host ${index + 1}` : `Host ${index + 1}`),
    kind,
    linked: typeof host.linked === "boolean" ? host.linked : null,
    activeAgents,
    unknownAgents,
    ramPct,
    ramLevel: ramLevelFor(ramPct),
  };
}

function summarizeAgents(hosts: readonly (FleetHostInput | null)[]): AgentsSummary {
  const active = new Map<string, string>();
  let anyReported = false;
  let partial = false;
  hosts.forEach((host, hostIndex) => {
    if (!host || !Array.isArray(host.agents)) {
      partial = true;
      return;
    }
    anyReported = true;
    host.agents.forEach((agent, i) => {
      if (agent?.active === true) {
        const realId = cleanText(agent.id);
        // No stable identity: it may be the same agent another host reports, so the count is only a lower bound.
        if (realId === null) partial = true;
        const id = agentKey(realId, hostIndex, i);
        if (!active.has(id)) active.set(id, cleanText(agent.label) ?? realId ?? "agent");
      } else if (agent?.active !== false) {
        partial = true;
      }
    });
  });
  if (!anyReported) return { count: null, partial: true, names: [] };
  return { count: active.size, partial, names: [...active.values()].sort() };
}

function summarizeRam(hosts: readonly HostSummary[]): RamSummary {
  const known = hosts.map((h) => h.ramPct).filter((p): p is number => p !== null);
  const partial = known.length < hosts.length;
  if (known.length === 0) return { pct: null, level: "unknown", partial: true };
  const pct = Math.max(...known);
  const level = ramLevelFor(pct);
  // A host with unknown RAM may be the one over the line: only a warning or halt is certain.
  return { pct, level: level === "ok" && partial ? "unknown" : level, partial };
}

export function buildFleetTelemetryModel(input: FleetTelemetryInput | null | undefined): FleetTelemetryModel {
  const empty = input === null || input === undefined;
  const rawHosts = Array.isArray(input?.hosts) ? (input?.hosts as readonly (FleetHostInput | null)[]) : [];
  const hosts = rawHosts.map((host, i) => summarizeHost(host ?? {}, i));
  const active = validCount(input?.activeStreams);
  const min = validCount(input?.minActiveStreams);
  const burn = input?.burnMode;
  return {
    hosts,
    agents: summarizeAgents(rawHosts),
    streams: { active, min, max: summarizeMax(input?.maxActiveStreams), refill: refillStateFor(active, min) },
    ram: summarizeRam(hosts),
    burn: burn === true ? "on" : burn === false ? "off" : "unknown",
    empty,
  };
}

export function formatCount(value: number | null, partial = false): string {
  if (value === null) return UNKNOWN_TEXT;
  return partial ? `${value}+` : String(value);
}

export function formatMax(max: StreamsSummary["max"]): string {
  if (max === "unlimited") return UNLIMITED_TEXT;
  return max === null ? UNKNOWN_TEXT : String(max);
}

export function formatPct(pct: number | null): string {
  return pct === null ? UNKNOWN_TEXT : `${Math.round(pct)}%`;
}
