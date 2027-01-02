import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import type { DaemonFetch } from '../src/api/daemonClient';
import {
  liveTails, MAX_LIVE_TAIL_BYTES, MAX_LIVE_TAIL_MESSAGE_BYTES, MAX_LIVE_TAIL_MESSAGES,
} from '../src/api/liveTails';
import { fixture, input, response } from '../src/storage/nodeSqlite';

const PERSIST_MS = 2_000;
const TURNS = 5_000;
const idle = () => new Promise<void>(resolve => setImmediate(resolve));
async function until(done: () => unknown, what: string) {
  for (let turn = 0; !await done(); turn++) {
    if (turn > TURNS) assert.fail('Timed out waiting for ' + what);
    await new Promise(resolve => setTimeout(resolve, 1));
  }
}
const delta = (id: string, text: string, fields: Record<string, unknown> = {}) =>
  `id: ${id}\nevent: thread_message_delta\ndata: ${
    JSON.stringify({ thread_id: 'a', message_id: 'r', delta: text, ...fields })}\n\n`;

/** One daemon with an event stream the test writes to, and thread pages it can change or hold back. */
async function daemon(t: TestContext, ids = ['a']) {
  const state = {
    reads: [] as string[], opened: [] as (string | undefined)[], refuse: 0,
    messages: [{ id: 'm', role: 'assistant', content: 'question' }],
    held: new Map<string, Promise<void>>(),
    push: (_: string) => {}, drop: () => {},
  };
  const api: DaemonFetch = async (raw, init) => {
    const url = new URL(raw);
    if (url.pathname === '/v1/events/stream') {
      state.opened.push(init.headers['Last-Event-ID']);
      if (state.refuse) { state.refuse--; return response({}, 503); }
      const body = new ReadableStream<Uint8Array>({ start(controller) {
        state.push = text => controller.enqueue(new TextEncoder().encode(text));
        state.drop = () => controller.close();
        init.signal.addEventListener('abort', () => {
          try { controller.error(new Error('aborted')); } catch { /* Already closed. */ }
        });
      } });
      return { ...response({}), body, headers: new Headers({ 'content-type': 'text/event-stream' }) };
    }
    if (url.pathname === '/v1/threads') return response({
      schema_version: 1, next_cursor: null, has_more: false, total: ids.length,
      threads: ids.map(id => ({ id, title: id, provider: 'codex', updated_at: 'r1' })),
    });
    if (url.pathname === '/v1/status') return response({ schema_version: 1, status: { meters: {} } });
    if (url.pathname === '/v1/peers') return response({ schema_version: 1, peers: [] });
    const id = url.pathname.split('/').at(-1)!;
    state.reads.push(id);
    await state.held.get(id);
    return response({ schema_version: 1, older_cursor: null, has_more: false,
      thread: { id, messages: state.messages } });
  };
  const f = fixture(t, api);
  const store = await f.open();
  const host = await store.switchTo((await store.add(input())).uuid);
  const stop = new AbortController();
  const errors: unknown[] = [];
  let changes = 0;
  let watching: Promise<void> | undefined;
  t.after(async () => { stop.abort(); await watching; });
  const text = async (message = 'r') =>
    (await host.tail('a'))?.messages.find(row => row.id === message)?.content;
  return {
    state, host, errors, text, changes: () => changes,
    cursor: async () => (await host.snapshot()).lastEventId,
    watch() {
      watching = host.watch(stop.signal, error => { if (error) errors.push(error); else changes++; },
        { autoFlush: false });
    },
    async live() {
      this.watch();
      await until(() => changes, 'connected');
      state.push('id: ep-1\nevent: heartbeat\ndata: {}\n\n');
      await until(async () => await this.cursor() === 'ep-1', 'first cursor');
    },
  };
}

test('a burst of deltas is buffered in RAM without re-reading the thread page', async t => {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 });
  const d = await daemon(t);
  await d.live();
  assert.deepEqual(d.state.reads, ['a']);
  const before = d.host.revision();
  const chunks = Array.from({ length: 200 }, (_, i) => i + ' ');
  d.state.push(chunks.map((chunk, i) => delta('ep-' + (i + 2), chunk)).join(''));
  await until(async () => await d.text() === chunks.join(''), 'buffered text');
  assert.deepEqual(d.state.reads, ['a']);
  assert.ok(d.host.revision() > before);
  // The text exists only in memory, so a reconnect must replay it.
  assert.equal(await d.cursor(), 'ep-1');

  // Two seconds on, one read refreshes the page. The daemon has not stored the message yet.
  t.mock.timers.tick(PERSIST_MS);
  d.state.push(delta('ep-202', 'more '));
  await until(() => d.state.reads.length === 2, 'periodic read');
  await idle();
  assert.equal(await d.text(), chunks.join('') + 'more ');
  assert.equal(await d.cursor(), 'ep-1');

  d.state.messages = [...d.state.messages, { id: 'r', role: 'assistant', content: 'final answer' }];
  d.state.push(delta('ep-203', '', { done: true }));
  await until(async () => await d.cursor() === 'ep-203', 'closed message');
  assert.equal(await d.text(), 'final answer');
  assert.equal(d.state.reads.length, 3);
  assert.deepEqual(d.errors, []);
});

test('a truncated delta is read from the daemon instead of appended', async t => {
  const d = await daemon(t);
  await d.live();
  d.state.messages = [{ id: 'r', role: 'assistant', content: 'whole message' }];
  d.state.push(delta('ep-2', '[truncated: payload exceeded 65536 bytes]'));
  await until(async () => await d.cursor() === 'ep-2', 'canonical read');
  assert.equal(await d.text(), 'whole message');
  assert.equal(d.state.reads.length, 2);
});

test('a reconnect resumes from the held cursor and does not repeat replayed chunks', async t => {
  const d = await daemon(t);
  await d.live();
  d.state.push(delta('ep-2', 'Hel') + delta('ep-3', 'lo'));
  await until(async () => await d.text() === 'Hello', 'buffered text');
  const first = d.changes();
  d.state.drop();
  await until(() => d.state.opened.length === 2 && d.changes() > first, 'reconnect');
  assert.deepEqual(d.state.opened, [undefined, 'ep-1']);
  d.state.push(delta('ep-2', 'Hel') + delta('ep-3', 'lo') + delta('ep-4', '!'));
  await until(async () => (await d.text())?.endsWith('!'), 'replayed text');
  assert.equal(await d.text(), 'Hello!');
});

test('a stream reset discards the buffer and shows the daemon page', async t => {
  const d = await daemon(t);
  await d.live();
  d.state.push(delta('ep-2', 'partial'));
  await until(async () => await d.text() === 'partial', 'buffered text');
  d.state.push('event: stream_reset\ndata: {}\n\n');
  await until(async () => await d.text() === undefined, 'reset');
  assert.equal(await d.text('m'), 'question');
});

test('the list and the open thread publish before the other tails arrive', async t => {
  const d = await daemon(t, ['a', 'b', 'c']);
  const release: (() => void)[] = [];
  for (const id of ['a', 'b']) d.state.held.set(id, new Promise<void>(resolve => release.push(resolve)));
  await d.host.tail('c');
  d.watch();
  await until(() => d.changes(), 'early snapshot');
  const early = await d.host.snapshot();
  assert.deepEqual(early.threads.map(row => [row.id, row.tailStale]), [['a', true], ['b', true], ['c', undefined]]);
  assert.equal(await d.text('m'), undefined);
  assert.equal((await d.host.tail('c'))!.messages[0].content, 'question');
  assert.equal(d.state.reads[0], 'c');
  release.forEach(resume => resume());
  await until(async () => (await d.host.snapshot()).threads.every(row => !row.tailStale), 'all tails');
  assert.equal(await d.text('m'), 'question');
});

test('a reply to a screen request ends the reconnect backoff at once', async t => {
  const d = await daemon(t);
  d.state.refuse = 1;
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const turns = async (done: () => boolean) => {
    for (let i = 0; i < TURNS && !done(); i++) await idle();
    assert.ok(done(), 'Timed out');
  };
  d.watch();
  await turns(() => d.errors.length === 1);
  await idle();
  assert.equal(d.state.opened.length, 1);
  await d.host.client.fetchStatus();
  // No timer has advanced.
  await turns(() => d.state.opened.length === 2);
});

const HALF_MESSAGE = 'x'.repeat(MAX_LIVE_TAIL_MESSAGE_BYTES / 4);

test('the buffer refuses text past its per-message, total and count limits', () => {
  const one = liveTails();
  assert.equal(one.append('a', 'r', HALF_MESSAGE, ''), true);
  assert.equal(one.append('a', 'r', HALF_MESSAGE, ''), true);
  assert.equal(one.append('a', 'r', 'x', ''), false);
  assert.equal(one.empty, true);
  assert.equal(one.pagedAt('a', 'r'), 0);

  const total = liveTails();
  const full = MAX_LIVE_TAIL_BYTES / MAX_LIVE_TAIL_MESSAGE_BYTES;
  for (let i = 0; i < full; i++) assert.equal(total.append('a', 'r' + i, HALF_MESSAGE + HALF_MESSAGE, ''), true);
  assert.equal(total.append('b', 'r', 'x', ''), false);

  const count = liveTails();
  for (let i = 0; i < MAX_LIVE_TAIL_MESSAGES; i++) assert.equal(count.append('t' + i, 'r', 'x', ''), true);
  assert.equal(count.append('more', 'r', 'x', ''), false);
  assert.equal(count.append('t0', 'r', 'y', ''), true);
});

test('a message past the buffer limit falls back to throttled page reads', async t => {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 });
  const d = await daemon(t);
  await d.live();
  d.state.messages = [{ id: 'r', role: 'assistant', content: 'canonical' }];
  // Eight chunks reach the limit; each stays under the event stream's own frame limit.
  const part = 'x'.repeat(MAX_LIVE_TAIL_MESSAGE_BYTES / 16);
  d.state.push(Array.from({ length: 8 }, (_, i) => delta('ep-' + (i + 2), part)).join('') + delta('ep-10', 'over'));
  await until(async () => await d.cursor() === 'ep-10', 'fallback read');
  assert.equal(await d.text(), 'canonical');
  assert.equal(d.state.reads.length, 2);
  d.state.push(delta('ep-11', 'soon'));
  await idle();
  assert.equal(d.state.reads.length, 2);
  t.mock.timers.tick(PERSIST_MS);
  d.state.messages = [{ id: 'r', role: 'assistant', content: 'canonical, longer' }];
  d.state.push(delta('ep-12', 'later'));
  await until(async () => await d.text() === 'canonical, longer', 'next read');
  assert.equal(d.state.reads.length, 3);
  assert.deepEqual(d.errors, []);
});

test('a finished turn without done drops its unsaved tail and lets the cursor advance', async t => {
  const d = await daemon(t);
  await d.live();
  d.state.push(delta('ep-2', 'never saved'));
  await until(async () => await d.text() === 'never saved', 'buffered text');
  d.state.push('id: ep-3\nevent: harness_prompt_finished\ndata: {"request_id":"q"}\n\n');
  await until(async () => await d.cursor() === 'ep-3', 'cursor past the turn');
  assert.equal(await d.text(), undefined);
  d.state.push('id: ep-4\nevent: heartbeat\ndata: {}\n\n');
  await until(async () => await d.cursor() === 'ep-4', 'later checkpoint');
  assert.deepEqual(d.errors, []);
});

test('a stale shorter page keeps the buffered text and holds the cursor', async t => {
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 });
  const d = await daemon(t);
  await d.live();
  d.state.push(delta('ep-2', 'Hel'));
  await until(async () => await d.text() === 'Hel', 'first chunk');
  d.state.messages = [{ id: 'r', role: 'assistant', content: 'Hel' }];
  t.mock.timers.tick(PERSIST_MS);
  d.state.push(delta('ep-3', 'lo'));
  await until(() => d.state.reads.length === 2, 'periodic read');
  await idle();
  assert.equal(await d.text(), 'Hello');
  assert.equal(await d.cursor(), 'ep-1');
});

test('replayed chunks the page already holds are not appended again', async t => {
  const d = await daemon(t);
  await d.live();
  d.state.push(delta('ep-2', 'Hel') + delta('ep-3', 'lo'));
  await until(async () => await d.text() === 'Hello', 'buffered text');
  d.state.messages = [{ id: 'r', role: 'assistant', content: 'Hello' }];
  const first = d.changes();
  d.state.drop();
  await until(() => d.state.opened.length === 2 && d.changes() > first, 'reconnect');
  const connected = d.changes();
  d.state.push(delta('ep-2', 'Hel') + delta('ep-3', 'lo'));
  await until(() => d.changes() >= connected + 2, 'replayed chunks');
  assert.equal(await d.text(), 'Hello');
  d.state.push(delta('ep-4', ' there'));
  await until(async () => (await d.text())?.endsWith('there'), 'new text');
  assert.equal(await d.text(), 'Hello there');
});

test('a chunk the page already ran ahead to is not appended again', () => {
  const live = liveTails();
  live.append('a', 'r', 'Hel', '');
  live.settle(new Map([['a', { messages: [{ id: 'r', role: 'assistant', content: 'Hello' }], olderCursor: null }]]));
  assert.equal(live.empty, true);
  live.append('a', 'r', 'lo', 'Hello');
  assert.equal(live.text('a', 'r'), 'Hello');
  live.append('a', 'r', '!', '');
  assert.equal(live.text('a', 'r'), 'Hello!');
});
