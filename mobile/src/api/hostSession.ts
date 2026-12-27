import { cacheDb } from '../storage/cacheDb';
import { durableOutbox } from '../storage/durableOutbox';
import { type Access, serial } from '../storage/sql';
import type { HostProfile, HostSession } from '../storage/types';
import { validateConnection } from './connection';
import { InvalidDaemonResponse } from './contracts';
import { createDaemonClient, DaemonError, type DaemonFetch } from './daemonClient';
import { type Frame, streamOnce } from './eventStream';

const RETRY_MS = 1_000;
const MAX_RETRY_MS = 30_000;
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

export function bindHost(
  profile: HostProfile, token: string, transport: DaemonFetch, uuid: () => string,
  lifetime: AbortSignal, access: Access, markConnected: () => Promise<HostProfile>,
): HostSession {
  const connection = validateConnection({ serverUrl: profile.url, token, allowPrivateHttp: profile.allowPrivateHttp });
  const client = createDaemonClient(connection, transport, undefined, lifetime);
  const cache = cacheDb(access);
  const outbox = durableOutbox(access, client, profile.url, uuid);
  const synchronize = serial();
  let watching = false;
  let connectedProfile = profile;

  async function reconcile(signal: AbortSignal, reset = false, eventId?: string, changedId?: string) {
    const previous = await cache.snapshot();
    const revisions = new Map(previous.threads.map(row => [row.id, row.updatedAt]));
    await cache.clear();
    const [threads, quotas, peers] = await Promise.all([
      client.fetchCompleteThreads(signal), client.fetchStatus(signal), client.fetchPeers(signal),
    ]);
    for (const thread of threads) {
      if (!reset && previous.lastSyncedAt && thread.id !== changedId && thread.updatedAt
        && revisions.get(thread.id) === thread.updatedAt) continue;
      await cache.stage(thread.id, await client.fetchThreadPage(thread.id, undefined, signal));
    }
    if (signal.aborted) return;
    await cache.publish(reset ? null : eventId ?? previous.lastEventId, { threads, quotas, peers });
    connectedProfile = await markConnected();
  }

  async function apply(frame: Frame, signal: AbortSignal) {
    const { event, id } = frame;
    if (event === 'stream_reset' || event === 'resnapshot_required' || event === 'lagged') {
      return reconcile(signal, true);
    }
    if (event === 'thread_message_delta') {
      const data = JSON.parse(frame.data);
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

  async function watch(stop: AbortSignal, onChange: (error?: unknown) => void) {
    if (watching) throw new Error('Already watching this profile.');
    watching = true;
    const signal = AbortSignal.any([lifetime, stop]);
    let retry = RETRY_MS;
    try {
      while (!signal.aborted) {
        try {
          const { lastEventId } = await cache.snapshot();
          let reset = false;
          await streamOnce(connection, transport, lastEventId, signal, async () => {
            await synchronize(() => reconcile(signal));
            if (signal.aborted) return;
            onChange();
            // A prompt can run for minutes. Keep consuming the event stream.
            void outbox.flush().then(() => { if (!signal.aborted) onChange(); },
              error => { if (!signal.aborted) onChange(error); });
          }, async frame => {
            // The daemon pairs stream_reset with resnapshot_required.
            if (reset && frame.event === 'resnapshot_required') return;
            reset = frame.event === 'stream_reset';
            await synchronize(() => apply(frame, signal));
            retry = RETRY_MS;
            if (!signal.aborted) onChange();
          });
          if (!signal.aborted) onChange(new DaemonError('Event stream disconnected.'));
        } catch (error) {
          if (!signal.aborted) onChange(error);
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
