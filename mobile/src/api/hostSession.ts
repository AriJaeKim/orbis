import { cacheDb } from '../storage/cacheDb';
import { durableOutbox } from '../storage/durableOutbox';
import { type Access, serial } from '../storage/sql';
import type { HostProfile, HostSession, WatchOptions } from '../storage/types';
import { validateConnection } from './connection';
import { DEVICE_KEY, InvalidDaemonResponse, type ThreadPage } from './contracts';
import { createDaemonClient, DaemonError, type DaemonFetch } from './daemonClient';
import { type Frame, streamOnce } from './eventStream';
import { liveTails } from './liveTails';

const CURSOR = /^[a-zA-Z0-9_-]{1,128}-[0-9]{1,20}$/;
const RETRY_MS = 1_000;
const MAX_RETRY_MS = 30_000;
// A streaming message re-reads the daemon's tail (up to 768 KiB) at most this often.
const LIVE_PERSIST_MS = 2_000;
// The daemon sends this in place of an oversized delta. It is not message text.
const TRUNCATED_DELTA = '[truncated: payload exceeded ';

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
  let finish = () => {};
  const done = new Promise<void>(resolve => {
    finish = () => {
      clearTimeout(timer);
      signal.removeEventListener('abort', finish);
      resolve();
    };
    const timer = setTimeout(finish, ms);
    signal.addEventListener('abort', finish);
    if (signal.aborted) finish();
  });
  return { done, finish };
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
  // The watcher's own reads go through this one, so they cannot cut its backoff short.
  const syncClient = createDaemonClient(connection, send, undefined, lifetime);
  let wakeRetry: (() => void) | undefined;
  // A reply to a screen or the outbox shows the host is reachable again, as after a network change.
  const client = createDaemonClient(connection, async (url, init) => {
    const response = await send(url, init);
    if (response.ok) wakeRetry?.();
    return response;
  }, undefined, lifetime);
  const cache = cacheDb(access);
  const live = liveTails();
  // Streamed text changes tail() without moving the cache cursor. Readers compare this too.
  let revision = 0;
  let viewed: string | undefined;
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
    onListed?: () => void, turnOver = false,
  ) {
    // A gap means buffered text may be missing chunks.
    if (reset) live.clear();
    const previous = await cache.snapshot();
    const revisions = new Map(previous.threads.filter(row => !row.tailStale).map(row => [row.id, row.updatedAt]));
    await cache.clear();
    const [threads, quotas, peers] = await Promise.all([
      syncClient.fetchCompleteThreads(signal), syncClient.fetchStatus(signal), syncClient.fetchPeers(signal),
    ]);
    live.retain(new Set(threads.map(thread => thread.id)));
    let pending = threads.filter(thread => reset || !previous.lastSyncedAt || thread.id === changedId
      || live.has(thread.id) || !thread.updatedAt || revisions.get(thread.id) !== thread.updatedAt);
    const streamed = new Map<string, ThreadPage>();
    const fetchTail = async (thread: (typeof threads)[number]) => {
      let page;
      try { page = await syncClient.fetchThreadPage(thread.id, undefined, signal); }
      catch (error) {
        if (signal.aborted || unauthorized(error) || !(error instanceof DaemonError || error instanceof InvalidDaemonResponse)) throw error;
        // Keep the last tail until a later sync, even if updated_at hasn't moved.
        thread.tailStale = true;
        return;
      }
      await cache.stage(thread.id, page);
      if (live.has(thread.id)) streamed.set(thread.id, page);
    };
    if (onListed && pending.length > 1) {
      // Show the list and the open thread now. The other tails are marked stale until they arrive.
      const first = pending.find(thread => thread.id === viewed) ?? pending[0];
      pending = pending.filter(thread => thread !== first);
      await fetchTail(first);
      if (signal.aborted) return;
      const waiting = new Set(pending.map(thread => thread.id));
      await cache.publish(undefined, {
        threads: threads.map(thread => waiting.has(thread.id) ? { ...thread, tailStale: true } : thread),
        quotas, peers,
      });
      revision++;
      onListed();
    }
    for (const thread of pending) await fetchTail(thread);
    if (signal.aborted) return;
    const nextEventId = eventId !== undefined ? eventId : (reset && !keepCursor ? null : previous.lastEventId);
    // The cursor stays behind text that is only in memory, so a reconnect replays it.
    await cache.publish(live.drainedBy(streamed, undefined, turnOver) ? nextEventId : undefined,
      { threads, quotas, peers });
    live.settle(streamed, undefined, turnOver);
    revision++;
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
      if (!await cache.hasThread(thread)) {
        return reconcile(signal, false, id, thread);
      }
      const { message_id: message, delta, done } = data;
      const named = typeof message === 'string' && message !== '';
      // Append a chunk in memory. A closed, unnamed or truncated one is read from the daemon instead.
      if (done !== true && named && typeof delta === 'string' && !delta.startsWith(TRUNCATED_DELTA)) {
        const readAt = live.pagedAt(thread, message);
        if (readAt === undefined) {
          const saved = live.text(thread, message) !== undefined ? ''
            : (await cache.tail(thread))?.messages.find(row => row.id === message)?.content ?? '';
          // Over a limit, this chunk falls through to a page read.
          if (live.append(thread, message, delta, saved)) {
            revision++;
            if (!live.due(thread, LIVE_PERSIST_MS)) return;
          } else live.paged(thread, message);
        } else {
          if (Date.now() - readAt < LIVE_PERSIST_MS) return;
          live.paged(thread, message);
        }
      }
      // The canonical tail is idempotent even when replay repeats a partial delta.
      await cache.clear();
      let page;
      try {
        page = await syncClient.fetchThreadPage(thread, undefined, signal);
        await cache.stage(thread, page);
      } catch (error) {
        if (error instanceof DaemonError && error.status === 404) {
          live.drop(thread);
          return reconcile(signal, false, id, thread);
        }
        throw error;
      }
      if (signal.aborted) return;
      const pages = new Map([[thread, page]]);
      const finished = done === true && named ? message : undefined;
      await cache.publish(live.drainedBy(pages, finished) ? id : undefined);
      live.settle(pages, finished);
      revision++;
    } else if (event === 'local_reading_updated') {
      await reconcile(signal, false, id ?? undefined);
    } else if (event === 'harness_prompt_finished') {
      // The event names no thread, and a cancelled turn sends no `done`: trust the pages.
      await reconcile(signal, false, id ?? undefined, undefined, false, undefined, true);
    } else if (id && live.empty) await cache.checkpoint(id);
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
            await synchronize(() => {
              // The replay after lastEventId rebuilds buffered text. Keeping it would repeat chunks.
              live.clear();
              if (lastEventId) live.resume();
              return reconcile(signal, false, undefined, undefined, false,
                () => { if (!signal.aborted) onChange(); });
            });
            if (signal.aborted) return;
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
              return;
            }
            await synchronize(() => apply(frame, signal));
            if (!signal.aborted) onChange();
          }, () => { retry = RETRY_MS; });
          if (!signal.aborted) onChange(new DaemonError('Event stream disconnected.'));
        } catch (error) {
          if (!signal.aborted) onChange(error);
          if (unauthorized(error)) return;
        } finally {
          scheduleRetry = undefined;
          clearTimeout(timer);
        }
        const waiting = pause(retry, signal);
        let woken = false;
        wakeRetry = () => { woken = true; waiting.finish(); };
        await waiting.done;
        wakeRetry = undefined;
        retry = woken ? RETRY_MS : Math.min(retry * 2, MAX_RETRY_MS);
      }
    } finally { watching = false; }
  }

  return Object.freeze({
    get profile() { return connectedProfile; },
    client, outbox, snapshot: cache.snapshot,
    async tail(threadId: string) {
      viewed = threadId;
      const page = await cache.tail(threadId);
      return page && live.overlay(threadId, page);
    },
    revision: () => revision,
    sync: () => synchronize(() => reconcile(lifetime)), watch,
  });
}
