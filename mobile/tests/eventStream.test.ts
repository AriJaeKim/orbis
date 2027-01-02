import assert from 'node:assert/strict';
import test from 'node:test';
import type { Connection } from '../src/api/connection';
import { DaemonError, type DaemonFetch } from '../src/api/daemonClient';
import { type Frame, SseAuthError, streamOnce } from '../src/api/eventStream';
import { unauthorized } from '../src/api/hostSession';
import { response } from '../src/storage/nodeSqlite';

const IDLE_MS = 35_000;
const connection: Connection = {
  serverUrl: 'https://orbis.example.invalid', token: 'a'.repeat(32), allowPrivateHttp: false,
};
const idle = () => new Promise<void>(resolve => setImmediate(resolve));

/** An event stream the test writes to. Aborting the request errors it, as fetch does. */
function openStream() {
  const state = { aborted: false, push: (_: Uint8Array) => {}, close: () => {} };
  const transport: DaemonFetch = async (_url, init) => {
    const body = new ReadableStream<Uint8Array>({ start(controller) {
      state.push = chunk => controller.enqueue(chunk);
      state.close = () => controller.close();
      init.signal.addEventListener('abort', () => {
        state.aborted = true;
        try { controller.error(new Error('aborted')); } catch { /* Already closed. */ }
      });
    } });
    return { ...response({}), body, headers: new Headers({ 'content-type': 'text/event-stream' }) };
  };
  return { state, transport };
}
const consume = async () => {};

test('an event stream silent for 35 s is dropped, and a keepalive restarts the clock', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { state, transport } = openStream();
  const ended = assert.rejects(
    streamOnce(connection, transport, null, new AbortController().signal, consume, consume), /aborted/);
  await idle();
  t.mock.timers.tick(IDLE_MS - 1);
  assert.equal(state.aborted, false);
  state.push(new TextEncoder().encode(': keepalive\n\n'));
  await idle();
  t.mock.timers.tick(IDLE_MS - 1);
  assert.equal(state.aborted, false);
  t.mock.timers.tick(1);
  assert.equal(state.aborted, true);
  await ended;
});

test('a connection that never answers is dropped after 35 s', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let aborted = false;
  const ended = assert.rejects(streamOnce(connection, (_url, init) => new Promise((_, reject) =>
    init.signal.addEventListener('abort', () => { aborted = true; reject(new Error('aborted')); })),
  null, new AbortController().signal, consume, consume), /aborted/);
  await idle();
  t.mock.timers.tick(IDLE_MS - 1);
  assert.equal(aborted, false);
  t.mock.timers.tick(1);
  assert.equal(aborted, true);
  await ended;
});

test('a 4-byte UTF-8 character survives a split at every byte', async () => {
  const wire = new TextEncoder().encode('id: ep-1\nevent: thread_message_delta\ndata: {"delta":"a🚀b"}\n\n');
  const first = wire.indexOf(0xf0);
  assert.ok(first > 0);
  for (const cut of [first + 1, first + 2, first + 3]) {
    const { state, transport } = openStream();
    const frames: Frame[] = [];
    const ended = streamOnce(connection, transport, null, new AbortController().signal,
      async () => {
        state.push(wire.subarray(0, cut));
        state.push(wire.subarray(cut));
        state.close();
      }, async frame => { frames.push(frame); });
    await ended;
    assert.deepEqual(frames, [{ id: 'ep-1', event: 'thread_message_delta', data: '{"delta":"a🚀b"}' }]);
  }
});

test('a refused token raises SseAuthError; other failures do not', async () => {
  const open = (status: number) => streamOnce(connection, async () => response({}, status), null,
    new AbortController().signal, consume, consume);
  await assert.rejects(open(401), error =>
    error instanceof SseAuthError && error.status === 401 && unauthorized(error));
  await assert.rejects(open(503), error =>
    error instanceof DaemonError && !(error instanceof SseAuthError) && error.status === 503);
});
