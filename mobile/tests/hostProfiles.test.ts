import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { fixture, input, response } from '../src/storage/nodeSqlite';

const legacy = 'orbis.connection.v2';
const key = (id: string) => 'orbis.host.' + id;
const offline = async (): Promise<never> => { throw new Error('offline'); };

test('three hosts isolate tokens, SQL rows, selection and client lifetimes across restart', async t => {
  const calls: string[] = [];
  const f = fixture(t, async (url, init) => {
    const origin = new URL(url).origin;
    const target = [input(), input(2), input(3)].find(host => host.url === origin)!;
    assert.equal(init.headers.Authorization, 'Bearer ' + target.token);
    calls.push(origin);
    return response({ schema_version: 1, status: {} });
  });
  const profiles = await f.open();
  assert.equal(await profiles.active(), null);
  const hosts = await Promise.all([1, 2, 3].map(n => profiles.add(input(n))));
  assert.equal(new Set(hosts.map(host => host.uuid)).size, 3);
  assert.equal((await profiles.active())?.profile.uuid, hosts[0].uuid);
  const first = (await profiles.active())!;
  for (const host of hosts) {
    const session = await profiles.switchTo(host.uuid);
    await session.client.fetchStatus();
    assert.deepEqual(await session.outbox.list(), []);
    await session.outbox.enqueue({ threadId: 'same', prompt: host.name });
    assert.ok(existsSync(f.path(host.uuid)));
    assert.ok(f.secrets.has(key(host.uuid)));
    assert.ok(!('token' in host));
  }
  await assert.rejects(first.client.fetchStatus());
  await assert.rejects(first.snapshot());
  assert.deepEqual(calls, hosts.map(host => host.url));
  const reopened = await f.open();
  assert.equal((await reopened.active())?.profile.uuid, hosts[2].uuid);
  for (const host of hosts) {
    const session = await reopened.switchTo(host.uuid);
    assert.deepEqual((await session.outbox.list()).map(r => r.prompt), [host.name]);
    const content = readFileSync(f.path(host.uuid));
    for (const n of [1, 2, 3]) assert.ok(!content.includes(input(n).token));
  }
  const metadata = readFileSync(join(f.directory, 'orbis.profiles.db'));
  for (const n of [1, 2, 3]) assert.ok(!metadata.includes(input(n).token));
});

test('delete removes active profile, pending rows, credential, file and sidecars only for that host', async t => {
  const f = fixture(t, offline);
  const profiles = await f.open();
  const a = await profiles.add(input());
  const b = await profiles.add(input(2));
  const session = await profiles.switchTo(a.uuid);
  await session.outbox.enqueue({ prompt: 'private', threadId: 't' });
  await profiles.remove(a.uuid);
  assert.equal(await profiles.active(), null);
  await assert.rejects(session.outbox.list());
  await assert.rejects(profiles.switchTo(a.uuid));
  assert.ok(!f.secrets.has(key(a.uuid)));
  assert.ok(!readdirSync(f.directory).some(file => file.includes(a.uuid)));
  assert.deepEqual(await profiles.list(), [b]);
  assert.ok(f.secrets.has(key(b.uuid)));
  await profiles.remove(b.uuid);
  assert.deepEqual(await (await f.open()).list(), []);
  assert.equal(f.secrets.size, 0);
});

test('interrupted deletion stays unavailable and completes at startup', async t => {
  const f = fixture(t, offline);
  const profiles = await f.open();
  const host = await profiles.add(input());
  await profiles.active();
  const remove = f.sqlite.deleteDatabaseAsync;
  f.sqlite.deleteDatabaseAsync = async () => { throw new Error('locked'); };
  await assert.rejects(profiles.remove(host.uuid), /locked/);
  assert.deepEqual(await profiles.list(), []);
  f.sqlite.deleteDatabaseAsync = remove;
  assert.deepEqual(await (await f.open()).list(), []);
  assert.equal(existsSync(f.path(host.uuid)), false);
  assert.equal(f.secrets.size, 0);
});

test('v2 migrates once even when legacy key deletion fails after the new profile commits', async t => {
  const f = fixture(t, offline);
  f.secrets.set(legacy, JSON.stringify({ ...input(), serverUrl: input().url }));
  const del = f.secure.deleteItemAsync;
  f.secure.deleteItemAsync = async k => {
    if (k === legacy) throw new Error('locked');
    await del(k);
  };
  await assert.rejects(f.open(), /locked/);
  assert.ok(f.secrets.has(legacy));
  f.secure.deleteItemAsync = del;
  const store = await f.open();
  const [host] = await store.list();
  assert.equal(host.url, input().url);
  assert.equal(host.allowPrivateHttp, true);
  assert.equal((await store.active())?.profile.uuid, host.uuid);
  assert.deepEqual([...f.secrets.keys()], [key(host.uuid)]);
  assert.equal(JSON.parse(f.secrets.get(key(host.uuid))!).token, input().token);
  assert.deepEqual(await (await f.open()).list(), [host]);
});

test('failed credential write preserves legacy data and retries without duplicating metadata', async t => {
  const f = fixture(t, offline);
  f.secrets.set(legacy, JSON.stringify({ ...input(), serverUrl: input().url }));
  const set = f.secure.setItemAsync;
  f.secure.setItemAsync = async () => { throw new Error('locked'); };
  await assert.rejects(f.open(), /locked/);
  assert.deepEqual([...f.secrets.keys()], [legacy]);
  f.secure.setItemAsync = set;
  assert.equal((await (await f.open()).list()).length, 1);
});

test('invalid edits do not mutate hosts, rename preserves UUID and selection', async t => {
  const f = fixture(t, offline);
  const store = await f.open();
  const a = await store.add(input());
  await assert.rejects(store.edit(a.uuid, { name: ' ' }));
  await assert.rejects(store.edit(a.uuid, { url: input(2).url }));
  await assert.rejects(store.edit(a.uuid, { allowPrivateHttp: false }));
  await assert.rejects(store.add({ ...input(), url: 'http://example.org' }));
  assert.deepEqual(await store.list(), [a]);
  const renamed = await store.edit(a.uuid, { name: '  Home  ' });
  assert.deepEqual(renamed, { ...a, name: 'Home' });
  assert.deepEqual((await store.active())?.profile, renamed);
});

test('existing Settings load, save and forget operate on the selected UUID after migration', async t => {
  const f = fixture(t, offline);
  const saved = { serverUrl: input().url, token: input().token, allowPrivateHttp: true };
  f.secrets.set(legacy, JSON.stringify(saved));
  const store = await f.open();
  assert.deepEqual(await store.connection.load(), saved);
  const [first] = await store.list();
  const other = await store.add(input(2));
  const edited = { ...saved, serverUrl: input(3).url, token: input(3).token };
  await store.connection.save(edited);
  assert.equal((await store.active())!.profile.uuid, first.uuid);
  const reopened = await f.open();
  assert.deepEqual(await reopened.connection.load(), edited);
  assert.equal(f.secrets.has(legacy), false);
  await reopened.connection.clear();
  assert.equal(await reopened.connection.load(), null);
  assert.deepEqual(await reopened.list(), [other]);
  await reopened.connection.save(saved);
  assert.deepEqual(await reopened.connection.load(), saved);
  assert.equal(f.secrets.has(legacy), false);
});

test('corrupt v2 or invalid v1 does not lock out startup, saving or forgetting', async t => {
  for (const [k, value] of [[legacy, '{broken'], ['orbis.connection.v1', '{"token":"bad"}']]) {
    const f = fixture(t, offline);
    f.secrets.set(k, value);
    const store = await f.open();
    assert.deepEqual(await store.list(), []);
    assert.equal(await store.connection.load(), null);
    assert.equal(f.secrets.has(k), false);
    const saved = { serverUrl: input().url, token: input().token, allowPrivateHttp: true };
    await store.connection.save(saved);
    const reopened = await f.open();
    assert.deepEqual(await reopened.connection.load(), saved);
    await reopened.connection.clear();
    assert.equal(f.secrets.size, 0);
  }
});

test('unavailable secure storage does not trigger corrupt credential cleanup', async t => {
  const f = fixture(t, offline);
  f.secrets.set(legacy, 'unread');
  f.secure.getItemAsync = async () => { throw new Error('locked'); };
  await assert.rejects(f.open(), /locked/);
  assert.equal(f.secrets.get(legacy), 'unread');
});

test('malformed profile credential has a safe error and can be replaced', async t => {
  const f = fixture(t, offline);
  const store = await f.open();
  const host = await store.add(input());
  f.secrets.set(key(host.uuid), 'invalid-private-value');
  await assert.rejects(store.active(), { message: 'Re-enter this host credential.' });
  await store.edit(host.uuid, { token: input().token });
  assert.equal((await store.active())?.profile.uuid, host.uuid);
});

test('a corrupt legacy key that cannot be removed still allows replacement and clear', async t => {
  const f = fixture(t, offline);
  f.secrets.set(legacy, '{');
  const del = f.secure.deleteItemAsync;
  f.secure.deleteItemAsync = async k => {
    if (k === legacy) throw new Error('unavailable');
    await del(k);
  };
  const store = await f.open();
  await store.connection.save({ serverUrl: input().url, token: input().token, allowPrivateHttp: true });
  const reopened = await f.open();
  assert.equal((await reopened.connection.load())?.serverUrl, input().url);
  await reopened.connection.clear();
  f.secure.deleteItemAsync = del;
  assert.equal(await (await f.open()).connection.load(), null);
  assert.equal(f.secrets.size, 0);
});

test('an ended session can only stop its own prompts, never add, resend or revive a deleted host', async t => {
  let sends = 0;
  const f = fixture(t, async () => { sends++; throw new Error('offline'); });
  const store = await f.open();
  const [a, b] = [await store.add(input()), await store.add(input(2))];
  const old = (await store.active())!;
  const ids: string[] = [];
  for (const prompt of ['one', 'two', 'three']) ids.push(await old.outbox.enqueue({ threadId: 't', prompt }));
  const other = await store.switchTo(b.uuid);
  const kept = await other.outbox.enqueue({ threadId: 't', prompt: 'other host' });
  await old.outbox.markFailed(ids[0], 'refused');
  await old.outbox.discard(ids[1]);
  await old.outbox.markFailed(kept, 'refused');
  await old.outbox.discard(kept);
  await assert.rejects(old.outbox.requeue(ids[0]), /Inactive profile/);
  await assert.rejects(old.outbox.enqueue({ threadId: 't', prompt: 'late' }), /Inactive profile/);
  await assert.rejects(old.outbox.flush(), /Inactive profile/);
  await assert.rejects(old.client.sendPrompt('t', 'late'));
  assert.equal(sends, 0);
  assert.deepEqual((await other.outbox.list()).map(row => [row.clientRequestId, row.state]), [[kept, 'pending']]);
  // Selected again, the late write shares the open connection and leaves it usable.
  const again = await store.switchTo(a.uuid);
  await old.outbox.markFailed(ids[2], 'refused');
  assert.deepEqual((await again.outbox.list()).map(row => [row.clientRequestId, row.state]),
    [[ids[0], 'failed'], [ids[2], 'failed']]);
  await store.remove(a.uuid);
  await assert.rejects(old.outbox.markFailed(ids[2], 'refused'), /Unknown host/);
  assert.equal(existsSync(f.path(a.uuid)), false);
});

for (const failure of ['key', 'cache']) test('isolates repeated purge failures: ' + failure, async t => {
  const f = fixture(t, offline);
  let storage = await f.open();
  const [a, b, c] = await Promise.all([1, 2, 3].map(n => storage.add(input(n))));
  await storage.switchTo(a.uuid);
  const id = await (await storage.switchTo(b.uuid)).outbox.enqueue({ threadId: 'x', prompt: 'keep' });
  const token = f.secrets.get(key(b.uuid));
  const unlink = f.sqlite.deleteDatabaseAsync;
  const remove = f.secure.deleteItemAsync;
  let first = true;
  f.secure.deleteItemAsync = async name => {
    if ((failure === 'key' && name === key(a.uuid)) || (first && name === key(c.uuid))) throw Error('locked');
    await remove(name);
  };
  f.sqlite.deleteDatabaseAsync = async name => {
    if (failure === 'cache' && name.includes(a.uuid)) throw Error('locked');
    await unlink(name);
  };
  for (const host of [a, c]) await assert.rejects(storage.remove(host.uuid), /locked/);
  first = false;
  for (let n = 0; n < 2; n++) {
    storage = await f.open();
    assert.deepEqual(await storage.list(), [b]);
    assert.equal(await storage.pendingCleanup(), 1);
    assert.equal((await (await storage.active())!.outbox.list())[0].clientRequestId, id);
    await assert.rejects(storage.switchTo(a.uuid), /Unknown/);
    assert.equal(f.secrets.has(key(c.uuid)), false);
  }
  f.sqlite.deleteDatabaseAsync = unlink;
  f.secure.deleteItemAsync = remove;
  await storage.retryCleanup();
  assert.equal(await storage.pendingCleanup(), 0);
  assert.equal(f.secrets.has(key(a.uuid)), false);
  assert.equal(f.secrets.get(key(b.uuid)), token);
  assert.equal(readdirSync(f.directory).some(file => file.includes(a.uuid)), false);
});
