import assert from 'node:assert/strict';
import test from 'node:test';
import { createDaemonClient, DaemonError } from '../src/api/daemonClient';
import { InvalidDaemonResponse } from '../src/api/contracts';

const connection = { serverUrl: 'https://orbis.synthetic.ts.net', token: 'a'.repeat(32), allowPrivateHttp: false };
const response = (data: unknown, status = 200) => ({ status, ok: status === 200, json: async () => data });
const thread = (id: string, archived = false) => ({ id, title: id, provider: 'sample', archived });
const page = (threads: ReturnType<typeof thread>[], next_cursor: string | null = null) =>
  response({ schema_version: 1, threads, next_cursor, has_more: next_cursor !== null });
const ids = (rows: { id: string }[]) => rows.map(row => row.id);

test('active summaries appear before the next request, skip archived pages and preserve first-seen order', async () => {
  const archived = Array.from({ length: 29 }, (_, i) => thread('old-' + i, true));
  const pages = [
    page([...archived, thread('a')], 'A_2-z'),
    page(archived, 'B'),
    page([{ ...thread('a'), title: 'duplicate' }, thread('b')], 'C'),
    page([thread('c')]),
  ];
  const visible: string[][] = [];
  const paths: string[] = [];
  const client = createDaemonClient(connection, async (url, init) => {
    assert.equal(init.method, 'GET');
    if (paths.length === 1) assert.deepEqual(visible, [['a']]);
    paths.push(url.slice(connection.serverUrl.length));
    return pages.shift()!;
  });
  const rows = await client.fetchThreads(undefined, batch => visible.push(ids(batch)));
  const base = '/v1/threads?view=summary&archived=false&limit=30';
  assert.deepEqual(paths, [base, base + '&cursor=A_2-z', base + '&cursor=B', base + '&cursor=C']);
  assert.deepEqual(visible, [['a'], ['a', 'b']]);
  assert.deepEqual(ids(rows), ['a', 'b', 'c']);
  assert.equal(rows[0].title, 'a');
});

test('a cursor cycle stops before refetching a page and retains the visible rows', async () => {
  const cursors = ['A', 'B', 'A'];
  let requests = 0;
  let visible: string[] = [];
  const client = createDaemonClient(connection, async () => page([thread(String(requests))], cursors[requests++]));
  await assert.rejects(client.fetchThreads(undefined, rows => { visible = ids(rows); }), /incomplete/);
  assert.equal(requests, 3);
  assert.deepEqual(visible, ['0', '1', '2']);
});

test('even distinct cursors have a finite page budget', async () => {
  let count = 0;
  const client = createDaemonClient(connection, async () => {
    assert.ok(++count <= 100);
    return page([thread('same')], String(count));
  });
  await assert.rejects(client.fetchThreads(), /incomplete/);
  assert.equal(count, 100);
});

test('expired snapshots restart once, discard stale rows and surface a second expiry', async () => {
  for (const expiresAgain of [false, true]) {
    const expired = response({ error: { code: 'cursor_expired' } }, 409);
    const pages = [page([thread('old')], 'a'), expired, page([thread('new')], 'b'),
      expiresAgain ? expired : page([thread('last')])];
    const cursors: (string | null)[] = [];
    const client = createDaemonClient(connection, async url => {
      cursors.push(new URL(url).searchParams.get('cursor'));
      return pages.shift()!;
    });
    if (expiresAgain) await assert.rejects(client.fetchThreads(), { status: 409 });
    else assert.deepEqual(ids(await client.fetchThreads()), ['new', 'last']);
    assert.deepEqual(cursors, [null, 'a', null, 'b']);
  }
});

test('only an unsupported first summary request falls back to the active legacy list', async () => {
  for (const status of [400, 404, 401, 503]) {
    const paths: string[] = [];
    const client = createDaemonClient(connection, async url => {
      paths.push(url.slice(connection.serverUrl.length));
      return paths.length === 1 ? response({}, status)
        : response({ schema_version: 1, threads: [thread('a'), thread('old', true)] });
    });
    if (status === 400 || status === 404) {
      assert.deepEqual(ids(await client.fetchThreads()), ['a']);
      assert.equal(paths[1], '/v1/threads?archived=false&limit=30');
    } else {
      await assert.rejects(client.fetchThreads(), { status });
      assert.equal(paths.length, 1);
    }
  }
  const pages = [page([thread('a')], 'next'), response({}, 400)];
  const client = createDaemonClient(connection, async () => pages.shift()!);
  await assert.rejects(client.fetchThreads(), { status: 400 });
});

test('malformed cursors and contradictory page flags fail before another request', async () => {
  for (const next_cursor of [null, '', 'a&limit=1', 'x'.repeat(4097), 42]) {
    let calls = 0;
    const client = createDaemonClient(connection, async () => {
      calls++;
      return response({ schema_version: 1, threads: [thread('a')], has_more: true, next_cursor });
    });
    await assert.rejects(client.fetchThreads(), InvalidDaemonResponse);
    assert.equal(calls, 1);
  }
});

test('cancellation after first visible data prevents the next fetch', async () => {
  const controller = new AbortController();
  let calls = 0;
  const client = createDaemonClient(connection, async () => {
    calls++;
    return page([thread('a')], 'next');
  });
  await assert.rejects(client.fetchThreads(controller.signal, () => controller.abort()), DaemonError);
  assert.equal(calls, 1);
});
