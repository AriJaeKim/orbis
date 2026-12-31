import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { resolve } from 'node:path';
import test from 'node:test';
import { ThreadOutbox } from '../src/screens/threadOutbox';
import { fixture, input, response } from '../src/storage/nodeSqlite';

const prompt = { threadId: 'shared', prompt: 'send once', uploadIds: ['att-1'] };
const conflict = (code: string, status = 409) => response({ schema_version: 1, error: { code } }, status);

test('exit mid-send persists the exact wire request and replays it after process death', async t => {
  let replay: string | undefined;
  const f = fixture(t, async (_, init) => {
    replay = init.body;
    return conflict('duplicate_request_id');
  });
  const store = await f.open();
  const host = await store.add(input());
  await f.close();
  // No finally/close handlers in the child. Exit from inside the transport,
  // after the write and before a response or acknowledgment can arrive.
  const child = spawnSync(process.execPath, ['--require', 'tsx/cjs', '-e', `
    const { nodeSQLite, input } = require('./src/storage/nodeSqlite.ts');
    const { openHostProfiles } = require('./src/storage/hostProfiles.ts');
    const secure = { getItemAsync: async k => k.startsWith('orbis.host.') ? JSON.stringify(input()) : null };
    (async () => {
      const store = await openHostProfiles({
        sqlite: nodeSQLite(process.argv[1]), secure, uuid: require('node:crypto').randomUUID,
        transport: async (_, init) => {
          require('node:fs').writeSync(1, init.body);
          process.exit(42);
        }
      });
      const session = await store.active();
      await session.outbox.enqueue(JSON.parse(process.argv[2]));
      await session.outbox.flush();
    })();
  `, f.directory, JSON.stringify(prompt)], { cwd: resolve(__dirname, '..'), encoding: 'utf8', timeout: 15000 });
  assert.equal(child.status, 42, child.stderr);
  const sent = JSON.parse(child.stdout);
  assert.ok(sent.client_request_id);
  assert.equal(sent.prompt_id, sent.client_request_id);
  assert.deepEqual(sent.attachments, [{ upload_id: 'att-1' }]);
  const session = await (await f.open()).switchTo(host.uuid);
  assert.equal((await session.outbox.list())[0].clientRequestId, sent.client_request_id);
  await session.outbox.flush();
  assert.equal(replay, child.stdout);
  assert.deepEqual(await session.outbox.list(), []);
});

test('only HTTP 409 duplicate_request_id acknowledges, prompt_id_conflict persists as failed', async t => {
  const replies = [conflict('duplicate_request_id', 503), conflict('thread_prompt_already_running'),
    conflict('duplicate_request_id'), conflict('prompt_id_conflict')];
  const ids: string[] = [];
  const f = fixture(t, async (_, init) => {
    ids.push(JSON.parse(init.body!).client_request_id);
    return replies.shift()!;
  });
  const store = await f.open();
  const host = await store.add(input());
  const { outbox } = await store.switchTo(host.uuid);
  const first = await outbox.enqueue(prompt);
  const second = await outbox.enqueue(prompt);
  await assert.rejects(outbox.flush());
  await assert.rejects(outbox.flush());
  await Promise.all([outbox.flush(), outbox.flush()]);
  assert.deepEqual(ids, [first, first, first, second]);
  const restored = (await (await f.open()).active())!.outbox;
  await restored.flush();
  assert.equal(ids.length, 4);
  const rows = await restored.list();
  assert.equal(rows.length, 1);
  assert.equal(rows[0].error, 'prompt_id_conflict');
  assert.equal(rows[0].state, 'failed');
  await restored.discard(second);
  assert.deepEqual(await restored.list(), []);
});

test('URL change holds sends across restart and reversion until explicitly confirmed for this host', async t => {
  const calls: string[] = [];
  const f = fixture(t, async (url, init) => {
    calls.push(new URL(url).origin + ' ' + init.headers.Authorization + ' ' + JSON.parse(init.body!).client_request_id);
    return response({ ok: true, reply: 'done' });
  });
  const store = await f.open();
  const a = await store.add(input());
  const b = await store.add(input(2));
  const old = await store.switchTo(a.uuid);
  const id = await old.outbox.enqueue(prompt);
  await store.edit(a.uuid, input(3));
  await assert.rejects(old.outbox.flush());
  const other = await store.switchTo(b.uuid);
  await other.outbox.flush();
  await store.edit(a.uuid, input());
  await store.edit(a.uuid, input(3));
  const session = await (await f.open()).switchTo(a.uuid);
  await session.outbox.flush();
  assert.equal((await session.outbox.list())[0].state, 'held');
  await assert.rejects(session.outbox.confirmHeld(input().url));
  assert.deepEqual(calls, []);
  await session.outbox.confirmHeld(input(3).url);
  await session.outbox.flush();
  assert.deepEqual(calls, [input(3).url + ' Bearer ' + input(3).token + ' ' + id]);
});

test('a late response after profile switch cannot dequeue another host or continue draining', async t => {
  let finish!: () => void;
  let started!: () => void;
  const sending = new Promise<void>(resolve => { started = resolve; });
  let calls = 0;
  const f = fixture(t, async () => {
    calls++;
    started();
    await new Promise<void>(resolve => { finish = resolve; });
    return response({ ok: true, reply: 'done' });
  });
  const store = await f.open();
  const a = await store.add(input());
  const b = await store.add(input(2));
  const first = await store.switchTo(a.uuid);
  await first.outbox.enqueue(prompt);
  await first.outbox.enqueue(prompt);
  const result = assert.rejects(first.outbox.flush());
  await sending;
  const other = await store.switchTo(b.uuid);
  await other.outbox.enqueue(prompt);
  finish();
  await result;
  assert.equal(calls, 1);
  assert.equal((await other.outbox.list()).length, 1);
  assert.equal((await (await store.switchTo(a.uuid)).outbox.list()).length, 2);
});

test('journal and durable turn receipts without replies settle only the matching request', async t => {
  const replies = [
    { phase: 'submitted', ok: true, accepted: true }, { phase: 'confirmed' }, { phase: 'running' },
    { phase: 'accepted', ok: true, accepted: true },
    { phase: 'completed', ok: true, accepted: true },
    { phase: 'failed' }, { phase: 'interrupted', ok: true, accepted: true },
    { phase: 'cancelled', ok: false, accepted: true }, { phase: 'running', ok: false, accepted: true },
  ];
  let sends = 0;
  const f = fixture(t, async (_, init) => {
    const { prompt_id, thread_id } = JSON.parse(init.body!);
    const receipt = replies[sends++];
    return response({ schema_version: 1, prompt_id, replayed: true,
      ...(receipt.accepted ? { thread_id } : {}), ...receipt }, receipt.phase === 'confirmed' ? 200 : 202);
  });
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  const ids = [];
  for (const _ of replies) ids.push(await outbox.enqueue(prompt));
  await outbox.flush();
  const restored = (await (await f.open()).active())!.outbox;
  await restored.flush();
  assert.equal(sends, replies.length);
  const rows = await restored.list();
  assert.deepEqual(rows.map(row => row.clientRequestId), ids.slice(5));
  assert.ok(rows.every(row => row.state === 'failed'));
  assert.deepEqual(rows.map(row => row.error),
    ['prompt_failed', 'prompt_interrupted', 'prompt_cancelled', 'prompt_failed']);
});

test('ambiguous or mismatched replays cannot acknowledge the pending prompt', async t => {
  const replies = [
    { phase: 'outcome_unknown', prompt_id: undefined }, { phase: 'outcome_unknown', prompt_id: 'another' },
    { phase: 'outcome_unknown', thread_id: 'another' }, { phase: 'outcome_unknown', schema_version: 2 },
    { phase: 'completed', prompt_id: 'another' },
    { phase: 'running', thread_id: 'another' }, { phase: 'accepted', schema_version: 2 },
  ];
  const f = fixture(t, async (_, init) => response({
    schema_version: 1, replayed: true, prompt_id: JSON.parse(init.body!).prompt_id, ...replies.shift(),
  }, 202));
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  const id = await outbox.enqueue(prompt);
  for (const _ of replies.slice()) {
    await assert.rejects(outbox.flush());
    const [row] = await outbox.list();
    assert.equal(row.clientRequestId, id);
    assert.equal(row.state, 'pending');
  }
});

test('permanent rejections are retained without blocking later sends', async t => {
  const replies = [response({}, 400), response({}, 404), response({}, 413),
    conflict('client_request_id_conflict'), conflict('prompt_id_already_used'), conflict('prompt_id_conflict'),
    response({ ok: true, accepted: true, replayed: true, phase: 'running' }, 202)];
  const f = fixture(t, async () => replies.shift()!);
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  for (const _ of replies) await outbox.enqueue(prompt);
  await outbox.flush();
  assert.equal(replies.length, 0);
  const rows = await outbox.list();
  assert.ok(rows.every(row => row.state === 'failed'));
  assert.deepEqual(rows.map(row => row.error), ['http_400', 'http_404', 'http_413',
    'client_request_id_conflict', 'prompt_id_already_used', 'prompt_id_conflict']);
});

test('a busy thread preserves FIFO while unrelated threads continue draining', async t => {
  const sent: string[] = [];
  const f = fixture(t, async (_, init) => {
    sent.push(JSON.parse(init.body!).client_request_id);
    return sent.length === 1 ? conflict('thread_prompt_already_running') : response({ ok: true, reply: 'done' });
  });
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  const first = await outbox.enqueue(prompt);
  const next = await outbox.enqueue(prompt);
  const other = await outbox.enqueue({ ...prompt, threadId: 'independent' });
  await assert.rejects(outbox.flush());
  assert.deepEqual(sent, [first, other]);
  assert.deepEqual((await outbox.list()).map(row => row.clientRequestId), [first, next]);
  await outbox.flush();
  assert.deepEqual(sent, [first, other, first, next]);
  assert.deepEqual(await outbox.list(), []);
});

test('a 5xx followed by a matching outcome_unknown fails once and releases the next prompt', async t => {
  const sent: string[] = [];
  const f = fixture(t, async (_, init) => {
    const { prompt_id } = JSON.parse(init.body!);
    sent.push(prompt_id);
    if (sent.length === 1) return response({}, 503);
    if (sent.length === 2) return response({
      schema_version: 1, prompt_id, phase: 'outcome_unknown', replayed: true,
    }, 202);
    return response({ ok: true, reply: 'done' });
  });
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  const first = await outbox.enqueue(prompt);
  const next = await outbox.enqueue({ ...prompt, prompt: 'next' });
  await assert.rejects(outbox.flush());
  assert.deepEqual(sent, [first]);
  await outbox.flush();
  const restored = (await (await f.open()).active())!.outbox;
  await restored.flush();
  assert.deepEqual(sent, [first, first, next]);
  const rows = await restored.list();
  assert.equal(rows.length, 1);
  assert.equal(rows[0].clientRequestId, first);
  assert.equal(rows[0].state, 'failed');
  assert.equal(rows[0].error, 'prompt_outcome_unknown');
});

test('permanent policy errors and non-2xx replays fail without retrying', async t => {
  const replies = [response({}, 403), response({}, 422), conflict('prompt_interrupted'),
    conflict('claude_ml_context_excluded'), conflict('read_only_unavailable'),
    response({ phase: 'confirmed', replayed: true }, 409),
    response({ schema_version: 1, replayed: true }, 503)];
  const f = fixture(t, async () => replies.shift()!);
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  for (const _ of replies) await outbox.enqueue(prompt);
  await outbox.flush();
  await outbox.flush();
  assert.equal(replies.length, 0);
  const rows = await outbox.list();
  assert.ok(rows.every(row => row.state === 'failed'));
  assert.deepEqual(rows.map(row => row.error), ['http_403', 'http_422', 'prompt_interrupted',
    'claude_ml_context_excluded', 'read_only_unavailable', 'http_409', 'http_503']);
});

test('fresh transient responses and mismatched error replays keep the original request pending', async t => {
  const replies = [response({}, 401), response({}, 429), conflict('thread_prompt_already_running'),
    response({ replayed: false }, 500), response({ replayed: true, prompt_id: 'different' }, 409),
    response({ replayed: true, thread_id: 'different' }, 403), response({ replayed: true, schema_version: 2 }, 503)];
  const f = fixture(t, async () => replies.shift()!);
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  const id = await outbox.enqueue(prompt);
  for (const _ of replies.slice()) {
    await assert.rejects(outbox.flush());
    const [row] = await outbox.list();
    assert.equal(row.state, 'pending');
    assert.equal(row.clientRequestId, id);
  }
  assert.equal(replies.length, 0);
});

test('provisional receipts survive a restart and use the same identity until confirmed', async t => {
  const requests: string[] = [];
  const f = fixture(t, async (_, init) => {
    const { prompt_id } = JSON.parse(init.body!);
    requests.push(prompt_id);
    if (requests.length === 1) return response({ replayed: true, client_request_id: prompt_id, state: 'in_flight' }, 202);
    return response({ replayed: true, prompt_id, phase: requests.length === 2 ? 'submitted' : 'confirmed' }, 202);
  });
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  const id = await outbox.enqueue(prompt);
  await assert.rejects(outbox.flush(), /confirmation/);
  assert.equal((await outbox.list())[0].state, 'pending');
  const restored = (await (await f.open()).active())!.outbox;
  await assert.rejects(restored.flush(), /confirmation/);
  await restored.flush();
  assert.deepEqual(requests, [id, id, id]);
  assert.deepEqual(await restored.list(), []);
});

test('SQLite preserves a paused thread and a steer target through failure, restart and retry', async t => {
  const sent: string[] = [];
  const f = fixture(t, async (url, init) => {
    const body = JSON.parse(init.body!);
    sent.push(body.thread_id);
    if (body.thread_id === 'other') return response({ ok: true, reply: 'done' });
    assert.ok(url.endsWith('/steer'));
    assert.equal(body.expectedRequestId, 'parent');
    assert.equal(body.requestId, id);
    return response({ schema_version: 1, ok: true, target_active: true, delivery: 'active_turn',
      delivered_mode: 'steered', queued_count: 1,
      steer: { target_id: 'shared', requestId: id, status: 'waiting', id: 'steer_abc' } });
  });
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  const id = await outbox.enqueue({ threadId: 'shared', prompt: 'follow up' });
  await outbox.setDelivery(id, 'steer', 'parent');
  await outbox.markFailed(id, 'unconfirmed', true);
  await outbox.enqueue(prompt);
  await outbox.enqueue({ ...prompt, threadId: 'other' });
  const restored = (await (await f.open()).active())!.outbox;
  await restored.flush();
  assert.deepEqual(sent, ['other']);
  const [failed, queued] = await restored.list();
  assert.equal(failed.unconfirmed, true);
  assert.equal(failed.expectedRequestId, 'parent');
  await restored.discard(queued.clientRequestId);
  await restored.requeue(id);
  await restored.flush();
  assert.deepEqual(sent, ['other', 'shared']);
  assert.deepEqual(await restored.list(), []);
});

test('cancelling the final follow-up releases the failed parent across restart', async t => {
  const f = fixture(t, async () => response({ ok: true, reply: 'done' }));
  const store = await f.open();
  const { client, outbox } = await store.switchTo((await store.add(input())).uuid);
  const parent = await outbox.enqueue(prompt);
  await outbox.markFailed(parent, 'unconfirmed', true);
  const first = await outbox.enqueue(prompt);
  const last = await outbox.enqueue(prompt);
  const box = new ThreadOutbox(prompt.threadId, { client, durable: outbox, rows: await outbox.list() });
  t.after(() => box.dispose());
  assert.equal(await box.cancel(first), true);
  assert.equal((await outbox.list())[0].unconfirmed, true);
  assert.equal(await box.cancel(last), true);
  const restored = (await (await f.open()).active())!.outbox;
  const rows = await restored.list();
  assert.equal(rows.length, 1);
  assert.equal(rows[0].state, 'failed');
  assert.equal(rows[0].unconfirmed, undefined);
  await restored.enqueue(prompt);
  await restored.flush();
  assert.deepEqual(await restored.list(), rows);
});

test('cancelling the failed parent keeps follow-ups paused across restart until resume', async t => {
  let sends = 0;
  const f = fixture(t, async () => {
    sends++;
    return response({ ok: true, reply: 'done' });
  });
  const store = await f.open();
  const { client, outbox } = await store.switchTo((await store.add(input())).uuid);
  const parent = await outbox.enqueue(prompt);
  await outbox.markFailed(parent, 'unconfirmed', true);
  const first = await outbox.enqueue(prompt);
  const last = await outbox.enqueue(prompt);
  const box = new ThreadOutbox(prompt.threadId, { client, durable: outbox, rows: await outbox.list() });
  assert.equal(await box.cancel(parent), true);
  box.dispose();
  const restored = (await (await f.open()).active())!;
  await restored.outbox.flush();
  assert.equal(sends, 0);
  const rows = await restored.outbox.list();
  assert.deepEqual(rows.map(row => row.clientRequestId), [first, last]);
  const reopened = new ThreadOutbox(prompt.threadId, { client: restored.client, durable: restored.outbox, rows });
  t.after(() => reopened.dispose());
  assert.equal(reopened.snapshot().held, 'unconfirmed');
  assert.equal(await reopened.cancel(first), true);
  await restored.outbox.flush();
  assert.equal(sends, 0);
  await reopened.resume();
  assert.ok((await restored.outbox.list()).every(row => !row.unconfirmed));
  assert.equal(sends, 1);
});

test('retrying a failed final discard clears the hold when the queue empties', async t => {
  const f = fixture(t, async () => response({ ok: true, reply: 'done' }));
  const store = await f.open();
  const { client, outbox } = await store.switchTo((await store.add(input())).uuid);
  const parent = await outbox.enqueue(prompt);
  await outbox.markFailed(parent, 'unconfirmed', true);
  const last = await outbox.enqueue(prompt);
  let fail = true;
  const durable = { ...outbox, async discard(...args: Parameters<typeof outbox.discard>) {
    if (fail) throw new Error('disk full');
    await outbox.discard(...args);
  } };
  const box = new ThreadOutbox(prompt.threadId, { client, durable, rows: await outbox.list() });
  t.after(() => box.dispose());
  assert.equal(await box.cancel(last), false);
  assert.equal(box.snapshot().held, 'unconfirmed');
  fail = false;
  assert.equal(await box.cancel(last), true);
  assert.equal(box.snapshot().held, undefined);
  assert.equal((await outbox.list())[0].unconfirmed, undefined);
});

test('an unbound steer is not replayed into a later turn after restart until retried', async t => {
  const sent: string[] = [];
  const f = fixture(t, async url => {
    sent.push(url);
    return response({ schema_version: 1, ok: true, target_active: true, delivery: 'active_turn',
      delivered_mode: 'steered', queued_count: 1 });
  });
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  const steer = await outbox.enqueue(prompt);
  await outbox.setDelivery(steer, 'steer');
  const followUp = await outbox.enqueue(prompt);
  const restored = (await (await f.open()).active())!;
  const box = new ThreadOutbox(prompt.threadId, {
    client: restored.client, durable: restored.outbox, rows: await restored.outbox.list(),
  });
  t.after(() => box.dispose());
  box.setOnline(true);
  await restored.outbox.flush();
  assert.deepEqual(sent, []);
  assert.deepEqual(box.snapshot().failed.map(item => item.id), [steer]);
  assert.deepEqual(box.snapshot().queue.map(item => item.id), [followUp]);
  assert.equal(box.snapshot().held, 'unconfirmed');
  const [row] = await restored.outbox.list();
  assert.equal(row.state, 'failed');
  assert.equal(row.unconfirmed, true);
});

test('flush never replays an unbound steer', async t => {
  let sends = 0;
  const f = fixture(t, async () => { sends++; return response({ ok: true, reply: 'done' }); });
  const store = await f.open();
  const { outbox } = await store.switchTo((await store.add(input())).uuid);
  await outbox.setDelivery(await outbox.enqueue(prompt), 'steer');
  await outbox.flush();
  assert.equal(sends, 0);
  assert.equal((await outbox.list())[0].state, 'failed');
});

test('a delivered final follow-up clears the durable pause its failed parent set', async t => {
  let fail!: () => void;
  let accept!: () => void;
  const parentGate = new Promise<void>(done => { fail = done; });
  const steerGate = new Promise<void>(done => { accept = done; });
  const f = fixture(t, async (url, init) => {
    if (url.endsWith('/steer')) {
      await steerGate;
      return response({ schema_version: 1, ok: true, target_active: true, delivery: 'active_turn',
        delivered_mode: 'steered', queued_count: 1,
        steer: { target_id: prompt.threadId, requestId: JSON.parse(init.body!).requestId, status: 'waiting', id: 'steer_abc' } });
    }
    await parentGate;
    return conflict('boom', 500);
  });
  const store = await f.open();
  const { client, outbox } = await store.switchTo((await store.add(input())).uuid);
  const box = new ThreadOutbox(prompt.threadId, { client, durable: outbox });
  t.after(() => box.dispose());
  box.setOnline(true);
  const until = async (done: () => boolean | Promise<boolean>) => {
    for (let i = 0; i < 500 && !await done(); i++) await new Promise(next => setTimeout(next, 5));
    assert.ok(await done());
  };
  box.edit('parent');
  box.submit(box.snapshot().revision);
  await until(() => !!box.snapshot().prompt);
  box.edit('follow up');
  box.submit(box.snapshot().revision);
  await until(() => !!box.snapshot().steering);
  fail();
  await until(() => box.snapshot().held === 'unconfirmed');
  accept();
  await until(async () => !box.snapshot().steering
    && (await outbox.list()).every(row => !row.unconfirmed));
  assert.equal(box.snapshot().held, undefined);
  const rows = await (await (await f.open()).active())!.outbox.list();
  assert.deepEqual(rows.map(row => [row.state, row.unconfirmed]), [['failed', undefined]]);
});

const drained = async (box: ThreadOutbox) => {
  while (box.snapshot().prompt || (!box.snapshot().held && box.snapshot().queue.length)) {
    await new Promise(resolve => setImmediate(resolve));
  }
};

test('retrying an ID conflict replaces the row in place, so a restart keeps follow-ups behind it', async t => {
  const sent: string[] = [];
  let broken = true;
  const f = fixture(t, async (_, init) => {
    sent.push(JSON.parse(init.body!).prompt_id);
    return broken ? conflict('boom', 500) : response({ ok: true, reply: 'done' });
  });
  const store = await f.open();
  const { client, outbox } = await store.switchTo((await store.add(input())).uuid);
  const parent = await outbox.enqueue(prompt);
  await outbox.markFailed(parent, 'prompt_id_conflict', true);
  const first = await outbox.enqueue(prompt);
  const last = await outbox.enqueue(prompt);
  const box = new ThreadOutbox(prompt.threadId, { client, durable: outbox, rows: await outbox.list() });
  t.after(() => box.dispose());
  await box.retry(parent);
  await drained(box);
  const restored = (await (await f.open()).active())!.outbox;
  const [fresh, ...rest] = (await restored.list()).map(row => row.clientRequestId);
  assert.notEqual(fresh, parent);
  assert.deepEqual(sent, [fresh]);
  assert.deepEqual(rest, [first, last]);
  await restored.flush();
  assert.deepEqual(sent, [fresh]);
  broken = false;
  await restored.requeue(fresh);
  await restored.flush();
  assert.deepEqual(sent, [fresh, fresh, first, last]);
});

test('retrying an unrelated failure leaves another failure\'s pause in memory and on disk', async t => {
  const sent: string[] = [];
  const f = fixture(t, async (_, init) => {
    sent.push(JSON.parse(init.body!).prompt_id);
    return response({ ok: true, reply: 'done' });
  });
  const store = await f.open();
  const { client, outbox } = await store.switchTo((await store.add(input())).uuid);
  const unrelated = await outbox.enqueue(prompt);
  await outbox.markFailed(unrelated, 'prompt_failed');
  const owner = await outbox.enqueue(prompt);
  await outbox.markFailed(owner, 'unconfirmed', true);
  const followUp = await outbox.enqueue(prompt);
  const box = new ThreadOutbox(prompt.threadId, { client, durable: outbox, rows: await outbox.list() });
  t.after(() => box.dispose());
  box.setOnline(true);
  await box.retry(unrelated);
  assert.equal(box.snapshot().held, 'unconfirmed');
  assert.deepEqual(box.snapshot().queue.map(item => item.id), [unrelated, followUp]);
  await outbox.flush();
  assert.deepEqual(sent, []);
  assert.deepEqual((await outbox.list()).map(row => row.unconfirmed), [undefined, true, undefined]);
  // Retrying the owner releases the last pause and takes its own place in line.
  await box.retry(owner);
  await drained(box);
  assert.deepEqual(sent, [unrelated, owner, followUp]);
  assert.deepEqual(await outbox.list(), []);
});

test('cancelling a follow-up leaves the pause with the row that owns it', async t => {
  const f = fixture(t, async () => response({ ok: true, reply: 'done' }));
  const store = await f.open();
  const { client, outbox } = await store.switchTo((await store.add(input())).uuid);
  const parent = await outbox.enqueue(prompt);
  await outbox.markFailed(parent, 'unconfirmed', true);
  const first = await outbox.enqueue(prompt);
  const last = await outbox.enqueue(prompt);
  const box = new ThreadOutbox(prompt.threadId, { client, durable: outbox, rows: await outbox.list() });
  t.after(() => box.dispose());
  assert.equal(await box.cancel(first), true);
  const rows = await outbox.list();
  assert.deepEqual(rows.map(row => [row.clientRequestId, row.unconfirmed]), [[parent, true], [last, undefined]]);
  assert.equal((await outbox.requeue(parent)).paused, false);
});

// A parent fails with its steer still in flight. `breakWrites` picks the writes the disk refuses.
async function failedParentWithSteer(t: import('node:test').TestContext, steerReply: () => ReturnType<typeof response>,
  breakWrites: { discard?: string; setDelivery?: boolean }) {
  let failParent!: () => void;
  let finishSteer!: () => void;
  const parentGate = new Promise<void>(done => { failParent = done; });
  const steerGate = new Promise<void>(done => { finishSteer = done; });
  const sent: string[] = [];
  const f = fixture(t, async (url, init) => {
    const body = JSON.parse(init.body!);
    sent.push(body.requestId ?? body.client_request_id);
    if (url.endsWith('/steer')) {
      await steerGate;
      return steerReply();
    }
    await parentGate;
    return conflict('boom', 500);
  });
  const store = await f.open();
  const { client, outbox } = await store.switchTo((await store.add(input())).uuid);
  const durable: typeof outbox = {
    ...outbox,
    async discard(id, pause) {
      if (breakWrites.discard && pause?.action === 'keep' && id === sent[1]) throw new Error(breakWrites.discard);
      await outbox.discard(id, pause);
    },
    async setDelivery(id, mode, expected) {
      if (breakWrites.setDelivery && mode === 'prompt') throw new Error('disk full');
      await outbox.setDelivery(id, mode, expected);
    },
  };
  const box = new ThreadOutbox(prompt.threadId, { client, durable });
  t.after(() => box.dispose());
  box.setOnline(true);
  const until = async (done: () => boolean | Promise<boolean>) => {
    for (let i = 0; i < 500 && !await done(); i++) await new Promise(next => setTimeout(next, 5));
    assert.ok(await done());
  };
  const submit = (text: string) => { box.edit(text); box.submit(box.snapshot().revision); };
  submit('parent');
  await until(() => !!box.snapshot().prompt);
  submit('follow up');
  await until(() => sent.length === 2);
  failParent();
  await until(() => box.snapshot().failed.length === 1);
  await until(async () => (await outbox.list()).some(row => row.unconfirmed));
  return { f, box, outbox, sent, finishSteer, until, submit };
}

test('a failed pause handover keeps the delivered steer, so a restart stays paused', async t => {
  const { f, box, outbox, sent, finishSteer, until, submit } = await failedParentWithSteer(t,
    () => response({ schema_version: 1, ok: true, target_active: true, delivery: 'active_turn',
      delivered_mode: 'steered', queued_count: 1,
      steer: { target_id: prompt.threadId, requestId: sent[1], status: 'waiting', id: 'steer_abc' } }),
    { discard: 'disk full' });
  assert.equal(await box.cancel(box.snapshot().failed[0].id), true);
  submit('queued behind the pause');
  await until(async () => (await outbox.list()).length === 2);
  finishSteer();
  await until(() => !box.snapshot().steering && box.snapshot().notices.length === 1);
  const rows = await outbox.list();
  assert.deepEqual(rows.map(row => [row.prompt, !!row.unconfirmed]),
    [['follow up', true], ['queued behind the pause', false]]);
  const restored = (await (await f.open()).active())!;
  const next = new ThreadOutbox(prompt.threadId, {
    client: restored.client, durable: restored.outbox, rows: await restored.outbox.list(),
  });
  t.after(() => next.dispose());
  next.setOnline(true);
  await restored.outbox.flush();
  assert.equal(next.snapshot().held, 'unconfirmed');
  assert.equal(sent.length, 2, 'nothing is sent without Resume');
});

test('a refused steer whose route cannot be saved releases the pause, so Retry sends', async t => {
  const { box, outbox, sent, finishSteer, until } = await failedParentWithSteer(t,
    () => conflict('thread_idle'), { setDelivery: true });
  finishSteer();
  await until(() => !box.snapshot().steering && box.snapshot().failed.length === 2);
  await until(async () => (await outbox.list()).every(row => row.state === 'failed' && !row.unconfirmed));
  await box.retry(sent[1]);
  await until(() => sent.length === 3);
  assert.equal(sent[2], sent[1]);
});

test('failed draft transfer rolls back the insert and preserves both revisions on restart', async t => {
  const f = fixture(t, async () => assert.fail('drafts must not send'));
  const storage = await f.open();
  const host = await storage.add(input());
  const { outbox } = (await storage.active())!;
  const draft = { id: outbox.drafts.id(), threadId: 'shared', text: ' exact ', uploadIds: ['one', 'two'] };
  await outbox.drafts.save(draft);
  const db = await f.sqlite.openDatabaseAsync('orbis.host.' + host.uuid + '.db');
  await db.execAsync("CREATE TRIGGER full BEFORE DELETE ON drafts BEGIN SELECT RAISE(ABORT, 'disk full'); END");
  await assert.rejects(outbox.enqueue(prompt, draft.id), /disk full/);
  await db.execAsync('DROP TRIGGER full');
  await db.closeAsync();
  const newer = { id: outbox.drafts.id(), threadId: 'shared', text: 'later' };
  await outbox.drafts.save(newer);
  const reopened = (await (await f.open()).active())!.outbox;
  assert.deepEqual(await reopened.list(), []);
  assert.deepEqual(await reopened.drafts.list(), [newer, draft]);
  const id = await reopened.enqueue({ ...prompt, prompt: draft.text, uploadIds: draft.uploadIds }, draft.id);
  assert.deepEqual(await reopened.drafts.list(), [newer]);
  assert.deepEqual((await reopened.list()).map(row => row.clientRequestId), [id]);
});
