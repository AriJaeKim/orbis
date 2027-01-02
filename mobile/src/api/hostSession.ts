import { cacheDb } from '../storage/cacheDb';
import { durableOutbox } from '../storage/durableOutbox';
import { type Access, serial } from '../storage/sql';
import type { HostProfile, HostSession, WatchOptions } from '../storage/types';
import { validateConnection } from './connection';
import { DEVICE_KEY, InvalidDaemonResponse } from './contracts';
import { createDaemonClient, DaemonError, type DaemonFetch } from './daemonClient';
import { type Frame, streamOnce } from './eventStream';

const CURSOR = /^[a-zA-Z0-9_-]{1,128}-[0-9]{1,20}$/;
const RETRY_MS = 1_000;
const MAX_RETRY_MS = 30_000;

function parseResnapshot(raw: string): { truncates: boolean; cursor: string | null } {
  try {
    const info = JSON.parse(raw) as Record<string, unknown> | null;
    if (!info || typeof info !== 'object' || Array.isArray(info)) return { truncates: true, cursor: null };
    const truncates = typeof info.replay_truncated === 'boolean'
      ? info.replay_truncated
      : info.reason !== 'subscriber_lagged';
    const cursor = typeof info.current_cursor === 'string' && CURSOR.test(info.current_cursor)
      ? info.current_cursor
      : null;
    return { truncates, cursor };
  } catch {
    return { truncates: true, cursor: null };
  }
}
function pause(ms: number, signal: AbortSignal) {
  return new Promise<void>(resolve => {
    const finish = () => {
      clearTimeout(timer);
      signal.removeEventListener('abort', finish);
      resolve();
    };
    const timer = setTimeout(finish, ms);
    signal.addEventListener('abort', finish);
    if (signal.aborted) finish();
  });
}

export function unauthorized(error: unknown) {
  return error instanceof DaemonError && error.status === 401;
}

export function bindHost(
  profile: HostProfile, token: string, transport: DaemonFetch, uuid: () => string,
  lifetime: AbortSignal, access: Access, settle: Access, markConnected: () => Promise<HostProfile>,
  deviceName: string, saveKey: (key: string) => Promise<void>,
): HostSession {
  const connection = validateConnection({ serverUrl: profile.url, token, allowPrivateHttp: profile.allowPrivateHttp });
  let credential = connection.token;
  // Every request reads the current credential, so a new device key takes effect mid-session.
  const send: DaemonFetch = (url, init) => transport(url, {
    ...init, headers: { ...init.headers, Authorization: 'Bearer ' + credential },
  });
  const client = createDaemonClient(connection, send, undefined, lifetime);
  const cache = cacheDb(access);
  let scheduleRetry: (() => void) | undefined;
  const outbox = durableOutbox(access, settle, client, profile.url, uuid, () => scheduleRetry?.());
  const synchronize = serial();
  const exchange = serial();
  let watching = false;
  let connectedProfile = profile;

  // The pairing token ends with the daemon that issued it. Failure leaves it in use, and the
  // next connection tries again. A daemon older than 0.9.0 has no such route.
  // Each new key ends the one before it, so exchanges run one at a time. A reconnect waits for the
  // running exchange, which `stop` does not cancel: the daemon may already have issued its key.
  const keepPaired = (stop: AbortSignal) => exchange(async () => {
    const asked = credential;
    if (stop.aborted || DEVICE_KEY.test(asked)) return;
    try {
      const key = await client.issueDeviceKey(profile.uuid, deviceName);
      if (credential !== asked) return;
      await saveKey(key);
      credential = key;
    } catch { /* The pairing token still works until the daemon restarts. */ }
  });

  async function reconcile(
    signal: AbortSignal, reset = false, eventId?: string | null, changedId?: string, keepCursor = false,
  ) {
    const previous = await cache.snapshot();
    const revisions = new Map(previous.threads.filter(row => !row.tailStale).map(row => [row.id, row.updatedAt]));
    await cache.clear();
    const [threads, quotas, peers] = await Promise.all([
      client.fetchCompleteThreads(signal), client.fetchStatus(signal), client.fetchPeers(signal),
    ]);
    for (const thread of threads) {
      if (!reset && previous.lastSyncedAt && thread.id !== changedId && thread.updatedAt
        && revisions.get(thread.id) === thread.updatedAt) continue;
      let page;
      try { page = await client.fetchThreadPage(thread.id, undefined, signal); }
      catch (error) {
        if (signal.aborted || unauthorized(error) || !(error instanceof DaemonError || error instanceof InvalidDaemonResponse)) throw error;
        // Keep the last tail until a later sync, even if updated_at hasn't moved.
        thread.tailStale = true;
        continue;
      }
      await cache.stage(thread.id, page);
    }
    if (signal.aborted) return;
    const nextEventId = eventId !== undefined ? eventId : (reset && !keepCursor ? null : previous.lastEventId);
    await cache.publish(nextEventId, { threads, quotas, peers });
    connectedProfile = await markConnected();
  }

  async function apply(frame: Frame, signal: AbortSignal) {
    const { event, id } = frame;
    if (event === 'stream_reset') return reconcile(signal, true);
    if (event === 'lagged') return reconcile(signal, true, undefined, undefined, true);
    if (event === 'resnapshot_required') {
      const { truncates, cursor } = parseResnapshot(frame.data);
      return reconcile(signal, true, truncates ? cursor : undefined, undefined, !truncates);
    }
    if (event === 'thread_message_delta') {
      let data;
      try { data = JSON.parse(frame.data); }
      catch { throw new InvalidDaemonResponse(); }
      const thread = data?.thread_id;
      if (typeof thread !== 'string' || !thread || !id) throw new InvalidDaemonResponse();
      // The canonical tail is idempotent even when replay repeats a partial delta.
      if (!await cache.hasThread(thread)) {
        return reconcile(signal, false, id, thread);
      }
      await cache.clear();
      try {
        await cache.stage(thread, await client.fetchThreadPage(thread, undefined, signal));
      } catch (error) {
        if (error instanceof DaemonError && error.status === 404) return reconcile(signal, false, id, thread);
        throw error;
      }
      if (!signal.aborted) await cache.publish(id);
    } else if (event === 'local_reading_updated' || event === 'harness_prompt_finished') {
      await reconcile(signal, false, id ?? undefined);
    } else if (id) await cache.checkpoint(id);
  }

  async function watch(stop: AbortSignal, onChange: (error?: unknown) => void,
    { autoFlush = true }: WatchOptions = {}) {
    if (watching) throw new Error('Already watching this profile.');
    watching = true;
    const signal = AbortSignal.any([lifetime, stop]);
    let retry = RETRY_MS;
    try {
      while (!signal.aborted) {
        let timer: ReturnType<typeof setTimeout> | undefined;
        let delay = RETRY_MS;
        const flush = () => {
          timer = undefined;
          if (signal.aborted) return;
          void outbox.flush().then(() => {
            delay = RETRY_MS;
            if (!signal.aborted) onChange();
          }, error => { if (!signal.aborted) onChange(error); });
        };
        try {
          const { lastEventId } = await cache.snapshot();
          let priorControl: 'stream_reset' | 'lagged' | null = null;
          await streamOnce(connection, send, lastEventId, signal, async () => {
            await synchronize(() => reconcile(signal));
            if (signal.aborted) return;
            retry = RETRY_MS;
            onChange();
            void keepPaired(signal);
            if (!autoFlush) return;
            // A prompt can run for minutes. Keep consuming the event stream.
            scheduleRetry = () => {
              if (signal.aborted || timer !== undefined) return;
              timer = setTimeout(flush, delay);
              delay = Math.min(delay * 2, MAX_RETRY_MS);
            };
            flush();
          }, async frame => {
            // Both reset controls may be followed by resnapshot_required.
            const previousControl = priorControl;
            priorControl = frame.event === 'stream_reset' || frame.event === 'lagged' ? frame.event : null;
            if (previousControl && frame.event === 'resnapshot_required') {
              const { truncates, cursor } = parseResnapshot(frame.data);
              if (truncates && (cursor !== null || previousControl === 'lagged')) {
                await synchronize(() => cache.checkpoint(cursor));
                if (!signal.aborted) onChange();
              }
              retry = RETRY_MS;
              return;
            }
            await synchronize(() => apply(frame, signal));
            retry = RETRY_MS;
            if (!signal.aborted) onChange();
          });
          if (!signal.aborted) onChange(new DaemonError('Event stream disconnected.'));
        } catch (error) {
          if (!signal.aborted) onChange(error);
          if (unauthorized(error)) return;
        } finally {
          scheduleRetry = undefined;
          clearTimeout(timer);
        }
        await pause(retry, signal);
        retry = Math.min(retry * 2, MAX_RETRY_MS);
      }
    } finally { watching = false; }
  }

  return Object.freeze({
    get profile() { return connectedProfile; },
    client, outbox, snapshot: cache.snapshot, tail: cache.tail,
    sync: () => synchronize(() => reconcile(lifetime)), watch,
  });
}
