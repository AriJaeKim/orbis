import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import test, { afterEach } from 'node:test';
import { createDaemonClient, type DaemonFetch } from '../src/api/daemonClient';
import { AUTO_RETRY_MS, canSteer, ThreadOutbox } from '../src/screens/threadOutbox';
import { fixture, input, response } from '../src/storage/nodeSqlite';
import type { DurableOutbox } from '../src/storage/types';

type OutboxInput = Parameters<DurableOutbox['enqueue']>[0];

const connection = { serverUrl: 'https://orbis.example.org', token: 'a'.repeat(32), allowPrivateHttp: false };
const flush = () => new Promise<void>(resolve => setImmediate(resolve));
const prompt = '/v1/prompt';
const steer = prompt + '/steer';
const idle = { schema_version: 1, error: { code: 'thread_idle' } };
const mismatch = { schema_version: 1, error: { code: 'steer_turn_mismatch' } };
const busy = { schema_version: 1, error: { code: 'thread_prompt_already_running' } };

// A held message keeps a retry timer, which would hold the process open.
const boxes: ThreadOutbox[] = [];
afterEach(() => { for (const box of boxes.splice(0)) box.dispose(); });

function harness(timeoutMs?: number) {
  type Call = {
    path: string; body: Record<string, string>;
    finish(data: unknown, status?: number): void; fail(): void;
  };
  const calls: Call[] = [];
  const transport: DaemonFetch = (url, init) => new Promise((resolve, reject) => {
    assert.equal(init.method, 'POST');
    calls.push({
      path: new URL(url).pathname, body: JSON.parse(init.body!),
      finish: (data, status = 200) => resolve({ ok: status >= 200 && status < 300, status, json: async () => data }),
      fail: () => reject(new Error('offline')),
    });
  });
  const client = createDaemonClient(connection, transport, timeoutMs);
  const rows = new Map<string, OutboxInput>();
  const disk = { full: false };
  const clock = { now: 0 };
  const durable = {
    async enqueue(item: OutboxInput) {
      if (disk.full) throw new Error('disk full');
      const id = randomUUID();
      rows.set(id, item);
      return id;
    },
    async discard(id: string) { rows.delete(id); },
    async markFailed() {},
    async requeue(id: string, newId?: boolean) {
      if (!newId) return { id, paused: false, ahead: [] };
      if (disk.full) throw new Error('disk full');
      const next = randomUUID();
      rows.set(next, rows.get(id)!);
      rows.delete(id);
      return { id: next, paused: false, ahead: [] };
    },
    async setDelivery(id: string, deliveryMode: 'prompt' | 'steer', expectedRequestId?: string) {
      if (disk.full) throw new Error('disk full');
      rows.set(id, { ...rows.get(id)!, deliveryMode, expectedRequestId });
    },
    async resumeThread() {},
  };
  const box = (threadId: string) => new ThreadOutbox(threadId, { client, durable, now: () => clock.now });
  const a = box('thread:a');
  const b = box('thread:b');
  boxes.push(a, b);
  a.setOnline(true);
  b.setOnline(true);
  function receipt(index: number) {
    const { thread_id, requestId } = calls[index].body;
    return {
      schema_version: 1, ok: true, target_active: true, delivery: 'active_turn', queued_count: 1,
      steer: { id: 'steer_abc', status: 'waiting', target_id: thread_id, requestId },
    };
  }
  return { a, b, calls, receipt, rows, disk, clock };
}

async function submit(box: ThreadOutbox, text: string, uploads?: string[]) {
  box.edit(text);
  const revision = box.snapshot().revision;
  box.submit(revision, 'before', uploads);
  await flush();
  return revision;
}

test('switching threads isolates in-flight requests, identical edits, stale taps and replies', async () => {
  const { a, b, calls } = harness();
  a.edit('same');
  const { revision } = a.snapshot();
  // Both taps land before the first save finishes.
  a.submit(revision, 'before');
  a.submit(revision, 'before');
  a.edit('same');
  a.submit(revision, 'before');
  await flush();
  assert.equal(calls.length, 1);
  await submit(b, 'other');
  b.edit('next');
  assert.deepEqual(calls.map(x => [x.path, x.body.thread_id]), [[prompt, 'thread:a'], [prompt, 'thread:b']]);
  assert.notEqual(calls[0].body.prompt_id, calls[1].body.prompt_id);
  calls[1].finish({ ok: true, reply: 'B' });
  await flush();
  assert.equal(a.snapshot().reply, undefined);
  calls[0].finish({ ok: true, reply: 'A' });
  await flush();
  assert.equal(a.snapshot().draft, 'same');
  assert.equal(b.snapshot().draft, 'next');
  assert.deepEqual(a.snapshot().reply, { content: 'A', previousId: 'before' });
  assert.equal(b.snapshot().reply?.content, 'B');
});

test('Auto matches desktop single-line Unicode limits and excludes attachments', () => {
  assert.equal(canSteer('😀'.repeat(160)), true);
  for (const value of [' ', '😀'.repeat(161), 'x\ny', 'x\r', '\u2028x', 'x\u0085y',
    'Attached file: notes.txt', '![File](/v1/uploads/att-one.png)', 'C:\\work\\image.jpg']) {
    assert.equal(canSteer(value), false);
  }
  assert.equal(canSteer('ok', ['att-one.png']), false);
});

test('short steers are serialized, scoped, and only acknowledged as queued', async () => {
  const { a, calls, receipt, rows } = harness();
  await submit(a, 'first');
  await submit(a, 'second');
  await submit(a, 'third');
  assert.deepEqual(calls.map(call => call.path), [prompt, steer]);
  const requestId = a.snapshot().steering?.id;
  assert.ok(requestId);
  const expectedRequestId = calls[0].body.client_request_id;
  assert.ok(expectedRequestId);
  assert.equal(expectedRequestId, calls[0].body.prompt_id);
  assert.notEqual(expectedRequestId, requestId);
  assert.equal(rows.get(requestId)?.deliveryMode, 'steer');
  assert.equal(rows.get(requestId)?.expectedRequestId, expectedRequestId);
  assert.deepEqual(calls[1].body, {
    thread_id: 'thread:a', message: 'second', requestId, whenIdle: 'reject', expectedRequestId,
  });
  assert.equal(a.snapshot().notices.length, 0);
  calls[1].finish(receipt(1));
  await flush();
  assert.equal(calls[2].path, steer);
  assert.equal(calls[2].body.expectedRequestId, expectedRequestId);
  assert.notEqual(calls[2].body.requestId, requestId);
  calls[2].finish(receipt(2));
  calls[0].finish({ ok: true, reply: 'first reply' });
  await flush();
  assert.deepEqual(a.snapshot().notices.map(item => item.text), ['second', 'third']);
  assert.equal(a.snapshot().reply?.content, 'first reply');
  assert.equal(calls.length, 3);
});

test('long turns and uploads cannot be overtaken by a short follow-up', async () => {
  const { a, calls } = harness();
  const ids = ['att-one.png'];
  await submit(a, 'first');
  await submit(a, 'x'.repeat(161));
  await submit(a, 'attachment', ids);
  ids.pop();
  await submit(a, 'last');
  const queued = a.snapshot().queue;
  assert.equal(queued.length, 3);
  for (let i = 0; i < 4; i++) {
    assert.equal(calls.length, i + 1);
    assert.equal(calls[i].path, prompt);
    assert.equal(calls[i].body.record_in_thread, true);
    calls[i].finish({ ok: true, reply: String(i) });
    await flush();
  }
  assert.deepEqual(calls.slice(1).map(x => x.body.prompt_id), queued.map(x => x.id));
  assert.deepEqual(calls[2].body.attachments, [{ upload_id: 'att-one.png' }]);
  assert.equal(calls[3].body.prompt, 'last');
});

for (const refusal of [idle, mismatch]) for (const replyFirst of [true, false]) {
  test(refusal.error.code + ' queues exactly once with original ID, reply first = ' + replyFirst, async () => {
    const { a, calls } = harness();
    await submit(a, 'first');
    await submit(a, 'second');
    await submit(a, 'third');
    const reply = () => calls[0].finish({ ok: true, reply: 'first' });
    const reject = () => calls[1].finish(refusal, 409);
    (replyFirst ? reply : reject)();
    await flush();
    assert.equal(calls.length, 2);
    (replyFirst ? reject : reply)();
    await flush();
    assert.equal(calls[2].path, prompt);
    assert.equal(calls[2].body.prompt_id, calls[1].body.requestId);
    assert.equal(calls[2].body.prompt, 'second');
    calls[2].finish({ ok: true, reply: 'second' });
    await flush();
    assert.equal(calls[3].body.prompt, 'third');
    calls[3].finish({ ok: true, reply: 'third' });
    await flush();
    assert.equal(calls.length, 4);
  });
}

test('lost, ambiguous or mismatched steer receipts never fall back to a fresh prompt', async () => {
  for (const kind of ['lost', 'conflicting', 'wrong target', 'wrong ID', 'duplicate', 'invalid status', 'wrong schema']) {
    const { a, calls, receipt } = harness();
    await submit(a, 'first');
    await submit(a, 'unknown');
    a.edit('new draft');
    const data = receipt(1);
    switch (kind) {
      case 'lost': calls[1].fail(); break;
      case 'conflicting': calls[1].finish({ ...mismatch, ok: true }, 409); break;
      case 'wrong target': calls[1].finish({ ...data, steer: { ...data.steer, target_id: 'thread:b' } }); break;
      case 'wrong ID': calls[1].finish({ ...data, steer: { ...data.steer, requestId: 'other' } }); break;
      case 'duplicate': calls[1].finish({ error: { code: 'duplicate_request_id' } }, 409); break;
      case 'invalid status': calls[1].finish(mismatch, 503); break;
      case 'wrong schema': calls[1].finish({ ...idle, schema_version: 2 }, 409); break;
    }
    calls[0].finish({ ok: true, reply: 'ok' });
    await flush();
    await a.resume();
    assert.equal(calls.length, 2);
    assert.equal(a.snapshot().draft, 'new draft');
    assert.match(a.snapshot().failed[0].error, /unconfirmed/);
  }
});

test('a timeout ignores even a late idle result', async () => {
  const { a, calls } = harness(50);
  await submit(a, 'first');
  await submit(a, 'timeout');
  calls[0].finish({ ok: true, reply: 'ok' });
  await new Promise(resolve => setTimeout(resolve, 120));
  calls[1].finish(idle, 409);
  await flush();
  assert.equal(calls.length, 2);
  assert.match(a.snapshot().failed[0].error, /too long/);
});

test('unconfirmed prompts never replay on their own and only untouched queued work can resume', async () => {
  const { a, calls } = harness();
  await submit(a, 'unknown');
  await submit(a, 'later\nturn');
  a.edit('keep');
  // Accepted, but without the reply that proves it finished.
  calls[0].finish({ ok: true });
  await flush();
  assert.equal(calls.length, 1);
  assert.equal(a.snapshot().held, 'unconfirmed');
  const failedId = a.snapshot().failed[0].id;
  a.copyToDraft(failedId);
  assert.equal(a.snapshot().draft, 'keep');
  a.edit('');
  a.copyToDraft(failedId);
  assert.equal(a.snapshot().draft, 'unknown');
  assert.equal(calls.length, 1);
  await a.resume();
  assert.equal(calls[1].body.prompt, 'later\nturn');
  calls[1].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(calls.length, 2);
});

test('a busy external turn can receive a steer without a busy-idle replay loop', async () => {
  const { a, calls } = harness();
  await submit(a, 'short');
  calls[0].finish(busy, 409);
  await flush();
  assert.equal(calls[1].path, steer);
  assert.equal('expectedRequestId' in calls[1].body, false);
  assert.equal(calls[1].body.requestId, calls[0].body.prompt_id);
  calls[1].finish(idle, 409);
  await flush();
  calls[2].finish(busy, 409);
  await flush();
  assert.equal(calls.length, 3);
  assert.equal(a.snapshot().held, 'busy');
});

for (const busyFirst of [true, false]) {
  test('parent busy and steer mismatch preserve FIFO across repeated busy turns, busy first = ' + busyFirst, async () => {
    const { a, calls } = harness();
    await submit(a, 'parent');
    await submit(a, 'correction');
    const parentId = calls[0].body.client_request_id;
    const childId = calls[1].body.requestId;
    const refuseParent = () => calls[0].finish(busy, 409);
    const refuseSteer = () => calls[1].finish(mismatch, 409);
    (busyFirst ? refuseParent : refuseSteer)();
    await flush();
    await submit(a, 'later');
    (busyFirst ? refuseSteer : refuseParent)();
    await flush();
    assert.equal(calls.length, 2);
    assert.equal(a.snapshot().held, 'busy');
    assert.deepEqual(a.snapshot().queue.map(item => item.text), ['parent', 'correction', 'later']);
    assert.deepEqual(a.snapshot().notices, []);
    await a.resume();
    calls[2].finish(busy, 409);
    await flush();
    assert.equal(calls.length, 3);
    await a.resume();
    calls[3].finish({ ok: true, reply: 'parent' });
    await flush();
    calls[4].finish(busy, 409);
    await flush();
    assert.equal(calls.length, 5);
    assert.equal(a.snapshot().held, 'busy');
    await a.resume();
    calls[5].finish({ ok: true, reply: 'correction' });
    await flush();
    assert.deepEqual(calls.slice(2).map(call => call.path), Array(5).fill(prompt));
    assert.deepEqual(calls.slice(2, 6).map(call => call.body.client_request_id),
      [parentId, parentId, childId, childId]);
    assert.equal(calls[6].body.prompt, 'later');
    calls[6].finish({ ok: true, reply: 'done' });
    await flush();
  });
}

test('a delayed follow-up during an unresolved steer cannot probe another active turn', async () => {
  const { a, calls, receipt } = harness();
  await submit(a, 'first');
  await submit(a, 'second');
  calls[0].finish({ ok: true, reply: 'done' });
  await flush();
  await submit(a, 'late');
  assert.equal(calls.length, 2);
  calls[1].finish(receipt(1));
  await flush();
  assert.equal(calls[2].body.prompt, 'late');
  calls[2].finish(busy, 409);
  await flush();
  assert.equal(calls.length, 3);
  assert.equal(a.snapshot().held, 'busy');
  assert.equal(a.snapshot().queue[0].id, calls[2].body.client_request_id);
});

test('a late mismatch after an unusable parent response waits for manual continuation', async () => {
  const { a, calls } = harness();
  await submit(a, 'parent');
  await submit(a, 'correction');
  calls[0].finish({ ok: true });
  await flush();
  calls[1].finish(mismatch, 409);
  await flush();
  assert.equal(calls.length, 2);
  assert.equal(a.snapshot().held, 'unconfirmed');
  assert.deepEqual(a.snapshot().failed.map(item => item.text), ['parent']);
  await a.resume();
  assert.equal(calls[2].body.prompt, 'correction');
  calls[2].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(calls.length, 3);
});

test('busy first submission and idle steer stay in order when both were refused', async () => {
  const { a, calls } = harness();
  await submit(a, 'first');
  await submit(a, 'second');
  calls[0].finish(busy, 409);
  await flush();
  calls[1].finish(idle, 409);
  await flush();
  assert.deepEqual(a.snapshot().queue.map(entry => entry.text), ['first', 'second']);
  assert.equal(calls.length, 2);
  await a.resume();
  await a.resume();
  assert.equal(calls.length, 3);
  assert.equal(calls[2].body.prompt_id, calls[0].body.prompt_id);
  calls[2].finish({ ok: true, reply: 'one' });
  await flush();
  assert.equal(calls[3].body.prompt_id, calls[1].body.requestId);
  calls[3].finish({ ok: true, reply: 'two' });
  await flush();
  assert.equal(calls.length, 4);
});

test('an ambiguous steer pauses untouched work without blocking another thread', async () => {
  const { a, b, calls } = harness();
  await submit(a, 'first');
  await submit(a, 'uncertain');
  await submit(a, 'still queued');
  calls[1].fail();
  await flush();
  await submit(b, 'different');
  assert.equal(calls[2].body.thread_id, 'thread:b');
  calls[2].finish({ ok: true, reply: 'reply to b' });
  calls[0].finish({ ok: true, reply: 'reply to a' });
  await flush();
  assert.equal(calls.length, 3);
  assert.equal(a.snapshot().held, 'unconfirmed');
  assert.equal(b.snapshot().notices.length, 0);
  await a.resume();
  assert.equal(calls[3].body.thread_id, 'thread:a');
  assert.equal(calls[3].body.prompt, 'still queued');
  calls[3].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(calls.length, 4);
});

test('disconnect stops queued writes even when an old reply arrives', async () => {
  const { a, calls } = harness();
  await submit(a, 'first');
  await submit(a, 'another\nturn');
  a.setOnline(false);
  calls[0].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(calls.length, 1);
});

test('a message is saved before it is sent and leaves the device only after the daemon has it', async () => {
  const { a, calls, rows, disk } = harness();
  a.setOnline(false);
  await submit(a, 'offline', ['att-one.png']);
  assert.equal(calls.length, 0);
  const [id] = rows.keys();
  assert.deepEqual(rows.get(id), { deliveryMode: 'prompt', expectedRequestId: undefined, threadId: 'thread:a', prompt: 'offline', uploadIds: ['att-one.png'] });
  a.setOnline(true);
  assert.equal(calls[0].body.client_request_id, id);
  assert.equal(rows.size, 1);
  calls[0].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(rows.size, 0);
  assert.deepEqual(a.snapshot().sent.map(item => item.id), [id]);
  a.settle([{ id: 'before', role: 'user', content: 'offline' }]);
  assert.equal(a.snapshot().sent.length, 1, 'an older identical message is not this one');
  a.settle([{ id: 'before', role: 'user', content: 'x' }, { id: 'new', role: 'user', content: 'offline' }]);
  assert.equal(a.snapshot().sent.length, 0);

  disk.full = true;
  await submit(a, 'unsaved');
  assert.equal(calls.length, 1);
  assert.match(a.snapshot().notices[0].error!, /not sent/);
});

test('a lost connection keeps the message first and retries it with the same ID after a delay', async () => {
  const { a, calls, clock } = harness();
  await submit(a, 'first');
  await submit(a, 'second\nturn');
  calls[0].fail();
  await flush();
  assert.equal(a.snapshot().held, 'unreached');
  assert.deepEqual(a.snapshot().queue.map(item => item.text), ['first', 'second\nturn']);
  clock.now = AUTO_RETRY_MS - 1;
  a.nudge();
  assert.equal(calls.length, 1);
  clock.now = AUTO_RETRY_MS;
  a.nudge();
  assert.equal(calls[1].body.prompt_id, calls[0].body.prompt_id);
  calls[1].finish({ error: { code: 'duplicate_request_id' } }, 409);
  await flush();
  assert.equal(calls[2].body.prompt, 'second\nturn');
  assert.deepEqual(a.snapshot().sent.map(item => item.text), ['first']);
  calls[2].finish({ ok: true, reply: 'done' });
  await flush();
});

test('manual retry reuses the ID, except after a conflict, and cancel deletes the saved row', async () => {
  const { a, calls, rows } = harness();
  await submit(a, 'one');
  const original = calls[0].body.prompt_id;
  calls[0].finish({}, 503);
  await flush();
  a.nudge();
  assert.equal(calls.length, 1);
  await a.retry(original);
  assert.equal(calls[1].body.prompt_id, original);
  calls[1].finish({ error: { code: 'prompt_id_conflict' } }, 409);
  await flush();
  await a.retry(original);
  assert.notEqual(calls[2].body.prompt_id, original);
  assert.deepEqual([...rows.keys()], [calls[2].body.prompt_id]);
  calls[2].finish({}, 503);
  await flush();
  await a.cancel(calls[2].body.prompt_id);
  assert.equal(rows.size, 0);
  assert.deepEqual(a.snapshot().failed, []);
  assert.equal(calls.length, 3);
});

test('a retried steer keeps the original parent and reports acknowledgement', async () => {
  const { a, calls, receipt } = harness();
  await submit(a, 'first');
  await submit(a, 'follow up');
  calls[1].fail();
  calls[0].finish({ ok: true, reply: 'done' });
  await flush();
  await a.retry(calls[1].body.requestId);
  assert.equal(calls[2].path, steer);
  assert.deepEqual(calls[2].body, calls[1].body);
  calls[2].finish({ ...receipt(2), delivered_mode: 'steered' });
  await flush();
  assert.equal(a.snapshot().notices[0].deliveredMode, 'steered');
  let updates = 0;
  a.subscribe(() => updates++);
  a.dispose();
  a.edit('retired');
  assert.equal(updates, 0);
});

test('provisional submission waits for acceptance and retains its request ID and FIFO position', async () => {
  const { a, calls, rows, clock } = harness();
  await submit(a, 'first');
  await submit(a, 'second\nturn');
  const prompt_id = calls[0].body.prompt_id;
  calls[0].finish({ replayed: true, phase: 'submitted', accepted: false, prompt_id }, 202);
  await flush();
  assert.equal(rows.size, 2);
  assert.equal(a.snapshot().failed.length, 0);
  assert.equal(calls.length, 1);
  clock.now = AUTO_RETRY_MS;
  a.nudge();
  assert.deepEqual(calls[1].body, calls[0].body);
  calls[1].finish({ replayed: true, phase: 'submitted', accepted: true, prompt_id, delivered_mode: 'started' }, 202);
  await flush();
  assert.equal(a.snapshot().sent[0].deliveredMode, 'started');
  assert.equal(calls[2].body.prompt, 'second\nturn');
  calls[2].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(rows.size, 0);
});

test('a failed route write prevents transmission until the retry saves the steer', async () => {
  const { a, calls, rows, disk, receipt } = harness();
  await submit(a, 'parent');
  await submit(a, 'first steer');
  await submit(a, 'next');
  const id = a.snapshot().queue[0].id;
  disk.full = true;
  calls[1].finish(receipt(1));
  await flush();
  assert.equal(calls.length, 2);
  assert.equal(a.snapshot().failed[0].id, id);
  assert.equal(rows.get(id)?.deliveryMode, 'prompt');
  disk.full = false;
  await a.retry(id);
  await flush();
  assert.equal(rows.get(id)?.deliveryMode, 'steer');
  assert.equal(rows.get(id)?.expectedRequestId, calls[0].body.prompt_id);
  assert.equal(calls[2].body.requestId, id);
  calls[2].finish(receipt(2));
  calls[0].finish({ ok: true, reply: 'done' });
  await flush();
});

test('a provisional steer cannot clear the failed parent pause', async () => {
  const { a, calls, clock, receipt } = harness();
  await submit(a, 'parent');
  await submit(a, 'follow up');
  calls[0].finish({ ok: true });
  await flush();
  const client_request_id = calls[1].body.requestId;
  calls[1].finish({ schema_version: 1, replayed: true, state: 'in_flight', client_request_id }, 202);
  await flush();
  assert.equal(a.snapshot().held, 'unconfirmed');
  clock.now = AUTO_RETRY_MS;
  a.nudge();
  assert.equal(calls.length, 2);
  await a.resume();
  assert.deepEqual(calls[2].body, calls[1].body);
  calls[2].finish(receipt(2));
  await flush();
});

// Runs a box whose route write can be delayed or failed on demand.
function routedBox() {
  const calls: { path: string; body: Record<string, string>; finish(data: unknown, status?: number): void }[] = [];
  const transport: DaemonFetch = (url, init) => new Promise(resolve => {
    calls.push({
      path: new URL(url).pathname, body: JSON.parse(init.body!),
      finish: (data, status = 200) => resolve({ ok: status >= 200 && status < 300, status, json: async () => data }),
    });
  });
  const route = { write: async () => {} };
  const durable = {
    async enqueue() { return randomUUID(); },
    async discard(_id: string, _pause?: { action: string }) {}, async markFailed() {}, async resumeThread() {},
    async requeue(id: string) { return { id, paused: false, ahead: [] }; },
    async setDelivery() { await route.write(); },
  };
  const clock = { now: 0 };
  const box = new ThreadOutbox('thread:a', { client: createDaemonClient(connection, transport), durable, now: () => clock.now });
  boxes.push(box);
  box.setOnline(true);
  return { box, calls, route, clock, durable };
}

test('a follow-up cannot pass a message that is still being turned into a steer', async () => {
  const { box, calls, route } = routedBox();
  let saved = () => {};
  route.write = () => new Promise<void>(resolve => { saved = resolve; });
  await submit(box, 'first');
  calls[0].finish(busy, 409);
  await flush();
  route.write = async () => {};
  await submit(box, 'second');
  assert.equal(calls.length, 1);
  saved();
  await flush();
  assert.equal(calls.length, 2);
  assert.equal(calls[1].path, steer);
  assert.equal(calls[1].body.message, 'first');
});

test('an unbound provisional steer waits for an explicit retry', async () => {
  const { box, calls, clock } = routedBox();
  await submit(box, 'first');
  calls[0].finish(busy, 409);
  await flush();
  const id = calls[1].body.requestId;
  calls[1].finish({ schema_version: 1, replayed: true, state: 'in_flight', client_request_id: id }, 202);
  await flush();
  clock.now = AUTO_RETRY_MS;
  box.nudge();
  assert.equal(calls.length, 2);
  assert.equal(box.snapshot().failed[0].id, id);
  await box.retry(id);
  assert.equal(calls[2].body.requestId, id);
});

test('a storage error on a message that was never admitted reads as not sent', async () => {
  const full = async () => { throw new Error('disk full'); };
  // Refused as busy, then the steer route cannot be saved.
  const busyRoute = routedBox();
  busyRoute.route.write = full;
  await submit(busyRoute.box, 'first');
  busyRoute.calls[0].finish(busy, 409);
  await flush();
  // A steer definitively refused, then the prompt route cannot be saved.
  const refused = routedBox();
  await submit(refused.box, 'first');
  refused.calls[0].finish(busy, 409);
  await flush();
  refused.route.write = full;
  refused.calls[1].finish(idle, 409);
  await flush();
  // A queued follow-up whose steer route cannot be saved.
  const queued = routedBox();
  queued.route.write = full;
  await submit(queued.box, 'parent');
  await submit(queued.box, 'follow up');
  await submit(queued.box, 'next');
  const { thread_id, requestId } = queued.calls[1].body;
  queued.calls[1].finish({ schema_version: 1, ok: true, target_active: true, delivery: 'active_turn',
    queued_count: 1, steer: { id: 'steer_abc', status: 'waiting', target_id: thread_id, requestId } });
  await flush();
  for (const { box } of [busyRoute, refused, queued]) {
    assert.equal(box.snapshot().failed[0].error, 'disk full Not sent.');
  }
});

test('delivering the row that holds a pause hands it to the queued follow-ups first', async () => {
  const { box, calls, durable, clock } = routedBox();
  const removed: (string | undefined)[] = [];
  durable.discard = async (_id: string, pause?: { action: string }) => { removed.push(pause?.action); };
  await submit(box, 'parent');
  await submit(box, 'follow up');
  calls[0].finish({ ok: true });
  await flush();
  assert.equal(box.snapshot().held, 'unconfirmed');
  await box.cancel(box.snapshot().failed[0].id);
  await submit(box, 'queued behind the pause');
  const { thread_id, requestId } = calls[1].body;
  calls[1].finish({ schema_version: 1, ok: true, target_active: true, delivery: 'active_turn',
    queued_count: 1, steer: { id: 'steer_abc', status: 'waiting', target_id: thread_id, requestId } });
  await flush();
  assert.deepEqual(removed, ['keep', 'keep']);
  assert.equal(box.snapshot().held, 'unconfirmed');
  clock.now = AUTO_RETRY_MS;
  box.nudge();
  assert.equal(calls.length, 2);
});

test('a pause outlives its follow-up when a failure could not be saved', async () => {
  for (const [saved, refused] of [[true, true], [false, true], [false, false]]) {
    const { box, calls, durable } = routedBox();
    let resumed = 0;
    const removed: (string | undefined)[] = [];
    durable.resumeThread = async () => { resumed++; };
    durable.discard = async (_id: string, pause?: { action: string }) => { removed.push(pause?.action); };
    if (!saved) durable.markFailed = async () => { throw new Error('disk full'); };
    await submit(box, 'parent');
    await submit(box, 'follow up');
    calls[0].finish({ ok: true });
    await flush();
    assert.equal(box.snapshot().held, 'unconfirmed');
    const { thread_id, requestId } = calls[1].body;
    if (refused) calls[1].finish({ ok: true });
    else calls[1].finish({ schema_version: 1, ok: true, target_active: true, delivery: 'active_turn',
      queued_count: 1, steer: { id: 'steer_abc', status: 'waiting', target_id: thread_id, requestId } });
    await flush();
    assert.equal(box.snapshot().steering, undefined);
    assert.equal(resumed, saved ? 1 : 0);
    assert.deepEqual(removed, refused ? [] : ['keep']);
    assert.equal(box.snapshot().failed.some(item => /Could not record this/.test(item.error)), !saved);
  }
});

test('a parent whose failure could not be saved is not resent after a restart', async t => {
  // What happens to the follow-up, and to its row once it has failed.
  for (const end of ['rejected', 'delivered', 'cancelled', 'retried']) {
    const finish: ((reply: ReturnType<typeof response>) => void)[] = [];
    const sent: string[] = [];
    let restarted = false;
    const f = fixture(t, async (_, init) => {
      const body = JSON.parse(init.body!);
      sent.push(body.message ?? body.prompt);
      return restarted ? response({ ok: true, reply: 'done' }) : new Promise(resolve => { finish.push(resolve); });
    });
    const store = await f.open();
    const { client, outbox } = await store.switchTo((await store.add(input())).uuid);
    let failures = 0;
    // Only the write of the parent's failure fails.
    const durable: DurableOutbox = { ...outbox, markFailed: async (...args) => {
      if (!failures++) throw new Error('disk full');
      return outbox.markFailed(...args);
    } };
    const box = new ThreadOutbox('thread:a', { client, durable });
    boxes.push(box);
    box.setOnline(true);
    const settled = async () => { for (let turn = 0; turn < 20; turn++) await flush(); };
    await submit(box, 'parent');
    await settled();
    await submit(box, 'follow up');
    await settled();
    assert.equal(finish.length, 2, end);
    const parent = (await outbox.list())[0].clientRequestId;
    finish[0](response({ ok: true }));
    await settled();
    const followUp = (await outbox.list())[1].clientRequestId;
    const receipt = { schema_version: 1, ok: true, target_active: true, delivery: 'active_turn', queued_count: 1,
      steer: { id: 'steer_abc', status: 'waiting', target_id: 'thread:a', requestId: followUp } };
    finish[1](end === 'delivered' ? response(receipt) : response({ schema_version: 1, error: { code: 'refused' } }, 422));
    await settled();
    if (end === 'cancelled') assert.equal(await box.cancel(followUp), true);
    if (end === 'retried') {
      await box.retry(followUp);
      await settled();
      assert.equal(finish.length, 3);
      finish[2](response(receipt));
      await settled();
    }
    const row = (await outbox.list()).find(item => item.clientRequestId === parent);
    assert.equal(row?.state, 'pending', end + ': the failure itself was never saved');
    box.dispose();

    restarted = true;
    const before = sent.length;
    const session = (await (await f.open()).active())!;
    await session.outbox.flush();
    const reopened = new ThreadOutbox('thread:a', {
      client: session.client, durable: session.outbox, rows: await session.outbox.list(),
    });
    boxes.push(reopened);
    reopened.setOnline(true);
    await settled();
    assert.equal(sent.length, before, end + ': nothing is sent on restart');
    assert.equal(reopened.snapshot().held, 'unconfirmed', end);
    assert.deepEqual(reopened.snapshot().queue.map(item => item.id), [parent], end);
    await reopened.resume();
    await settled();
    assert.deepEqual(sent.slice(before), ['parent'], end + ': only the user sends it');
  }
});

for (const mode of ['offline', 'pause', 'delayed', 'route']) test('no stale busy probe: ' + mode, async () => {
  const { box, calls, durable, clock, route } = routedBox();
  let release = () => {};
  if (mode === 'offline') box.setOnline(false);
  if (mode === 'pause' || mode === 'delayed') {
    durable.enqueue = () => new Promise<ReturnType<typeof randomUUID>>(resolve => { release = () => resolve(randomUUID()); });
  }
  await submit(box, 'later');
  if (mode === 'pause') box.setOnline(false);
  if (mode === 'delayed') clock.now += 5000;
  box.setOnline(true);
  release();
  await flush();
  if (mode === 'route') route.write = () => new Promise<void>(resolve => { release = resolve; });
  calls[0].finish(busy, 409);
  await flush();
  if (mode === 'route') {
    box.setOnline(false);
    box.setOnline(true);
    route.write = async () => {};
    release();
    await flush();
  }
  assert.equal(calls.length, 1);
  assert.equal(box.snapshot().queue.length, 1);
  await box.resume();
  await flush();
  assert.equal(calls[1].path, prompt);
  assert.equal(calls[0].body.prompt_id, calls[1].body.prompt_id);
  calls[1].finish({ ok: true, reply: 'ok' });
  await flush();
});

test('a failed revision remains recoverable alongside newer text', async () => {
  const { a, disk, rows } = harness();
  a.setOnline(false);
  disk.full = true;
  a.edit(' exact ', ['a', 'b']);
  a.submit(a.snapshot().revision);
  a.edit('newer');
  await flush();
  assert.equal(a.snapshot().draft, 'newer');
  a.edit('');
  a.copyToDraft(a.snapshot().notices[0].id);
  assert.equal(a.snapshot().draft, ' exact ');
  disk.full = false;
  a.submit(a.snapshot().revision);
  await flush();
  assert.equal(rows.size, 1);
  assert.deepEqual(a.snapshot().queue[0].uploadIds, ['a', 'b']);
});
