import { DatabaseSync } from 'node:sqlite';
import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import type { DaemonFetch } from '../src/api/daemonClient';
import { HostController, type HostState } from '../src/components/hostController';
import { connectionBanner } from '../src/components/staleness';
import { fixture, input, response } from '../src/storage/nodeSqlite';

const WAIT_MS = 5_000;
async function until(done: () => unknown, what: string) {
  const deadline = Date.now() + WAIT_MS;
  while (!done()) {
    if (Date.now() > deadline) assert.fail('Timed out waiting for ' + what);
    await new Promise(resolve => setTimeout(resolve, 2));
  }
}
const settle = () => new Promise(resolve => setTimeout(resolve, 40));
const hostNumber = (url: string) => Number(new URL(url).hostname.split('.').at(-1));

/** Several daemons behind one transport. Each serves only data carrying its own number. */
function network(t: TestContext) {
  type Post = { host: number; token: string; body: Record<string, string>; reply(data: unknown, status?: number): void };
  const requests: { host: number; path: string; token: string }[] = [];
  const posts: Post[] = [];
  const streams: { host: number; lastEventId?: string; aborted: boolean; push(text: string): void }[] = [];
  const net = { denied: '', mode: 'up' as 'up' | 'down' | 'hang', revision: 1 };
  const transport: DaemonFetch = async (raw, init) => {
    const url = new URL(raw);
    const host = hostNumber(raw);
    const token = init.headers.Authorization;
    requests.push({ host, path: url.pathname, token });
    if (host === 1 && net.denied === url.pathname) return response({}, 401);
    if (net.mode === 'down') throw new TypeError('Network request failed');
    if (net.mode === 'hang') return new Promise((_, reject) =>
      init.signal?.addEventListener('abort', () => reject(new Error('aborted'))));
    if (init.method === 'POST') return new Promise(resolve => posts.push({
      host, token, body: JSON.parse(init.body!), reply: (data, status) => resolve(response(data, status)),
    }));
    switch (url.pathname) {
      case '/v1/events/stream': {
        const encoder = new TextEncoder();
        const entry = { host, lastEventId: init.headers['Last-Event-ID'], aborted: false, push: (_: string) => {} };
        const body = new ReadableStream<Uint8Array>({ start(controller) {
          entry.push = text => controller.enqueue(encoder.encode(text));
          init.signal?.addEventListener('abort', () => { entry.aborted = true; controller.error(new Error('aborted')); });
        } });
        streams.push(entry);
        return { ...response({}), body, headers: new Headers({ 'content-type': 'text/event-stream' }) };
      }
      case '/v1/threads': return response({ schema_version: 1, next_cursor: null, has_more: false, total: 2,
        threads: ['shared', 'only-' + host].map(id =>
          ({ id, title: id + ' on ' + host, provider: 'codex', updated_at: 'r' + net.revision })) });
      case '/v1/status': return response({ schema_version: 1, status: { meters: { codex: { primary: { pct: host } } } } });
      case '/v1/peers': return response({ schema_version: 1, peers: [{ node_id: 'peer-' + host, status: 'online' }] });
    }
    return response({ schema_version: 1, older_cursor: null, has_more: false, thread: {
      id: url.pathname.split('/').at(-1), messages: [{ id: 'm', role: 'assistant', content: 'host ' + host + ' r' + net.revision }],
    } });
  };
  const f = fixture(t, transport);
  const controllers: HostController[] = [];
  t.after(async () => { for (const controller of controllers) await controller.close(); });
  /** A new app process over the same files. */
  async function launch(foreground = true, now?: () => number) {
    await controllers.at(-1)?.close();
    const controller = new HostController(f.open, now);
    controllers.push(controller);
    const states: HostState[] = [];
    controller.subscribe(() => states.push(controller.snapshot()));
    controller.setForeground(foreground);
    await controller.start();
    return { controller, states, view: () => controller.snapshot().active! };
  }
  async function seeded(count: number) {
    const app = await launch();
    for (let n = 1; n <= count; n++) {
      await app.controller.add(input(n));
      await until(() => app.view().connection === 'live' && app.view().snapshot.lastSyncedAt, 'host ' + n);
    }
    return app;
  }
  return { net, requests, posts, streams, launch, seeded, f };
}

function assertOwnData({ active }: HostState) {
  if (!active) return;
  const n = hostNumber(active.profile.url);
  assert.deepEqual(active.snapshot.threads.map(thread => thread.title), ['shared on ' + n, 'only-' + n + ' on ' + n]);
  assert.equal(active.snapshot.quotas[0].windows[0].percent, n);
  assert.deepEqual(active.snapshot.peers, [{ id: 'peer-' + n, status: 'online' }]);
  assert.match(active.tail!.messages[0].content, new RegExp('^host ' + n + ' '));
}

test('switching three profiles offline shows each cache at once, never blank and never mixed', async t => {
  const { net, requests, launch, seeded } = network(t);
  await seeded(3);
  net.mode = 'down';
  const { controller, states, view } = await launch();
  const hosts = controller.snapshot().profiles;
  assert.deepEqual(hosts.map(host => host.name), ['PC 1', 'PC 2', 'PC 3']);
  states.length = 0;
  requests.length = 0;
  for (const i of [0, 1, 2, 0]) {
    await controller.switchTo(hosts[i].uuid);
    assert.equal(view().profile.uuid, hosts[i].uuid);
    view().boxes[0].edit('draft for ' + i);
  }
  await until(() => view().connection === 'offline', 'offline');
  assert.ok(states.length > 4);
  for (const state of states) {
    assert.ok(state.active, 'a switch never blanks the screen');
    assertOwnData(state);
  }
  for (const { host, token } of requests) assert.equal(token, 'Bearer ' + String(host).repeat(32));
  await controller.switchTo(hosts[1].uuid);
  assert.equal(view().boxes[0].snapshot().draft, 'draft for 1');
});

test('a cold start paints the cache while the network hangs and states its real age', async t => {
  const { net, launch, seeded } = network(t);
  const syncedAt = (await seeded(1)).view().snapshot.lastSyncedAt!;
  net.mode = 'hang';
  const { states, view } = await launch();
  const first = states.find(state => state.active)!;
  assertOwnData(first);
  assert.equal(first.active!.connection, 'connecting');
  const banner = (now: number) => {
    const { connection, connectionError, snapshot } = view();
    return connectionBanner({ connection, connectionError, hasCache: true, syncedAt: snapshot.lastSyncedAt }, now)?.text;
  };
  assert.equal(banner(syncedAt + 3 * 3_600_000), 'Connecting. Saved copy from 3h ago.');
  net.mode = 'down';
  const offline = await launch();
  await until(() => offline.view().connection === 'offline', 'offline');
  assert.equal(offline.view().snapshot.lastSyncedAt, syncedAt, 'a failed connection never refreshes the age');
  assertOwnData(offline.controller.snapshot());
});

test('a changed URL holds queued messages across a restart until that exact address is confirmed', async t => {
  const { net, posts, launch, seeded } = network(t);
  await seeded(1);
  net.mode = 'down';
  let { controller, view } = await launch();
  await until(() => view().connection === 'offline', 'offline');
  const box = view().boxes[0];
  for (const text of ['keep me', 'drop me']) {
    box.edit(text);
    box.submit(box.snapshot().revision);
  }
  await until(() => view().unsent === 2 && !box.snapshot().saving.length, 'saved prompts');
  const ids = box.snapshot().queue.map(item => item.id);
  const { uuid } = view().profile;
  await assert.rejects(controller.edit(uuid, { url: input(4).url }), /credential/);
  assert.equal(view().held.length, 0);
  net.mode = 'up';
  await controller.edit(uuid, input(4));
  assert.deepEqual(view().held.map(item => [item.id, item.text]), [[ids[0], 'keep me'], [ids[1], 'drop me']]);
  await until(() => view().connection === 'live', 'new address');
  ({ controller, view } = await launch());
  await until(() => view().connection === 'live', 'restart');
  await settle();
  assert.equal(view().held.length, 2);
  assert.equal(posts.length, 0);
  await assert.rejects(controller.confirmHeld(input(1).url));
  await controller.discardHeld(view().held[1]);
  assert.equal(posts.length, 0);
  await controller.confirmHeld(view().profile.url);
  await until(() => posts.length, 'confirmed prompt');
  assert.deepEqual([posts[0].host, posts[0].body.client_request_id, posts[0].body.prompt], [4, ids[0], 'keep me']);
  posts[0].reply({ ok: true, reply: 'ok' });
  await until(() => view().unsent === 0, 'delivery');
  await settle();
  assert.equal(posts.length, 1);
  assert.equal(view().held.length, 0);
});

test('background stops every request; foreground resumes from the last event and syncs', async t => {
  const { net, requests, posts, streams, seeded } = network(t);
  const { controller, view } = await seeded(1);
  streams[0].push('id: epoch-7\nevent: heartbeat\ndata: {}\n\n');
  await settle();
  controller.setForeground(false);
  assert.equal(view().connection, 'paused');
  assert.equal(streams[0].aborted, true);
  await settle();
  const quiet = requests.length;
  const box = view().boxes[0];
  box.edit('written while paused');
  box.submit(box.snapshot().revision);
  await new Promise(resolve => setTimeout(resolve, 1_300)); // Longer than the first reconnect delay.
  assert.equal(requests.length, quiet);
  assertOwnData(controller.snapshot());
  net.revision = 2;
  controller.setForeground(true);
  await until(() => view().tail?.messages[0].content === 'host 1 r2', 'delta sync');
  assert.equal(streams.length, 2);
  assert.equal(streams[1].lastEventId, 'epoch-7');
  await until(() => posts.length, 'the prompt written while paused');
  assert.equal(posts[0].body.prompt, 'written while paused');
  await settle();
  assert.equal(posts.length, 1, 'one sender: the stream never flushes the same row');
  posts[0].reply({ ok: true, reply: 'done' });
  await until(() => view().unsent === 0, 'delivery');
});

test('a slow turn blocks neither another thread nor another host, and its late reply repaints nothing', async t => {
  const { posts, seeded } = network(t);
  const { controller, view } = await seeded(2);
  const send = async (text: string) => {
    const { threadId, boxes } = view();
    const box = boxes.find(item => item.threadId === threadId)!;
    box.edit(text);
    box.submit(box.snapshot().revision);
    const count = posts.length;
    await until(() => posts.length > count, text);
  };
  await send('slow');
  await controller.select('only-2');
  await send('other thread');
  assert.deepEqual(posts.map(post => [post.host, post.body.thread_id]), [[2, 'shared'], [2, 'only-2']]);
  const [first] = controller.snapshot().profiles;
  await controller.switchTo(first.uuid);
  await until(() => view().connection === 'live', 'first host');
  await send('other host');
  assert.equal(posts[2].host, 1);
  posts[0].reply({ ok: true, reply: 'late' });
  await settle();
  assertOwnData(controller.snapshot());
  assert.equal(view().boxes.some(box => box.snapshot().reply), false);
  // An unanswered prompt would hold the process open until its timeout.
  for (const post of posts.slice(1)) post.reply({ ok: true, reply: 'done' });
  await until(() => view().unsent === 0, 'last reply');
});

test('tapping back to the current thread cancels one that is still loading', async t => {
  const { controller, view } = await network(t).seeded(1);
  assert.equal(view().threadId, 'shared');
  const loading = controller.select('only-1');
  await controller.select('shared');
  await loading;
  assert.equal(view().threadId, 'shared');
  await controller.select('only-1');
  assert.equal(view().threadId, 'only-1');
});

test('a failed switch keeps the current host, and deleting the active host moves to a remaining one', async t => {
  const { seeded, f } = network(t);
  const { controller, view } = await seeded(2);
  const [one, two] = controller.snapshot().profiles;
  const saved = new Map(f.secrets);
  for (const key of f.secrets.keys()) if (key.includes(one.uuid)) f.secrets.delete(key);
  assert.ok(f.secrets.size < saved.size);
  await assert.rejects(controller.switchTo(one.uuid), /credential/);
  assert.equal(view().profile.uuid, two.uuid);
  assert.match(controller.snapshot().error, /credential/);
  assert.equal(controller.snapshot().switchingTo, undefined);
  for (const [key, value] of saved) f.secrets.set(key, value);
  await controller.remove(two.uuid);
  assert.equal(view().profile.uuid, one.uuid);
  assertOwnData(controller.snapshot());
  await controller.remove(one.uuid);
  assert.equal(controller.snapshot().active, undefined);
  assert.deepEqual(controller.snapshot().profiles, []);
});

type App = Awaited<ReturnType<ReturnType<typeof network>['launch']>>;
const openBox = ({ view }: App) => view().boxes.find(box => box.threadId === view().threadId)!;
const send = (app: App, text: string) => {
  const box = openBox(app);
  box.edit(text);
  box.submit(box.snapshot().revision);
};

test('a 403, an unknown outcome and an ID conflict stay failed across restart and host switch', async t => {
  const { posts, launch, seeded } = network(t);
  let app = await seeded(2);
  const refusals = [
    { data: () => ({}), status: 403, error: /./ },
    { data: (id: string) => ({ schema_version: 1, prompt_id: id, phase: 'outcome_unknown', replayed: true }),
      status: 202, error: /uncertain/ },
    { data: () => ({ schema_version: 1, error: { code: 'client_request_id_conflict' } }), status: 409, error: /new one/ },
  ];
  for (const [i, { data, status }] of refusals.entries()) {
    send(app, 'prompt ' + i);
    app.controller.snapshot().active!.boxes[0].resume();
    await until(() => posts.length === i + 1, 'send ' + i);
    posts[i].reply(data(posts[i].body.client_request_id), status);
    await until(() => openBox(app).snapshot().failed.length === i + 1, 'refusal ' + i);
  }
  const ids = posts.map(post => post.body.client_request_id);
  const check = async (what: string) => {
    await until(() => app.view().connection === 'live', what);
    await settle();
    assert.equal(posts.length, 3, what + ' must not send');
    const { failed, queue } = openBox(app).snapshot();
    assert.deepEqual(failed.map(item => item.id), ids);
    failed.forEach((item, i) => {
      assert.match(item.error, refusals[i].error);
      assert.doesNotMatch(item.error, /unconfirmed/);
    });
    assert.deepEqual(failed.map(item => item.needsNewId), [false, false, true]);
    assert.equal(queue.length, 0);
  };
  const [one, two] = app.controller.snapshot().profiles;
  await app.controller.switchTo(one.uuid);
  await app.controller.switchTo(two.uuid);
  await check('a host switch');
  app = await launch();
  await check('a restart');
  app = await launch();
  await check('a second restart');
  // Only the user sends it again: the same ID, unless the daemon refused that ID.
  await openBox(app).retry(ids[0]);
  await until(() => posts.length === 4, 'retry');
  assert.equal(posts[3].body.client_request_id, ids[0]);
  posts[3].reply({ ok: true, reply: 'done' });
  await until(() => openBox(app).snapshot().failed.length === 2 && !openBox(app).snapshot().prompt, 'delivery');
  await openBox(app).retry(ids[2]);
  await until(() => posts.length === 5, 'retry with a new ID');
  assert.equal(ids.includes(posts[4].body.client_request_id), false);
  posts[4].reply({ ok: true, reply: 'done' });
  await until(() => app.view().unsent === 1, 'second delivery');
});

test('a refusal and a cancel that overlap a host switch are both on disk after a cold restart', async t => {
  const { posts, launch, seeded, f } = network(t);
  let app = await seeded(2);
  const [one, two] = app.controller.snapshot().profiles;
  send(app, 'refused');
  await until(() => posts.length === 1, 'the send');
  // Two lines, so it queues instead of steering the running turn.
  send(app, 'cancelled\nmessage');
  await until(() => openBox(app).snapshot().queue.length === 1, 'the queued message');
  const box = openBox(app);
  const id = posts[0].body.client_request_id;
  // Stop inside the switch. It owns the storage queue, so both writes land behind it.
  const open = f.sqlite.openDatabaseAsync;
  let resume!: () => void;
  let switching = false;
  f.sqlite.openDatabaseAsync = async name => {
    if (name.includes(one.uuid)) {
      switching = true;
      await new Promise<void>(resolve => { resume = resolve; });
      f.sqlite.openDatabaseAsync = open;
    }
    return open(name);
  };
  const switched = app.controller.switchTo(one.uuid);
  await until(() => switching, 'the switch');
  const cancelled = box.cancel(box.snapshot().queue[0].id);
  posts[0].reply({}, 403);
  await until(() => box.snapshot().failed.length === 1, 'the refusal');
  resume();
  await switched;
  assert.equal(await cancelled, true);
  app = await launch();
  const db = await open('orbis.host.' + two.uuid + '.db');
  const rows = await db.getAllAsync<{ id: string; state: string }>(
    'SELECT client_request_id AS id, state FROM durable_outbox');
  await db.closeAsync();
  assert.deepEqual(rows.map(row => ({ ...row })), [{ id, state: 'failed' }]);
  assert.doesNotMatch(box.snapshot().failed[0].error, /Could not record/);
  await app.controller.switchTo(two.uuid);
  await until(() => app.view().connection === 'live', 'the restarted host');
  await settle();
  assert.equal(posts.length, 1, 'a restart must not send');
  assert.deepEqual(openBox(app).snapshot().failed.map(item => item.id), [id]);
  assert.equal(openBox(app).snapshot().queue.length, 0);
});

test('a changed URL drops the old cache and drafts, and holds failed messages too', async t => {
  const { net, posts, launch, seeded } = network(t);
  let app = await seeded(1);
  send(app, 'refused by the old address');
  await until(() => posts.length, 'send');
  posts[0].reply({}, 403);
  await until(() => openBox(app).snapshot().failed.length, 'refusal');
  openBox(app).edit('draft for the old address');
  net.mode = 'down';
  app.states.length = 0;
  await app.controller.edit(app.view().profile.uuid, input(4));
  const check = () => {
    const { snapshot, tail, boxes, held } = app.view();
    assert.deepEqual([snapshot.threads, snapshot.quotas, snapshot.peers, snapshot.lastSyncedAt, tail], [[], [], [], null, null]);
    assert.ok(boxes.every(box => !box.snapshot().draft && !box.snapshot().failed.length));
    assert.deepEqual(held.map(item => item.text), ['refused by the old address']);
  };
  check();
  for (const { active } of app.states) {
    if (active?.profile.url === input(4).url) assert.equal(active.tail, null);
  }
  app = await launch();
  check();
  net.mode = 'up';
  app = await launch();
  await until(() => app.view().snapshot.lastSyncedAt, 'sync');
  assertOwnData(app.controller.snapshot());
  await settle();
  assert.equal(posts.length, 1);
});

test('a switch whose cache cannot be read returns to a working previous host', async t => {
  const { posts, seeded, f } = network(t);
  const app = await seeded(2);
  const { controller, view } = app;
  const [one, two] = controller.snapshot().profiles;
  openBox(app).edit('keep this draft');
  const { openDatabaseAsync } = f.sqlite;
  f.sqlite.openDatabaseAsync = async name => {
    const db = await openDatabaseAsync(name);
    if (!name.includes(one.uuid)) return db;
    return { ...db, getAllAsync: async () => { throw new Error('disk image is malformed'); } };
  };
  await assert.rejects(controller.switchTo(one.uuid), /malformed/);
  assert.equal(view().profile.uuid, two.uuid);
  assert.match(controller.snapshot().error, /malformed/);
  assert.equal(openBox(app).snapshot().draft, 'keep this draft');
  await until(() => view().connection === 'live', 'recovered session');
  send(app, 'still works');
  await until(() => posts.length, 'send');
  assert.equal(posts[0].host, 2);
  posts[0].reply({ ok: true, reply: 'done' });
  await until(() => view().unsent === 0, 'delivery');
});

test('two syncs in the same millisecond both reach the screen', async t => {
  const { net, streams, seeded } = network(t);
  const { view } = await seeded(1);
  const { lastSyncedAt } = view().snapshot;
  await settle();
  t.mock.method(Date, 'now', () => lastSyncedAt!);
  net.revision = 2;
  streams[0].push('id: epoch-2\nevent: local_reading_updated\ndata: {}\n\n');
  await settle();
  await settle();
  assert.equal(view().snapshot.lastSyncedAt, lastSyncedAt);
  assert.equal(view().tail?.messages[0].content, 'host 1 r2');
});

for (const path of ['/v1/events/stream', '/v1/status']) test('401 pauses only its host: ' + path, async t => {
  const { seeded, launch, net, requests, posts } = network(t);
  const start = await seeded(2);
  const [a, b] = start.controller.snapshot().profiles;
  start.controller.setForeground(false);
  await start.controller.switchTo(a.uuid);
  const box = start.view().boxes[0];
  box.edit('wait');
  box.submit(box.snapshot().revision);
  await until(() => box.snapshot().queue.length, 'queued');
  net.denied = path;
  requests.length = 0;
  const { controller, view } = await launch();
  await until(() => view().connection === 'offline', '401');
  for (let i = 0; i < 10; i++) {
    controller.setForeground(false);
    controller.setForeground(true);
    await settle();
  }
  await controller.switchTo(b.uuid);
  await until(() => view().connection === 'live', 'other host');
  await controller.switchTo(a.uuid);
  await until(() => view().connection === 'offline', 'latched');
  const attempts = () => requests.filter(r => r.host === 1 && r.path === '/v1/events/stream').length;
  await view().boxes[0].resume();
  assert.equal(attempts(), 1);
  assert.equal(posts.length, 0);
  net.denied = '';
  await controller.edit(a.uuid, { token: 'x'.repeat(32) });
  await until(() => posts.length === 1, 'resumed');
  assert.equal(attempts(), 2);
  assert.equal(posts[0].token, 'Bearer ' + 'x'.repeat(32));
  posts[0].reply({ ok: true, reply: 'done' });
});

test('failed draft save and enqueue retain the latest recovery across a host switch', async t => {
  const { seeded, f } = network(t);
  const app = await seeded(2);
  const { controller } = app;
  controller.setForeground(false);
  const [one, two] = controller.snapshot().profiles;
  openBox(app).edit('old');
  await controller.switchTo(one.uuid);
  await controller.switchTo(two.uuid);
  const box = openBox(app);
  assert.equal(box.snapshot().draft, 'old');
  const db = new DatabaseSync(f.path(two.uuid));
  try {
    for (const table of ['drafts', 'durable_outbox']) {
      db.exec(`CREATE TRIGGER fail_${table} BEFORE INSERT ON ${table} BEGIN SELECT RAISE(ABORT, 'full'); END`);
    }
  } finally { db.close(); }
  box.edit(' latest ', ['new']);
  await until(() => box.snapshot().draftError, 'failed draft save');
  box.submit(box.snapshot().revision);
  await until(() => box.snapshot().notices.length, 'failed enqueue');
  await controller.switchTo(one.uuid);
  assert.deepEqual(openBox(app).snapshot().notices, []);
  await controller.switchTo(two.uuid);
  const { draft, notices } = openBox(app).snapshot();
  assert.equal(draft, '');
  assert.equal(notices.length, 1);
  assert.equal(notices[0].error, 'Not queued and not sent.');
  assert.equal(notices[0].recovery?.text, ' latest ');
  assert.deepEqual(notices[0].recovery?.uploadIds, ['new']);
});

test('two switches and a restart keep host-owned unsent drafts and references', async t => {
  const { seeded, launch, posts } = network(t);
  const { controller, view } = await seeded(2);
  controller.setForeground(false);
  const [a, b] = controller.snapshot().profiles;
  await controller.switchTo(a.uuid);
  const x = view().boxes.find(box => box.threadId === 'shared')!;
  x.edit(' exact ', ['one', 'two']);
  await controller.select('only-1');
  for (let i = 0; i < 2; i++) {
    await controller.switchTo(b.uuid);
    assert.equal(view().boxes[0].snapshot().draft, '');
    await controller.switchTo(a.uuid);
  }
  const app = await launch(false);
  const restored = app.view().boxes.find(box => box.threadId === 'shared')!;
  assert.equal(restored.snapshot().draft, ' exact ');
  assert.deepEqual(restored.snapshot().uploadIds, ['one', 'two']);
  assert.equal(posts.length, 0);
  restored.submit(restored.snapshot().revision);
  restored.edit('newer');
  await until(() => restored.snapshot().queue.length, 'committed');
  const next = (await launch(false)).view().boxes.find(box => box.threadId === 'shared')!.snapshot();
  assert.equal(next.draft, 'newer');
  assert.equal(next.queue.length, 1);
  assert.deepEqual(next.queue[0].uploadIds, ['one', 'two']);
});

test('watch retries 503 but ends on a definitive 401', async t => {
  let attempts = 0;
  const f = fixture(t, async () => response({}, ++attempts === 1 ? 503 : 401));
  const store = await f.open();
  await store.add(input());
  const session = (await store.active())!;
  const stop = new AbortController();
  const errors: unknown[] = [];
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const watching = session.watch(stop.signal, error => errors.push(error));
  const tick = () => new Promise<void>(resolve => setImmediate(resolve));
  await tick();
  assert.equal(attempts, 1);
  t.mock.timers.tick(1000);
  await tick();
  assert.equal(attempts, 2);
  t.mock.timers.tick(300_000);
  await tick();
  stop.abort();
  await watching;
  assert.equal(attempts, 2);
  assert.equal(errors.length, 2);
});

test('a buffered delta repaints the open thread before the cache moves', async t => {
  const { streams, seeded } = network(t);
  const app = await seeded(1);
  const saved = app.view().snapshot.lastSyncedAt;
  streams.at(-1)!.push('id: e-1\nevent: thread_message_delta\n'
    + 'data: {"thread_id":"shared","message_id":"m","delta":" more"}\n\n');
  await until(() => app.view().tail?.messages[0].content === 'host 1 r1 more', 'streamed text');
  assert.equal(app.view().snapshot.lastSyncedAt, saved);
});
