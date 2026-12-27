import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { resolve } from 'node:path';
import test from 'node:test';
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
