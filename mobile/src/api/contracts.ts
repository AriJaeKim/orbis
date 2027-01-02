import type { Peer } from '../storage/types';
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
/** For routes whose fields the caller checks itself. */
export const parseRecord = object;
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

export interface ThreadSummary {
  id: string; title: string; provider: string; role: string | null; updatedAt?: string;
  /** The latest listing succeeded but this thread's cached tail could not be refreshed. */
  tailStale?: boolean;
}
function threadSummary(value: unknown): ThreadSummary {
  const data = object(value);
  return {
    id: string(data.id),
    title: string(data.title),
    provider: string(data.provider),
    role: optionalString(data.role),
    ...(data.updated_at == null ? {} : { updatedAt: string(data.updated_at) }),
  };
}
export const DEVICE_KEY = /^orb_d1_[a-f0-9]{64}$/;

export function parsePushResponse(value: unknown): void {
  if (object(value).ok !== true) throw new InvalidDaemonResponse();
}

export function parseDeviceKey(value: unknown): string {
  const key = string(object(value).token);
  if (!DEVICE_KEY.test(key)) throw new InvalidDaemonResponse();
  return key;
}

export function parsePeers(value: unknown): Peer[] {
  const data = envelope(value);
  return list(data.peers).map(item => {
    const row = object(item);
    return { id: string(row.node_id), status: string(row.status) };
  });
}

export function parseThreadListPage(value: unknown, requireComplete = false) {
  const page = envelope(value);
  const rows = list(page.threads);
  const nextCursor = optionalString(page.next_cursor);
  if ((nextCursor !== null && (!/^[A-Za-z0-9_-]{1,4096}$/.test(nextCursor) || !rows.length))
      || (page.has_more !== undefined && page.has_more !== (nextCursor !== null))) {
    throw new InvalidDaemonResponse();
  }
  const threads = rows.filter(row => object(row).archived !== true).map(threadSummary);
  if (requireComplete && (typeof page.has_more !== 'boolean' || threads.length !== rows.length
      || threads.some(row => !row.id || row.id === '.' || row.id === '..')
      || (page.total !== undefined && (!Number.isSafeInteger(page.total) || Number(page.total) < 0)))) {
    throw new InvalidDaemonResponse();
  }
  return { threads, nextCursor, total: page.total };
}
export function parseThreads(value: unknown): ThreadSummary[] {
  return parseThreadListPage(value).threads;
}

export interface ThreadMessage {
  id: string; role: string; content: string;
  metadata?: { upload_ids: string[]; t3_image_ids?: string[]; image_refs?: string[] };
}
export interface ThreadPage { messages: ThreadMessage[]; olderCursor: string | null }

const MAX_PROMPT_ATTACHMENTS = 8;
// Match t3_chat::history. Image URLs supplied by a message are never trusted.
const MAX_T3_ATTACHMENTS = 16;
export function isT3ImageId(id: unknown): id is string {
  return typeof id === 'string' && /^[a-z0-9][a-z0-9_-]{0,255}$/i.test(id);
}
export function t3ImageIds(attachments: unknown): string[] {
  if (!Array.isArray(attachments)) return [];
  return attachments.slice(0, MAX_T3_ATTACHMENTS).flatMap(item =>
    item?.type === 'image' && isT3ImageId(item.id) ? [item.id] : []);
}

export function parseThreadPage(value: unknown, expectedId?: string): ThreadPage {
  const page = envelope(value);
  const data = object(page.thread);
  if (expectedId && data.id != null && data.id !== expectedId) throw new InvalidDaemonResponse();
  const messages = list(data.messages).map(message => {
    const item = object(message);
    const parsed: ThreadMessage = { id: string(item.id), role: string(item.role), content: string(item.content) };
    const metadata = item.metadata as JsonObject | null;
    const ids = metadata?.upload_ids;
    const images = t3ImageIds(item.attachments ?? metadata?.attachments);
    const refs = Array.isArray(item.image_refs) ? item.image_refs.slice(0, MAX_T3_ATTACHMENTS)
      .filter((ref): ref is string => typeof ref === 'string' && ref.length <= 4096) : [];
    // ThreadHistory compares metadata when only the attachments change.
    if (Array.isArray(ids) || images.length || refs.length) {
      parsed.metadata = { upload_ids: Array.isArray(ids) ? ids.slice(0, MAX_PROMPT_ATTACHMENTS)
        .filter((id): id is string => typeof id === 'string') : [] };
      if (images.length) parsed.metadata.t3_image_ids = images;
      if (refs.length) parsed.metadata.image_refs = refs;
    }
    return parsed;
  });
  const olderCursor = optionalString(page.older_cursor);
  if ((olderCursor !== null && (!olderCursor || olderCursor.length > 4096 || !messages.length))
      || (page.has_more !== undefined && page.has_more !== (olderCursor !== null))) {
    throw new InvalidDaemonResponse();
  }
  return { messages, olderCursor };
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

export type DeliveredMode = 'queued' | 'steered' | 'started';

function deliveredMode(data: Record<string, unknown>): DeliveredMode | undefined {
  const mode = data.delivered_mode;
  if (mode === undefined || mode === 'queued' || mode === 'steered' || mode === 'started') return mode;
  throw new InvalidDaemonResponse();
}

export type PromptResult =
  | { ok: true; reply: string; deliveredMode?: DeliveredMode }
  | { ok: false; code: string | null };

export function daemonErrorCode(value: unknown): string | null {
  if (!value || typeof value !== 'object' || !('error' in value)) return null;
  if (('ok' in value && value.ok !== false)
      || ('schema_version' in value && value.schema_version !== DAEMON_SCHEMA_VERSION)) return null;
  const error = value.error;
  if (typeof error === 'string') return error;
  return error && typeof error === 'object' && 'code' in error && typeof error.code === 'string'
    ? error.code : null;
}

// Journal replays can carry the original HTTP error status. Validate identity
// before settling the request on either response path.
export function isPromptReplay(value: unknown, requestId?: string, threadId?: string): boolean {
  if (!value || typeof value !== 'object' || !('replayed' in value) || value.replayed !== true) return false;
  const data = object(value);
  if ((data.schema_version !== undefined && data.schema_version !== DAEMON_SCHEMA_VERSION)
      || (data.prompt_id !== undefined && (!string(data.prompt_id) || (requestId && data.prompt_id !== requestId)))
      || (data.thread_id != null && threadId && data.thread_id !== threadId)) throw new InvalidDaemonResponse();
  return true;
}

export function parsePrompt(value: unknown, requestId?: string, threadId?: string): PromptResult {
  const data = object(value);
  if (isPromptReplay(data, requestId, threadId)) {
    if (data.ok !== undefined && typeof data.ok !== 'boolean') throw new InvalidDaemonResponse();
    // A SQLite claim can exist before the journal has a phase.
    if (data.state === 'in_flight') {
      if (!requestId || data.client_request_id !== requestId) throw new InvalidDaemonResponse();
      return { ok: false, code: 'prompt_pending' };
    }
    const phase = string(data.phase);
    if (phase === 'submitted' && data.accepted !== true && data.ok !== false) {
      if (!requestId || (data.prompt_id ?? data.client_request_id) !== requestId) throw new InvalidDaemonResponse();
      return { ok: false, code: 'prompt_pending' };
    }
    if (phase === 'outcome_unknown') {
      if (!requestId || data.prompt_id !== requestId) throw new InvalidDaemonResponse();
      return { ok: false, code: 'prompt_outcome_unknown' };
    }
    if (data.ok === false || ['failed', 'interrupted', 'cancelled'].includes(phase)) {
      const reason = phase === 'interrupted' || phase === 'cancelled' ? phase : 'failed';
      return { ok: false, code: daemonErrorCode(data) ?? 'prompt_' + reason };
    }
    // Execution journal receipts have no ok/reply. Durable turns report accepted
    // and ok. An unknown outcome or mismatched identity must never acknowledge.
    if ((data.prompt_id === undefined && !(data.ok === true && data.accepted === true))
        || (data.accepted !== undefined && data.accepted !== true)
        || !['submitted', 'confirmed', 'accepted', 'running', 'completed'].includes(phase)) {
      throw new InvalidDaemonResponse();
    }
    return { ok: true, deliveredMode: deliveredMode(data), reply: data.reply === undefined ? '' : string(data.reply) };
  }
  if (data.ok === true) return { ok: true, deliveredMode: deliveredMode(data), reply: string(data.reply) };
  if (data.ok === false) return { ok: false, code: daemonErrorCode(data) };
  throw new InvalidDaemonResponse();
}

export function parseSteer(value: unknown, threadId: string, requestId: string) {
  const data = envelope(value);
  if (data.state === 'in_flight' && data.replayed === true && data.client_request_id === requestId) {
    return { status: 'pending' as const };
  }
  const item = object(data.steer);
  const count = data.queued_count;
  if (data.ok !== true || data.target_active !== true || data.delivery !== 'active_turn'
      || typeof count !== 'number' || !Number.isSafeInteger(count) || count < 1 || count > 16
      || item.target_id !== threadId || item.requestId !== requestId || item.status !== 'waiting'
      || !/^steer_[a-zA-Z0-9_.-]+$/.test(string(item.id))) throw new InvalidDaemonResponse();
  const status = deliveredMode(data) ?? 'queued';
  if (status === 'started') throw new InvalidDaemonResponse();
  return { status, steerId: string(item.id) };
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
