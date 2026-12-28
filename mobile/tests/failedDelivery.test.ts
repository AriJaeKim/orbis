import assert from 'node:assert/strict';
import test from 'node:test';
import { DaemonError, PromptRejected } from '../src/api/daemonClient';
import { deliveryRows } from '../src/components/deliveryRows';
import { AUTO_RETRY_MS, ThreadOutbox } from '../src/screens/threadOutbox';
import type { OutboxItem } from '../src/storage/types';

const flush = () => new Promise<void>(resolve => setImmediate(resolve));
const row = (id: string, state: OutboxItem['state'], error: string | null = null): OutboxItem =>
  ({ clientRequestId: id, threadId: 't', prompt: id, createdAt: 1, state, error });

/** Rows change exactly as SQLite would, unless the disk is broken. */
function harness(rows: OutboxItem[], reply: () => Promise<string>) {
  const disk = { broken: false };
  const sent: string[] = [];
  const store = new Map(rows.map(item => [item.clientRequestId, item]));
  const write = async (id: string, change?: Partial<OutboxItem>) => {
    if (disk.broken) throw new Error('disk full');
    if (change) store.set(id, { ...store.get(id)!, ...change });
    else store.delete(id);
  };
  const box = (previous?: ThreadOutbox) => new ThreadOutbox('t', {
    rows: [...store.values()], previous,
    client: {
      sendPrompt: (_, __, options) => { sent.push(options!.requestId!); return reply(); },
      steerThread: async () => { throw new Error('unused'); },
    },
    durable: {
      enqueue: async () => { throw new Error('unused'); },
      discard: id => write(id),
      markFailed: (id, error) => write(id, { state: 'failed', error }),
      async setDelivery() {}, async resumeThread() {},
      requeue: async id => {
        await write(id, { state: 'pending', error: null });
        return { id, paused: false, ahead: [] };
      },
    },
  });
  return { box, disk, sent, store };
}
const refuse = (error: Error) => () => Promise.reject(error);

test('a held message that cannot be discarded stays held in its place and never becomes retryable', async () => {
  const { box, disk, sent } = harness([row('a', 'held'), row('b', 'held')], async () => 'ok');
  const outbox = box();
  outbox.setOnline(true);
  disk.broken = true;
  assert.deepEqual(await Promise.all([outbox.cancel('a'), outbox.cancel('b')]), [false, false]);
  const state = outbox.snapshot();
  assert.deepEqual(state.blocked.map(item => item.id), ['a', 'b']);
  assert.deepEqual([state.failed, state.queue], [[], []]);
  const [shown] = deliveryRows(state, true);
  assert.deepEqual([shown.status, shown.canRetry, shown.canCancel], ['held', false, true]);
  assert.match(shown.detail, /Could not remove.*Confirm the new address/);
  await outbox.retry('a');
  outbox.resume();
  await flush();
  assert.deepEqual(sent, []);
  disk.broken = false;
  assert.equal(await outbox.cancel('a'), true);
  assert.deepEqual(outbox.snapshot().blocked.map(item => item.id), ['b']);
  outbox.dispose();
});

test('only an ambiguous failure asks the user to check history', async () => {
  for (const [error, unconfirmed] of [
    [new DaemonError('The daemon refused it.', 403), false], [new DaemonError('The daemon refused it.', 401), false],
    [new DaemonError('The daemon refused it.', 429), false], [new PromptRejected('It is uncertain.', undefined, 'prompt_outcome_unknown'), false],
    [new DaemonError('It is uncertain.', 503, 'prompt_outcome_unknown'), false],
    [new DaemonError('It failed.', 500), true], [new DaemonError('It timed out.', 408), true],
    [new DaemonError('It conflicted.', 409), true],
  ] as const) {
    const { box, store } = harness([row('a', 'pending')], refuse(error));
    const outbox = box();
    outbox.setOnline(true);
    await flush();
    const [item] = outbox.snapshot().failed;
    assert.equal(/Delivery unconfirmed/.test(item.error), unconfirmed, error.message + error.status);
    assert.equal(store.get('a')!.state, 'failed');
    assert.equal(box().snapshot().failed[0].error, item.error, 'a restart shows the same reason');
    outbox.dispose();
  }
});

test('every ID refusal needs a new ID, also when read back from disk', async () => {
  for (const code of ['prompt_id_conflict', 'client_request_id_conflict', 'prompt_id_already_used']) {
    const { box, store } = harness([row('a', 'pending')], refuse(new DaemonError('conflict', 409, code)));
    const outbox = box();
    outbox.setOnline(true);
    await flush();
    assert.equal(outbox.snapshot().failed[0].needsNewId, true, code);
    assert.equal(store.get('a')!.error, code);
    assert.deepEqual(box().snapshot().failed, [{ ...outbox.snapshot().failed[0], steerFor: undefined, probeOnBusy: false }]
      .map(({ steerFor: _, ...item }) => item));
    outbox.dispose();
  }
});

test('a failure the disk refused is disclosed, survives a new session, and is written then', async () => {
  const { box, disk, sent, store } = harness([row('a', 'pending')], refuse(new DaemonError('The daemon refused it.', 403)));
  const first = box();
  disk.broken = true;
  first.setOnline(true);
  await flush();
  assert.match(first.snapshot().failed[0].error, /can send again after a restart/);
  await first.retry('a');
  assert.deepEqual(sent, ['a'], 'a retry that cannot be written is not sent');
  assert.equal(first.snapshot().failed.length, 1);
  first.dispose();
  disk.broken = false;
  const second = box(first);
  second.setOnline(true);
  await flush();
  assert.deepEqual(sent, ['a']);
  assert.equal(store.get('a')!.state, 'failed');
  second.dispose();
});

test('a queued message retries on a silent healthy stream, and never while offline or disposed', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { box, sent } = harness([row('a', 'pending')],
    refuse(new DaemonError('busy', 409, 'thread_prompt_already_running')));
  const outbox = box();
  const wait = async (ms: number) => { t.mock.timers.tick(ms); await flush(); };
  outbox.setOnline(true);
  await flush();
  assert.equal(outbox.snapshot().held, 'busy');
  await wait(AUTO_RETRY_MS - 1);
  assert.equal(sent.length, 1);
  await wait(1);
  assert.deepEqual(sent, ['a', 'a']);
  outbox.setOnline(false);
  await wait(AUTO_RETRY_MS * 3);
  assert.equal(sent.length, 2);
  outbox.setOnline(true);
  await flush();
  assert.equal(sent.length, 3);
  outbox.dispose();
  await wait(AUTO_RETRY_MS * 3);
  assert.equal(sent.length, 3);
});
