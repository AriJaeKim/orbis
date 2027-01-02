import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import type { Connection } from '../src/api/connection';
import { resolveConsoleThreads } from '../src/api/consoleProjection';
import { InvalidDaemonResponse } from '../src/api/contracts';
import { createDaemonClient, DaemonError, type DaemonFetch } from '../src/api/daemonClient';
import { type Frame, streamOnce } from '../src/api/eventStream';
import { fixture, input, response } from '../src/storage/nodeSqlite';

const conn: Connection = {
  serverUrl: 'https://orbis.example.invalid',
  token: 'a'.repeat(32),
  allowPrivateHttp: false,
};

function chunkedStream(chunks: Uint8Array[]) {
  let index = 0;
  return {
    getReader() {
      return {
        async read(): Promise<{ done: boolean; value?: Uint8Array }> {
          if (index >= chunks.length) return { done: true };
          return { done: false, value: chunks[index++] };
        },
        async cancel() {},
      };
    },
  };
}

function sseTransport(chunks: Uint8Array[], contentType = 'text/event-stream; charset=utf-8'): DaemonFetch {
  return async () => ({
    status: 200,
    ok: true,
    json: async () => ({}),
    headers: new Headers({ 'content-type': contentType }),
    body: chunkedStream(chunks),
  });
}

test('streamOnce strips a leading UTF-8 BOM even when split across initial byte chunks', async () => {
  const payload = '\uFEFFid: ep1-7\nevent: local_reading_updated\ndata: {"ok":true}\n\n';
  const raw = new TextEncoder().encode(payload);
  // Split right inside the 3-byte UTF-8 BOM (0xEF 0xBB 0xBF).
  const chunks = [raw.subarray(0, 1), raw.subarray(1, 2), raw.subarray(2)];
  const frames: Frame[] = [];
  await streamOnce(conn, sseTransport(chunks), null, new AbortController().signal,
    async () => {}, async frame => { frames.push(frame); });
  assert.deepEqual(frames, [{
    id: 'ep1-7',
    event: 'local_reading_updated',
    data: '{"ok":true}',
  }]);
});

test('streamOnce reassembles multi-byte UTF-8 and CRLF frames across chunks and drops unterminated EOF tails', async () => {
  const wire = [
    ': keepalive\r\n\r\n',
    'id: ep_2-10\r\nevent: thread_message_delta\r\ndata: {"thread_id":"t1",\r\ndata: "text":"🚀 ok"}\r\n\r\n',
    'id: ep_2-11\r\nevent: thread_message_delta\r\ndata: {"truncated":true',
  ].join('');
  const bytes = new TextEncoder().encode(wire);
  // Slice every 5 bytes so CRLF boundaries and the 4-byte emoji straddle chunks.
  const chunks: Uint8Array[] = [];
  for (let i = 0; i < bytes.length; i += 5) chunks.push(bytes.subarray(i, i + 5));
  const frames: Frame[] = [];
  await streamOnce(conn, sseTransport(chunks), null, new AbortController().signal,
    async () => {}, async frame => { frames.push(frame); });
  assert.deepEqual(frames, [{
    id: 'ep_2-10',
    event: 'thread_message_delta',
    data: '{"thread_id":"t1",\n"text":"🚀 ok"}',
  }]);
});

test('streamOnce supports field-only data lines, empty event reset to message, and empty id reset to null', async () => {
  const wire = [
    'event: custom\nevent:\nid: ep-1\nid:\ndata\ndata: second\n\n',
    'event: heartbeat\ndata\n\n',
  ].join('');
  const frames: Frame[] = [];
  await streamOnce(conn, sseTransport([new TextEncoder().encode(wire)]), null, new AbortController().signal,
    async () => {}, async frame => { frames.push(frame); });
  assert.deepEqual(frames, [
    { id: null, event: 'message', data: '\nsecond' },
    { id: null, event: 'heartbeat', data: '' },
  ]);
});

test('streamOnce fails closed on malformed cursor IDs and oversized pre-decode chunks', async () => {
  for (const badId of ['../evil-1', 'ep-', '-9', 'ep 1-2', 'ep-123456789012345678901']) {
    const bytes = new TextEncoder().encode(`id: ${badId}\ndata: {}\n\n`);
    await assert.rejects(
      streamOnce(conn, sseTransport([bytes]), null, new AbortController().signal, async () => {}, async () => {}),
      InvalidDaemonResponse,
      badId,
    );
  }
  const hugeChunk = new Uint8Array(256 * 1024 * 4 + 1).fill(0x61);
  await assert.rejects(
    streamOnce(conn, sseTransport([hugeChunk]), null, new AbortController().signal, async () => {}, async () => {}),
    InvalidDaemonResponse,
  );
});

test('streamOnce rejects non-SSE content-type and omits invalid resume cursors from Last-Event-ID', async () => {
  await assert.rejects(
    streamOnce(conn, sseTransport([], 'application/json'), null, new AbortController().signal,
      async () => {}, async () => {}),
    InvalidDaemonResponse,
  );

  const seenHeaders: Array<string | undefined> = [];
  const transport: DaemonFetch = async (_url, init) => {
    seenHeaders.push(init.headers['Last-Event-ID']);
    return {
      status: 200,
      ok: true,
      json: async () => ({}),
      headers: new Headers({ 'content-type': 'text/event-stream' }),
      body: chunkedStream([]),
    };
  };
  await streamOnce(conn, transport, 'bad cursor', new AbortController().signal, async () => {}, async () => {});
  await streamOnce(conn, transport, 'valid_epoch-42', new AbortController().signal, async () => {}, async () => {});
  assert.deepEqual(seenHeaders, [undefined, 'valid_epoch-42']);
});

function hostHarness(t: TestContext, onStream: (attempt: number, lastEventId: string | undefined, ctrl: {
  push: (wire: string) => void; close: () => void; fail: () => Response | null;
}) => DaemonResponseOrThrow) {
  const f = fixture(t, async (raw, init) => {
    const path = new URL(raw).pathname;
    if (path === '/v1/events/stream') {
      attempt += 1;
      let push = (_: string) => {};
      let close = () => {};
      const body = new ReadableStream<Uint8Array>({
        start(controller) {
          const enc = new TextEncoder();
          push = (wire: string) => controller.enqueue(enc.encode(wire));
          close = () => controller.close();
          init.signal?.addEventListener('abort', () => {
            try { controller.error(new Error('aborted')); } catch {}
          });
        },
      });
      const outcome = onStream(attempt, init.headers['Last-Event-ID'], { push, close, fail: () => null });
      if (outcome.kind === 'error') return response({}, outcome.status);
      outcome.afterOpen?.({ push, close });
      return { ...response({}), body, headers: new Headers({ 'content-type': 'text/event-stream' }) };
    }
    if (path === '/v1/threads') {
      return response({
        schema_version: 1, next_cursor: null, has_more: false, total: 1,
        threads: [{ id: 'main-console', title: 'Main', provider: 'codex', updated_at: 'r1' }],
      });
    }
    if (path === '/v1/status') return response({ schema_version: 1, status: { meters: {} } });
    if (path === '/v1/peers') return response({ schema_version: 1, peers: [] });
    return response({
      schema_version: 1, older_cursor: null, has_more: false,
      thread: { id: 'main-console', messages: [{ id: 'm1', role: 'assistant', content: 'hi' }] },
    });
  });
  let attempt = 0;
  return { f, attempts: () => attempt };
}

type DaemonResponseOrThrow =
  | { kind: 'error'; status: number }
  | { kind: 'ok'; afterOpen?: (io: { push: (wire: string) => void; close: () => void }) => void };

const drainMicrotasks = async (rounds = 15) => {
  for (let i = 0; i < rounds; i++) {
    await new Promise<void>(resolve => setImmediate(resolve));
  }
};

test('hostSession resets reconnect backoff after an idle keepalive-only live session', async t => {
  let liveStreamIo: { push: (wire: string) => void; close: () => void } | undefined;
  const { f, attempts } = hostHarness(t, (n) => {
    // Attempts 1 & 2 fail (backoff grows 1000 -> 2000 -> 4000). Attempt 3 connects cleanly.
    if (n <= 2) return { kind: 'error', status: 503 };
    return { kind: 'ok', afterOpen: io => { liveStreamIo = io; } };
  });
  const store = await f.open();
  await store.add(input());
  const session = (await store.active())!;
  const stop = new AbortController();
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const watching = session.watch(stop.signal, () => {}, { autoFlush: false });

  await drainMicrotasks();
  assert.equal(attempts(), 1);

  // First retry waits 1,000 ms; second retry backs off to 2,000 ms.
  t.mock.timers.tick(1_000);
  await drainMicrotasks();
  assert.equal(attempts(), 2);

  t.mock.timers.tick(2_000);
  await drainMicrotasks();
  assert.equal(attempts(), 3);
  assert.ok(liveStreamIo);

  // Only SSE comment keepalives arrive (no sequenced data frames), then the stream closes.
  liveStreamIo.push(': keepalive\n\n');
  await drainMicrotasks();
  liveStreamIo.close();
  await drainMicrotasks();

  // The keepalive reset the backoff, so attempt 4 fires after 1,000 ms (NOT 4,000 ms).
  t.mock.timers.tick(1_000);
  await drainMicrotasks();
  assert.equal(attempts(), 4);

  stop.abort();
  await watching;
});

for (const [name, wire] of [
  ['immediate EOF', ''],
  ['a malformed first frame', 'id: ../bad-1\ndata: {}\n\n'],
  ['a first frame the session rejects', 'id: ep1-1\nevent: thread_message_delta\ndata: {\n\n'],
]) {
  test(`hostSession keeps exponential backoff when an opened stream ends in ${name}`, async t => {
    const { f, attempts } = hostHarness(t, () => ({ kind: 'ok', afterOpen: io => {
      if (wire) io.push(wire);
      io.close();
    } }));
    const store = await f.open();
    await store.add(input());
    const session = (await store.active())!;
    const stop = new AbortController();
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const watching = session.watch(stop.signal, () => {}, { autoFlush: false });

    await drainMicrotasks(30);
    assert.equal(attempts(), 1);
    for (const [index, delay] of [1_000, 2_000, 4_000].entries()) {
      t.mock.timers.tick(delay - 1);
      await drainMicrotasks(30);
      assert.equal(attempts(), index + 1);
      t.mock.timers.tick(1);
      await drainMicrotasks(30);
      assert.equal(attempts(), index + 2);
    }

    stop.abort();
    await watching;
  });
}

test('hostSession recovers current_cursor from stream_reset + resnapshot_required for the next reconnect', async t => {
  const seenCursors: Array<string | undefined> = [];
  let streamIo: { push: (wire: string) => void; close: () => void } | undefined;
  const { f } = hostHarness(t, (_n, lastEventId) => {
    seenCursors.push(lastEventId);
    return { kind: 'ok', afterOpen: io => { streamIo = io; } };
  });
  const store = await f.open();
  await store.add(input());
  const session = (await store.active())!;
  const stop = new AbortController();
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const watching = session.watch(stop.signal, () => {}, { autoFlush: false });

  await drainMicrotasks(20);
  assert.ok(streamIo);
  streamIo.push('id: oldEpoch-9\nevent: heartbeat\ndata: {}\n\n');
  await drainMicrotasks(20);
  assert.equal((await session.snapshot()).lastEventId, 'oldEpoch-9');

  // Daemon restart emits stream_reset followed by resnapshot_required with newEpoch-4, then drops.
  streamIo.push('event: stream_reset\ndata: {"reason":"epoch_mismatch"}\n\n');
  streamIo.push('event: resnapshot_required\ndata: {"reason":"epoch_mismatch","current_cursor":"newEpoch-4","replay_truncated":true}\n\n');
  await drainMicrotasks(30);
  assert.equal((await session.snapshot()).lastEventId, 'newEpoch-4');

  streamIo.close();
  await drainMicrotasks(20);
  t.mock.timers.tick(1_000);
  await drainMicrotasks(20);
  assert.deepEqual(seenCursors, [undefined, 'newEpoch-4']);

  stop.abort();
  await watching;
});

test('hostSession preserves replay cursor on non-truncated lagged notice and advances on truncated lag', async t => {
  let streamIo: { push: (wire: string) => void; close: () => void } | undefined;
  const { f } = hostHarness(t, () => ({ kind: 'ok', afterOpen: io => { streamIo = io; } }));
  const store = await f.open();
  await store.add(input());
  const session = (await store.active())!;
  const stop = new AbortController();
  const watching = session.watch(stop.signal, () => {}, { autoFlush: false });

  await drainMicrotasks(20);
  assert.ok(streamIo);
  streamIo.push('id: ep1-12\nevent: heartbeat\ndata: {}\n\n');
  await drainMicrotasks(20);

  // Non-truncated subscriber_lagged keeps ep1-12 so owed replay frames remain ordered.
  streamIo.push('event: lagged\ndata: {}\n\n');
  streamIo.push('event: resnapshot_required\ndata: {"reason":"subscriber_lagged","current_cursor":"ep1-50","replay_truncated":false}\n\n');
  await drainMicrotasks(30);
  assert.equal((await session.snapshot()).lastEventId, 'ep1-12');

  // Truncated lag advances to the reported current_cursor.
  streamIo.push('event: lagged\ndata: {}\n\n');
  streamIo.push('event: resnapshot_required\ndata: {"reason":"subscriber_lagged","current_cursor":"ep1-80","replay_truncated":true}\n\n');
  await drainMicrotasks(30);
  assert.equal((await session.snapshot()).lastEventId, 'ep1-80');

  stop.abort();
  await watching;
});

test('resolveConsoleThreads drops stale partial pages on pagination error, live state, or client switch', () => {
  const clientA = { id: 'A' };
  const clientB = { id: 'B' };
  const cached = [{ id: 'cached-1' }, { id: 'cached-2' }];
  const page1 = [{ id: 'partial-1' }];
  const complete = [{ id: 'full-1' }, { id: 'full-2' }, { id: 'full-3' }];

  // In-progress offline pagination for active client shows partial page 1.
  assert.deepEqual(resolveConsoleThreads('offline', clientA, undefined, '', { client: clientA, rows: page1 }, cached), page1);
  // Complete offline listing supersedes partial rows.
  assert.deepEqual(resolveConsoleThreads('offline', clientA, complete, '', { client: clientA, rows: page1 }, cached), complete);
  // Mid-pagination error drops truncated partial rows and falls back to complete cached snapshot.
  assert.deepEqual(resolveConsoleThreads('offline', clientA, undefined, 'Thread list incomplete.', { client: clientA, rows: page1 }, cached), cached);
  // Switching host/client never leaks Client A's partial rows onto Client B.
  assert.deepEqual(resolveConsoleThreads('offline', clientB, undefined, '', { client: clientA, rows: page1 }, cached), cached);
  // Live/connecting states always use the authoritative synced snapshot.
  assert.deepEqual(resolveConsoleThreads('live', clientA, complete, '', { client: clientA, rows: page1 }, cached), cached);
});

test('fetchThreads restarts cleanly once on 409 cursor_expired without mixing pre-expiry pages', async () => {
  let calls = 0;
  const partialPages: string[][] = [];
  const api = createDaemonClient(conn, async (url) => {
    calls += 1;
    const cursor = new URL(url).searchParams.get('cursor');
    if (calls === 1) {
      assert.equal(cursor, null);
      return response({
        schema_version: 1, has_more: true, next_cursor: 'cur_old_1',
        threads: [{ id: 'stale_thread', title: 'Stale', provider: 'codex' }],
      });
    }
    if (calls === 2) {
      assert.equal(cursor, 'cur_old_1');
      return response({ schema_version: 1, ok: false, error: { code: 'cursor_expired' } }, 409);
    }
    if (calls === 3) {
      assert.equal(cursor, null);
      return response({
        schema_version: 1, has_more: true, next_cursor: 'cur_new_1',
        threads: [{ id: 'fresh_1', title: 'Fresh 1', provider: 'codex' }],
      });
    }
    assert.equal(cursor, 'cur_new_1');
    return response({
      schema_version: 1, has_more: false, next_cursor: null,
      threads: [{ id: 'fresh_2', title: 'Fresh 2', provider: 'claude' }],
    });
  });

  const threads = await api.fetchThreads(undefined, rows => partialPages.push(rows.map(r => r.id)));
  assert.deepEqual(threads.map(t => t.id), ['fresh_1', 'fresh_2']);
  assert.deepEqual(partialPages, [['stale_thread'], ['fresh_1']]);

  // A second cursor_expired in the same read fails closed instead of looping forever.
  let loopCalls = 0;
  const broken = createDaemonClient(conn, async () => {
    loopCalls += 1;
    if (loopCalls % 2 === 1) {
      return response({
        schema_version: 1, has_more: true, next_cursor: 'cur_' + loopCalls,
        threads: [{ id: 't_' + loopCalls, title: 'T', provider: 'codex' }],
      });
    }
    return response({ schema_version: 1, ok: false, error: { code: 'cursor_expired' } }, 409);
  });
  await assert.rejects(broken.fetchThreads(), (err: unknown) =>
    err instanceof DaemonError && err.status === 409 && err.code === 'cursor_expired');
  assert.equal(loopCalls, 4);
});
