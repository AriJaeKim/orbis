import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { InvalidDaemonResponse } from '../src/api/contracts';
import { transaction } from '../src/storage/sql';
import type { DaemonFetch } from '../src/api/daemonClient';
import { fixture, input, response } from '../src/storage/nodeSqlite';

const post = (id: string, content: string) => ({ id, content, role: 'assistant' });
const summary = (id: string, updated_at = 'yesterday') => ({ id, title: id, provider: 'codex', updated_at });
const page = (threads: ReturnType<typeof summary>[], next_cursor: string | null = null, total = threads.length) =>
  response({ schema_version: 1, threads, next_cursor, has_more: !!next_cursor, total });
const tail = (id: string, content: string) => response({
  schema_version: 1, thread: { id, messages: [post('m', content)] }, older_cursor: 'before', has_more: true,
});
function metadata(url: URL) {
  if (url.pathname === '/v1/status') return response({ schema_version: 1, status: {
    meters: { codex: { primary: { pct: Number(url.hostname.split('.').at(-1)) } } },
  } });
  if (url.pathname === '/v1/peers') return response({ schema_version: 1,
    peers: [{ node_id: url.hostname, status: 'online', ignored: 'never store' }] });
  throw new Error('Unexpected URL ' + url);
}

test('three caches persist independent threads, messages, quotas, peers and sync ages offline', async t => {
  const f = fixture(t, async raw => {
    const url = new URL(raw);
    if (url.pathname === '/v1/threads') return page([summary('shared')]);
    if (url.pathname === '/v1/threads/shared') return tail('shared', url.origin);
    return metadata(url);
  });
  const store = await f.open();
  const ids: string[] = [];
  for (const n of [1, 2, 3]) {
    const host = await store.add(input(n));
    ids.push(host.uuid);
    const session = await store.switchTo(host.uuid);
    assert.equal((await session.snapshot()).lastSyncedAt, null);
    await session.sync();
  }
  const reopened = await f.open();
  for (const [i, host] of (await reopened.list()).entries()) {
    assert.ok(host.lastConnectedAt);
    const session = await reopened.switchTo(host.uuid);
    const cached = await session.snapshot();
    assert.ok(cached.lastSyncedAt);
    assert.equal(cached.quotas[0].windows[0].percent, i + 1);
    assert.deepEqual(cached.peers, [{ id: new URL(host.url).hostname, status: 'online' }]);
    assert.deepEqual(await session.tail('shared'), { messages: [post('m', host.url)], olderCursor: 'before' });
  }
  await reopened.edit(ids[0], input(4));
  const moved = await reopened.switchTo(ids[0]);
  assert.equal((await moved.snapshot()).lastSyncedAt, null);
  // Nothing the old address said may render under the new one.
  assert.deepEqual(await moved.snapshot(),
    { threads: [], quotas: [], peers: [], lastEventId: null, lastSyncedAt: null });
  assert.equal(await moved.tail('shared'), null);
  await moved.sync();
  assert.equal((await moved.tail('shared'))!.messages[0].content, input(4).url);
});

test('paging skips unchanged tails and only a complete snapshot can delete threads and messages', async t => {
  let mode = 'full';
  const reads: string[] = [];
  const f = fixture(t, async raw => {
    const url = new URL(raw);
    if (url.pathname === '/v1/threads') {
      assert.equal(url.searchParams.get('view'), 'summary');
      if (mode === 'legacy') return response({}, 400);
      if (mode === 'missing') return response({ schema_version: 1, threads: [] });
      if (mode === 'short') return page([summary('a')], null, 2);
      if (mode === 'complete') return page([summary('b', 'today')]);
      if (!url.searchParams.has('cursor')) return page([summary('a')], 'next', 2);
      if (mode === 'failed') return response({}, 503);
      return page([summary('b')], null, 2);
    }
    if (url.pathname.startsWith('/v1/threads/')) {
      const id = url.pathname.split('/').at(-1)!;
      reads.push(id);
      return tail(id, mode);
    }
    return metadata(url);
  });
  const store = await f.open();
  const { uuid } = await store.add(input());
  const host = await store.switchTo(uuid);
  await host.sync();
  await host.sync();
  assert.deepEqual(reads, ['a', 'b']);
  const before = await host.snapshot();
  for (mode of ['legacy', 'missing', 'short', 'failed']) {
    await assert.rejects(host.sync());
    assert.deepEqual(await host.snapshot(), before);
  }
  mode = 'complete';
  await host.sync();
  assert.deepEqual(reads, ['a', 'b', 'b']);
  assert.equal(await host.tail('a'), null);
  assert.equal((await host.tail('b'))!.messages[0].content, 'complete');
  const db = new DatabaseSync(f.path(uuid), { readOnly: true });
  try {
    assert.equal(db.prepare("SELECT count(*) AS n FROM messages WHERE threadId='a'").get()?.n, 0);
    assert.deepEqual(db.prepare('PRAGMA foreign_key_check').all(), []);
  } finally { db.close(); }
});

test('SQL constraint rolls back staged pages, isolated tail failures keep stale content', async t => {
  let revision = 'base';
  const f = fixture(t, async raw => {
    const url = new URL(raw);
    if (url.pathname === '/v1/threads') return page([summary('a', revision), summary('b', revision)]);
    if (url.pathname === '/v1/threads/a') return tail('a', revision);
    if (url.pathname === '/v1/threads/b') {
      if (revision === 'network') return response({}, 503);
      if (revision === 'duplicate') return response({ schema_version: 1, thread: {
        messages: [post('same', 'first'), post('same', 'other')],
      } });
      return tail('b', revision);
    }
    return metadata(url);
  });
  const store = await f.open();
  const host = await store.switchTo((await store.add(input())).uuid);
  await host.sync();
  const before = await host.snapshot();
  revision = 'duplicate';
  await assert.rejects(host.sync());
  assert.deepEqual(await host.snapshot(), before);
  assert.equal((await host.tail('a'))!.messages[0].content, 'base');
  revision = 'network';
  await host.sync();
  assert.equal((await host.tail('a'))!.messages[0].content, 'network');
  assert.equal((await host.tail('b'))!.messages[0].content, 'base');
  assert.equal((await host.snapshot()).threads[1].tailStale, true);
  revision = 'recovered';
  await host.sync();
  assert.equal((await host.tail('a'))!.messages[0].content, 'recovered');
});

function stream(text: string) {
  const bytes = new TextEncoder().encode(text);
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      for (let i = 0; i < bytes.length; i += 3) controller.enqueue(bytes.slice(i, i + 3));
      controller.close();
    },
  });
  return { ...response({}), body, headers: new Headers({ 'content-type': 'text/event-stream; charset=utf-8' }) };
}

test('SSE reconnect sends durable Last-Event-ID, reconciles reset, refreshes changed tail and replays outbox',
  { timeout: 8000 }, async t => {
    let streams = 0;
    let lists = 0;
    const headers: (string | undefined)[] = [];
    const sent: string[] = [];
    const reads: string[] = [];
    const stop = new AbortController();
    const transport: DaemonFetch = async (raw, init) => {
      const url = new URL(raw);
      if (url.pathname === '/v1/events/stream') {
        headers.push(init.headers['Last-Event-ID']);
        streams++;
        if (streams === 1) return stream('retry: 3000\n\nid: epoch-7\nevent: heartbeat\ndata: {}\n\n');
        return stream('event: stream_reset\ndata: {"reason":"replay_evicted"}\n\n'
          + 'event: resnapshot_required\ndata: {}\n\n'
          + 'id: epoch-9\r\nevent: thread_message_delta\r\ndata: {"thread_id":"a","delta":"猫"}\r\n\r\n'
          + 'id: epoch-10\nevent: heartbeat\ndata: {}');
      }
      if (url.pathname === '/v1/threads') {
        lists++;
        return page(lists < 3 ? [summary('a'), summary('b')] : [summary('a')]);
      }
      if (url.pathname.startsWith('/v1/threads/')) {
        const id = url.pathname.split('/').at(-1)!;
        reads.push(id);
        return tail(id, 'version ' + reads.length);
      }
      if (init.method === 'POST') {
        sent.push(JSON.parse(init.body!).client_request_id);
        return response({ ok: true, reply: 'sent' });
      }
      return metadata(url);
    };
    const f = fixture(t, transport);
    const store = await f.open();
    const host = await store.switchTo((await store.add(input())).uuid);
    const id = await host.outbox.enqueue({ prompt: 'offline', threadId: 'a' });
    await host.watch(stop.signal, error => { if (error && streams === 2) stop.abort(); });
    assert.deepEqual(headers, [undefined, 'epoch-7']);
    assert.deepEqual(sent, [id]);
    assert.equal(lists, 3);
    assert.deepEqual(reads, ['a', 'b', 'a', 'a']);
    const restored = (await (await f.open()).active())!;
    assert.equal((await restored.snapshot()).lastEventId, 'epoch-9');
    assert.deepEqual(await restored.outbox.list(), []);
    assert.equal(await restored.tail('b'), null);
    assert.equal((await restored.tail('a'))!.messages[0].content, 'version 4');
  });

test('a failed delta leaves the prior committed replay ID intact', { timeout: 4000 }, async t => {
  const stop = new AbortController();
  let requests = 0;
  const f = fixture(t, async raw => {
    const url = new URL(raw);
    if (url.pathname === '/v1/events/stream') return stream(
      'id: abc-4\nevent: heartbeat\ndata: {}\n\nid: abc-5\nevent: thread_message_delta\ndata: {"thread_id":"a"}\n\n');
    if (url.pathname === '/v1/threads') return page([summary('a')]);
    if (url.pathname === '/v1/threads/a') return ++requests === 1 ? tail('a', 'old') : response({}, 503);
    return metadata(url);
  });
  const store = await f.open();
  const host = await store.switchTo((await store.add(input())).uuid);
  await host.watch(stop.signal, error => { if (error) stop.abort(); });
  assert.equal((await host.snapshot()).lastEventId, 'abc-4');
  assert.equal((await host.tail('a'))!.messages[0].content, 'old');
});

test('404 on one tail still drains the outbox and retries while the same SSE connection stays open',
  { timeout: 6000 }, async t => {
    const stop = new AbortController();
    let streams = 0;
    let missing = true;
    const attempts: string[] = [];
    const f = fixture(t, async (raw, init) => {
      const url = new URL(raw);
      if (url.pathname === '/v1/events/stream') {
        streams++;
        const body = new ReadableStream<Uint8Array>({
          start(controller) {
            init.signal.addEventListener('abort', () => controller.close(), { once: true });
          },
        });
        return { ...response({}), body, headers: new Headers({ 'content-type': 'Text/Event-Stream; charset=utf-8' }) };
      }
      if (init.method === 'POST') {
        attempts.push(JSON.parse(init.body!).client_request_id);
        return attempts.length === 1 ? response({ error: { code: 'thread_prompt_already_running' } }, 409)
          : response({ ok: true, reply: 'sent' });
      }
      if (url.pathname === '/v1/threads') return page([summary('missing'), summary('ready')]);
      if (url.pathname === '/v1/threads/missing') return missing ? response({}, 404) : tail('missing', 'restored');
      if (url.pathname === '/v1/threads/ready') return tail('ready', 'synced');
      return metadata(url);
    });
    const store = await f.open();
    const host = await store.switchTo((await store.add(input())).uuid);
    const id = await host.outbox.enqueue({ prompt: 'queued', threadId: 'ready' });
    await host.watch(stop.signal, error => { if (!error && attempts.length === 2) stop.abort(); });
    assert.equal(streams, 1);
    assert.deepEqual(attempts, [id, id]);
    assert.deepEqual(await host.outbox.list(), []);
    assert.equal((await host.tail('ready'))!.messages[0].content, 'synced');
    assert.equal((await host.snapshot()).threads[0].tailStale, true);
    missing = false;
    const reopened = (await (await f.open()).active())!;
    await reopened.sync();
    assert.equal((await reopened.snapshot()).threads[0].tailStale, undefined);
    assert.equal((await reopened.tail('missing'))!.messages[0].content, 'restored');
  });

test('lagged and resnapshot_required share one reset, malformed delta preserves the cursor',
  { timeout: 4000 }, async t => {
    const stop = new AbortController();
    let lists = 0;
    let tails = 0;
    const f = fixture(t, async raw => {
      const url = new URL(raw);
      if (url.pathname === '/v1/events/stream') return stream(
        'event: lagged\ndata: {"reason":"subscriber_lagged"}\n\nevent: resnapshot_required\ndata: {}\n\n'
        + 'id: abc-8\nevent: heartbeat\ndata: {}\n\nid: abc-9\nevent: thread_message_delta\ndata: {bad\n\n');
      if (url.pathname === '/v1/threads') {
        lists++;
        return page([summary('a')]);
      }
      if (url.pathname === '/v1/threads/a') return tail('a', String(++tails));
      return metadata(url);
    });
    const store = await f.open();
    const host = await store.switchTo((await store.add(input())).uuid);
    let failure: unknown;
    await host.watch(stop.signal, error => {
      if (error) {
        failure = error;
        stop.abort();
      }
    });
    assert.ok(failure instanceof InvalidDaemonResponse);
    assert.equal(lists, 2);
    assert.equal(tails, 2);
    assert.equal((await host.snapshot()).lastEventId, 'abc-8');
  });

test('rollback failure cannot mask the original transaction error', async () => {
  const original = new Error('insert failed');
  await assert.rejects(transaction({
    async execAsync(sql) { if (sql === 'ROLLBACK') throw new Error('already rolled back'); },
    async runAsync() {}, async getAllAsync() { return []; }, async closeAsync() {},
  }, async () => { throw original; }), error => error === original);
});

test('a successful delta clears only its own stale tail flag without another listing',
  { timeout: 4000 }, async t => {
    const stop = new AbortController();
    let lists = 0;
    let reads = 0;
    const f = fixture(t, async raw => {
      const url = new URL(raw);
      if (url.pathname === '/v1/events/stream') return stream(
        'id: abc-6\nevent: thread_message_delta\ndata: {"thread_id":"a"}\n\n');
      if (url.pathname === '/v1/threads') {
        lists++;
        return page([summary('a'), summary('b')]);
      }
      if (url.pathname === '/v1/threads/a') return ++reads === 1 ? response({}, 404) : tail('a', 'fresh');
      if (url.pathname === '/v1/threads/b') return response({}, 404);
      return metadata(url);
    });
    const store = await f.open();
    const host = await store.switchTo((await store.add(input())).uuid);
    await host.watch(stop.signal, error => { if (error) stop.abort(); });
    const restored = (await (await f.open()).active())!;
    const snapshot = await restored.snapshot();
    assert.equal(lists, 1);
    assert.equal(snapshot.lastEventId, 'abc-6');
    assert.equal((await restored.tail('a'))!.messages[0].content, 'fresh');
    assert.deepEqual(snapshot.threads.map(row => [row.id, row.tailStale]), [['a', undefined], ['b', true]]);
  });
