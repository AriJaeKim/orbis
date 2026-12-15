import { finite } from './formatters';

const DAEMON_SCHEMA_VERSION = 1;
const MS_PER_SECOND = 1_000;
const PERCENT_MAX = 100;
type JsonObject = Record<string, unknown>;
export class InvalidDaemonResponse extends Error {
  constructor() { super('The daemon returned an unexpected response.'); }
}
function object(value: unknown): JsonObject {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new InvalidDaemonResponse();
  return value as JsonObject;
}
function envelope(value: unknown): JsonObject {
  const data = object(value);
  if (data.schema_version !== DAEMON_SCHEMA_VERSION) throw new InvalidDaemonResponse();
  return data;
}
function list(value: unknown): unknown[] {
  if (!Array.isArray(value)) throw new InvalidDaemonResponse();
  return value;
}
function string(value: unknown): string {
  if (typeof value !== 'string') throw new InvalidDaemonResponse();
  return value;
}

export interface QuotaWindow { label: string; percent: number | null; resetsAt: number | null }
export interface ProviderQuota { provider: string; windows: QuotaWindow[] }
const WINDOW_LABELS = [
  ['primary', 'Primary'],
  ['secondary', 'Secondary'],
  ['five_hour', '5-hour'],
  ['seven_day', '7-day'],
  ['weekly', 'Weekly'],
  ['monthly', 'Monthly'],
] as const;

export function parseStatus(value: unknown): ProviderQuota[] {
  const status = object(envelope(value).status);
  const meters = status.meters == null ? {} : object(status.meters);
  return Object.entries(meters).map(([provider, meterValue]) => {
    const meter = meterValue == null ? {} : object(meterValue);
    return {
      provider,
      windows: WINDOW_LABELS.flatMap(([key, label]) => {
        if ((key === 'five_hour' && meter.primary != null)
          || (key === 'weekly' && meter.secondary != null)
          || (key === 'weekly' && meter.seven_day != null)) return [];
        if (meter[key] == null) return [];
        const window = object(meter[key]);
        const rawReset = window.resets_at_epoch ?? window.resets_at ?? window.resetsAt;
        const resetsAt = typeof rawReset === 'string' && /^\d{4}-\d{2}-\d{2}T/.test(rawReset)
          ? finite(Date.parse(rawReset) / MS_PER_SECOND) : finite(rawReset);
        const pct = finite(window.pct ?? window.used_pct ?? window.usedPercent ?? window.used_percentage);
        const unavailable = [meter, window].some(entry =>
          entry.ok === false || entry.stale === true || entry.demo === true
          || ('live' in entry && entry.live !== true))
          || ('reset_passed' in window && window.reset_passed !== false);
        return [{
          label,
          percent: unavailable || pct === null || pct < 0 || pct > PERCENT_MAX ? null : pct,
          resetsAt: unavailable ? null : resetsAt,
        }];
      }),
    };
  });
}

export function parseResources(value: unknown) {
  return list(envelope(value).samples).map(sample => {
    const data = object(sample);
    return {
      sampledAt: finite(data.sampled_at_ms),
      cpu: finite(data.cpu_percent),
      ramBytes: finite(data.resident_bytes),
    };
  }).at(-1) ?? null;
}

export function parseBalance(value: unknown) {
  return list(envelope(value).nodes).map(node => {
    const data = object(node);
    const reachable = typeof data.reachable === 'boolean' ? data.reachable : null;
    return {
      id: string(data.node_id),
      reachable,
      cpu: reachable ? finite(data.cpu_pct) : null,
      ram: reachable ? finite(data.ram_pct) : null,
      jobs: reachable ? finite(data.active_heavy_jobs) : null,
      capabilities: reachable && data.capabilities != null ? list(data.capabilities).map(string) : null,
    };
  });
}

function optionalString(value: unknown): string | null {
  if (value == null) return null;
  return string(value);
}

export interface ThreadSummary { id: string; title: string; provider: string; role: string | null }
function threadSummary(value: unknown): ThreadSummary {
  const data = object(value);
  return {
    id: string(data.id),
    title: string(data.title),
    provider: string(data.provider),
    role: optionalString(data.role),
  };
}
export function parseThreads(value: unknown): ThreadSummary[] {
  return list(envelope(value).threads).map(threadSummary);
}
export function parseThread(value: unknown) {
  const data = object(envelope(value).thread);
  return list(data.messages).map(message => {
    const item = object(message);
    return { id: string(item.id), role: string(item.role), content: string(item.content) };
  });
}

export type Grants =
  | { status: 'verified'; content: string; sha256: string }
  | { status: 'uninitialized'; content: string; sha256: null }
  | { status: 'tampered'; content: null; sha256: null };

export function parseGrants(value: unknown): Grants {
  const data = envelope(value);
  if (data.status === 'verified' && /^[a-f0-9]{64}$/.test(string(data.sha256))) {
    return { status: data.status, content: string(data.content), sha256: string(data.sha256) };
  }
  if (data.status === 'uninitialized' && data.sha256 === null) {
    return { status: data.status, content: string(data.content), sha256: null };
  }
  if (data.status === 'tampered' && data.content === null && data.sha256 === null) {
    return { status: data.status, content: null, sha256: null };
  }
  throw new InvalidDaemonResponse();
}

export type PromptResult =
  | { ok: true; reply: string }
  | { ok: false; code: string | null };

export function daemonErrorCode(value: unknown): string | null {
  if (!value || typeof value !== 'object' || !('error' in value)) return null;
  const error = value.error;
  if (typeof error === 'string') return error;
  return error && typeof error === 'object' && 'code' in error && typeof error.code === 'string'
    ? error.code : null;
}

export function parsePrompt(value: unknown): PromptResult {
  const data = object(value);
  if (data.ok === true) return { ok: true, reply: string(data.reply) };
  if (data.ok === false) return { ok: false, code: daemonErrorCode(data) };
  throw new InvalidDaemonResponse();
}

export interface BacklogItem {
  id: string;
  repo: string;
  title: string;
  priority: string | null;
  status: string | null;
  branch: string | null;
  prNumber: number | null;
  notes: string | null;
}

export interface BacklogSnapshot {
  items: BacklogItem[];
  total: number | null;
}

export function parseBacklog(value: unknown): BacklogSnapshot {
  const data = object(value);
  const items = list(data.items).map(entry => {
    const item = object(entry);
    return {
      id: string(item.id),
      repo: string(item.repo),
      title: string(item.title),
      priority: optionalString(item.priority),
      status: optionalString(item.status),
      branch: optionalString(item.branch),
      prNumber: finite(item.pr_number),
      notes: optionalString(item.notes),
    };
  });
  const counts = data.counts == null ? null : object(data.counts);
  return { items, total: counts ? finite(counts.total) : null };
}

export function parseBacklogMutation(value: unknown): { id: string } {
  const data = object(value);
  if (data.ok !== true) throw new InvalidDaemonResponse();
  return { id: string(data.id) };
}

export interface ScheduleSummary {
  id: string;
  name: string;
  status: string;
  runCount: number | null;
  nextRunAtMs: number | null;
  lastRunAtMs: number | null;
  lastOutcome: string | null;
}

export interface SchedulerHealth {
  mode: string | null;
  executes: boolean | null;
  degraded: boolean | null;
  reason: string | null;
}

export interface SchedulesSnapshot {
  schedules: ScheduleSummary[];
  total: number | null;
  active: number | null;
  scheduler: SchedulerHealth;
}

export function parseSchedules(value: unknown): SchedulesSnapshot {
  const data = envelope(value);
  const schedules = list(data.schedules).map(entry => {
    const item = object(entry);
    return {
      id: string(item.id),
      name: string(item.name),
      status: string(item.status),
      runCount: finite(item.run_count),
      nextRunAtMs: finite(item.next_run_at_ms),
      lastRunAtMs: finite(item.last_run_at_ms),
      lastOutcome: optionalString(item.last_outcome),
    };
  });
  const counts = data.counts == null ? null : object(data.counts);
  const sched = data.scheduler == null ? null : object(data.scheduler);
  return {
    schedules,
    total: counts ? finite(counts.total) : null,
    active: counts ? finite(counts.active) : null,
    scheduler: {
      mode: sched ? optionalString(sched.mode) : null,
      executes: sched && typeof sched.executes === 'boolean' ? sched.executes : null,
      degraded: sched && typeof sched.degraded === 'boolean' ? sched.degraded : null,
      reason: sched ? optionalString(sched.reason) : null,
    },
  };
}

export function parseScheduleRun(value: unknown): { id: string; queued: true } {
  const data = envelope(value);
  if (data.queued !== true) throw new InvalidDaemonResponse();
  return { id: string(object(data.schedule).id), queued: true };
}
