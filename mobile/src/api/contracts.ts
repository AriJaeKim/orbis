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

function threadSummary(value: unknown) {
  const data = object(value);
  return { id: string(data.id), title: string(data.title), provider: string(data.provider) };
}
export function parseThreads(value: unknown) {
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

export function parsePrompt(value: unknown): string {
  const data = object(value);
  if (data.ok !== true) throw new InvalidDaemonResponse();
  return string(data.reply);
}
