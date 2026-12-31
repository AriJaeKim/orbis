import type { ConnectionState } from './hostController';

const SECOND_MS = 1_000;
const MINUTE_MS = 60 * SECOND_MS;
const HOUR_MS = 60 * MINUTE_MS;
const DAY_MS = 24 * HOUR_MS;
export const AGE_TICK_MS = 15 * SECOND_MS;

/** Age of the saved copy, or null when it is unknown. A clock set back is unknown, not "now". */
export function formatAge(syncedAt: number | null | undefined, now: number): string | null {
  if (typeof syncedAt !== 'number' || !Number.isFinite(syncedAt)) return null;
  const age = now - syncedAt;
  if (age < -MINUTE_MS) return null;
  if (age < MINUTE_MS) return 'under 1m ago';
  if (age < HOUR_MS) return Math.floor(age / MINUTE_MS) + 'm ago';
  if (age < DAY_MS) return Math.floor(age / HOUR_MS) + 'h ago';
  return Math.floor(age / DAY_MS) + 'd ago';
}

export function savedCopy(syncedAt: number | null | undefined, now: number): string {
  const age = formatAge(syncedAt, now);
  return age ? 'Saved copy from ' + age + '.' : 'Saved copy, age unknown.';
}

export type Banner = Readonly<{ text: string; tone: 'error' | 'muted'; detail?: string }>;
/** Null only while the event stream is up. Everything else on screen is a saved copy. */
export function connectionBanner(view: Readonly<{
  connection: ConnectionState; connectionError: string; hasCache: boolean; syncedAt: number | null;
}>, now: number): Banner | null {
  const { connection, connectionError, hasCache, syncedAt } = view;
  if (connection === 'live') return null;
  const saved = hasCache || syncedAt !== null ? savedCopy(syncedAt, now) : 'Nothing saved for this host yet.';
  if (connection === 'offline') return { text: 'Offline. ' + saved, tone: 'error', detail: connectionError || undefined };
  return { text: (connection === 'paused' ? 'Paused. ' : 'Connecting. ') + saved, tone: 'muted' };
}
