import assert from 'node:assert/strict';
import test from 'node:test';
import { createDaemonClient, type DaemonFetch } from '../src/api/daemonClient';
import { canSteer, ThreadOutbox } from '../src/screens/threadOutbox';

const connection = { serverUrl: 'https://orbis.synthetic.ts.net', token: 'a'.repeat(32), allowPrivateHttp: false };
const flush = () => new Promise<void>(resolve => setImmediate(resolve));
const prompt = '/v1/prompt';
const steer = prompt + '/steer';
const idle = { schema_version: 1, error: { code: 'thread_idle' } };
const mismatch = { schema_version: 1, error: { code: 'steer_turn_mismatch' } };
const busy = { schema_version: 1, error: { code: 'thread_prompt_already_running' } };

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
      finish: (data, status = 200) => resolve({ ok: status === 200, status, json: async () => data }),
      fail: () => reject(new Error('offline')),
    });
  });
  const client = createDaemonClient(connection, transport, timeoutMs);
  const a = new ThreadOutbox(client, 'thread:a');
  const b = new ThreadOutbox(client, 'thread:b');
  function receipt(index: number) {
    const { thread_id, requestId } = calls[index].body;
    return {
      schema_version: 1, ok: true, target_active: true, delivery: 'active_turn', queued_count: 1,
      steer: { id: 'steer_abc', status: 'waiting', target_id: thread_id, requestId },
    };
  }
  return { a, b, calls, receipt };
}

function submit(box: ThreadOutbox, text: string, uploads?: string[]) {
  box.edit(text);
  const revision = box.snapshot().revision;
  box.submit(revision, 'before', uploads);
  return revision;
}

test('switching threads isolates in-flight requests, identical edits, stale taps and replies', async () => {
  const { a, b, calls } = harness();
  const revision = submit(a, 'same');
  a.submit(revision);
  a.edit('same');
  a.submit(revision);
  assert.equal(calls.length, 1);
  submit(b, 'other');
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
  const { a, calls, receipt } = harness();
  submit(a, 'first');
  submit(a, 'second');
  submit(a, 'third');
  assert.deepEqual(calls.map(call => call.path), [prompt, steer]);
  const requestId = a.snapshot().steering?.id;
  assert.ok(requestId);
  const expectedRequestId = calls[0].body.client_request_id;
  assert.ok(expectedRequestId);
  assert.equal(expectedRequestId, calls[0].body.prompt_id);
  assert.notEqual(expectedRequestId, requestId);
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
  submit(a, 'first');
  submit(a, 'x'.repeat(161));
  submit(a, 'attachment', ids);
  ids.pop();
  submit(a, 'last');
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
    submit(a, 'first');
    submit(a, 'second');
    submit(a, 'third');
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
    submit(a, 'first');
    submit(a, 'unknown');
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
    a.resume();
    assert.equal(calls.length, 2);
    assert.equal(a.snapshot().draft, 'new draft');
    assert.match(a.snapshot().notices[0].error!, /unconfirmed/);
  }
});

test('a timeout ignores even a late idle result', async () => {
  const { a, calls } = harness(5);
  submit(a, 'first');
  submit(a, 'timeout');
  calls[0].finish({ ok: true, reply: 'ok' });
  await new Promise(resolve => setTimeout(resolve, 20));
  calls[1].finish(idle, 409);
  await flush();
  assert.equal(calls.length, 2);
  assert.match(a.snapshot().notices[0].error!, /too long/);
});

test('failed prompts never replay and only untouched queued work can resume', async () => {
  const { a, calls } = harness();
  submit(a, 'unknown');
  submit(a, 'later\nturn');
  a.edit('keep');
  calls[0].fail();
  await flush();
  assert.equal(calls.length, 1);
  assert.equal(a.snapshot().held, 'unconfirmed');
  const failedId = a.snapshot().notices[0].id;
  a.copyToDraft(failedId);
  assert.equal(a.snapshot().draft, 'keep');
  a.edit('');
  a.copyToDraft(failedId);
  assert.equal(a.snapshot().draft, 'unknown');
  assert.equal(calls.length, 1);
  a.resume();
  assert.equal(calls[1].body.prompt, 'later\nturn');
  calls[1].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(calls.length, 2);
});

test('a busy external turn can receive a steer without a busy-idle replay loop', async () => {
  const { a, calls } = harness();
  submit(a, 'short');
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
    submit(a, 'parent');
    submit(a, 'correction');
    const parentId = calls[0].body.client_request_id;
    const childId = calls[1].body.requestId;
    const refuseParent = () => calls[0].finish(busy, 409);
    const refuseSteer = () => calls[1].finish(mismatch, 409);
    (busyFirst ? refuseParent : refuseSteer)();
    await flush();
    submit(a, 'later');
    (busyFirst ? refuseSteer : refuseParent)();
    await flush();
    assert.equal(calls.length, 2);
    assert.equal(a.snapshot().held, 'busy');
    assert.deepEqual(a.snapshot().queue.map(item => item.text), ['parent', 'correction', 'later']);
    assert.deepEqual(a.snapshot().notices, []);
    a.resume();
    calls[2].finish(busy, 409);
    await flush();
    assert.equal(calls.length, 3);
    a.resume();
    calls[3].finish({ ok: true, reply: 'parent' });
    await flush();
    calls[4].finish(busy, 409);
    await flush();
    assert.equal(calls.length, 5);
    assert.equal(a.snapshot().held, 'busy');
    a.resume();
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
  submit(a, 'first');
  submit(a, 'second');
  calls[0].finish({ ok: true, reply: 'done' });
  await flush();
  submit(a, 'late');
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

test('a late mismatch after losing the parent response waits for manual continuation', async () => {
  const { a, calls } = harness();
  submit(a, 'parent');
  submit(a, 'correction');
  calls[0].fail();
  await flush();
  calls[1].finish(mismatch, 409);
  await flush();
  assert.equal(calls.length, 2);
  assert.equal(a.snapshot().held, 'unconfirmed');
  assert.deepEqual(a.snapshot().notices.map(item => item.text), ['parent']);
  a.resume();
  assert.equal(calls[2].body.prompt, 'correction');
  calls[2].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(calls.length, 3);
});

test('busy first submission and idle steer stay in order when both were refused', async () => {
  const { a, calls } = harness();
  submit(a, 'first');
  submit(a, 'second');
  calls[0].finish(busy, 409);
  await flush();
  calls[1].finish(idle, 409);
  await flush();
  assert.deepEqual(a.snapshot().queue.map(entry => entry.text), ['first', 'second']);
  assert.equal(calls.length, 2);
  a.resume();
  a.resume();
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
  submit(a, 'first');
  submit(a, 'uncertain');
  submit(a, 'still queued');
  calls[1].fail();
  await flush();
  submit(b, 'different');
  assert.equal(calls[2].body.thread_id, 'thread:b');
  calls[2].finish({ ok: true, reply: 'reply to b' });
  calls[0].finish({ ok: true, reply: 'reply to a' });
  await flush();
  assert.equal(calls.length, 3);
  assert.equal(a.snapshot().held, 'unconfirmed');
  assert.equal(b.snapshot().notices.length, 0);
  a.resume();
  assert.equal(calls[3].body.thread_id, 'thread:a');
  assert.equal(calls[3].body.prompt, 'still queued');
  calls[3].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(calls.length, 4);
});

test('disconnect stops queued writes even when an old reply arrives', async () => {
  const { a, calls } = harness();
  submit(a, 'first');
  submit(a, 'another\nturn');
  a.setEnabled(false);
  calls[0].finish({ ok: true, reply: 'done' });
  await flush();
  assert.equal(calls.length, 1);
});
