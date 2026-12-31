import assert from 'node:assert/strict';
import test from 'node:test';
import { createDaemonClient, DaemonError } from '../src/api/daemonClient';
import { parseThreadPage, type ThreadPage } from '../src/api/contracts';
import { imageGroups } from '../src/api/threadImages';
import { ThreadHistory, THREAD_POLL_MS } from '../src/screens/threadHistory';
import { ThreadPreviews, IMAGE_RETRY_MS, PREVIEW_HEIGHT } from '../src/screens/threadPreviews';

const connection = { serverUrl: 'https://orbis.example.org', token: 'a'.repeat(32), allowPrivateHttp: false };
const response = (data: unknown, status = 200) =>
  ({ status, ok: status === 200, json: async () => data });
const flush = () => new Promise<void>(resolve => setImmediate(resolve));
const msg = (id: string) => ({ id, role: 'assistant', content: id });
const page = (ids: string[], olderCursor: string | null = null): ThreadPage => ({
  messages: ids.map(msg), olderCursor,
});

test('summary listing skips archived threads and falls back only for unsupported requests', async () => {
  const paths: string[] = [];
  const summary = '/v1/threads?view=summary&archived=false&limit=30';
  const legacy = '/v1/threads?archived=false&limit=30';
  let status = 200;
  const client = createDaemonClient(connection, async (url, init) => {
    assert.equal(init.method, 'GET');
    paths.push(url.slice(connection.serverUrl.length));
    const thread = { id: 't', title: 'Thread', provider: 'sample', role: 'reviewer' };
    return response({ schema_version: 1, threads: [{ ...thread, archived: true }, thread] },
      url.endsWith(summary) ? status : 200);
  });
  assert.deepEqual(await client.fetchThreads(), [{ id: 't', title: 'Thread', provider: 'sample', role: 'reviewer' }]);
  status = 400;
  await client.fetchThreads();
  status = 401;
  await assert.rejects(client.fetchThreads(), /rejected/);
  assert.deepEqual(paths, [summary, summary, legacy, summary]);
});

test('mixed Markdown and upload metadata preserve order, deduplicate aliases and reject non-upload IDs', () => {
  const content = '![A](/api/uploads/att-a.png)\noutput/test.png';
  const messages = [
    { ...msg('1'), content, metadata: { upload_ids: [
      'att-a.png', 'att-b.webp', 'att-b.webp', null, '../att-c.png', 'att-x.svg', 'output/file.png',
    ] } },
    { ...msg('2'), content: '', metadata: { upload_ids: ['att-c.jpg'] } },
  ];
  const parsed = parseThreadPage({ schema_version: 1, thread: { messages } });
  assert.equal(parsed.messages[0].content, content);
  assert.deepEqual(imageGroups(parsed.messages).map(group => group.images), [
    ['/api/uploads/att-a.png', 'output/test.png', '/v1/uploads/att-b.webp'],
    ['/v1/uploads/att-c.jpg'], [],
  ]);
});

test('older pages use opaque cursors, shift the retained message once and survive a sliding tail', async t => {
  const paths: string[] = [];
  const pages = [
    page(['3', '4'], 'c&=1'), page(['2', '3'], 'c2'), page(['4', '5'], 'new'), page(['1']),
  ];
  const client = createDaemonClient(connection, async url => {
    paths.push(new URL(url).search);
    const { messages, olderCursor } = pages.shift()!;
    return response({ schema_version: 1, thread: { messages: messages.map(message => message.id === '2'
      ? { ...message, metadata: { upload_ids: ['att-old.png'] } } : message) },
    older_cursor: olderCursor, has_more: !!olderCursor });
  });
  const reader = new ThreadHistory(client.fetchThreadPage, 'test');
  t.after(() => reader.pause());
  await reader.start();
  reader.anchor.layout('3', true, 80);
  await reader.older();
  assert.equal(reader.anchor.layout('2', true, 80), 0);
  assert.equal(reader.anchor.layout('3', false, 420), 340);
  assert.equal(reader.anchor.layout('3', false, 425), 0);
  await reader.refresh();
  assert.equal(reader.snapshot().page?.olderCursor, 'c2');
  await reader.older();
  await reader.older();
  const result = reader.snapshot().page!;
  assert.equal(result.olderCursor, null);
  assert.deepEqual(result.messages.map(message => message.id), ['1', '2', '3', '4', '5']);
  assert.deepEqual(imageGroups(result.messages)[1].images, ['/v1/uploads/att-old.png']);
  const limit = '?max_bytes=786432';
  assert.deepEqual(paths, [limit, limit + '&cursor=c%26%3D1', limit, limit + '&cursor=c2']);
});

test('a failed page can retry the same cursor and an expired cursor resets history', async t => {
  const reader = new ThreadHistory(async (_, cursor) => {
    if (!cursor) return page(['new'], 'older');
    assert.equal(cursor, 'older');
    throw new DaemonError('unavailable', expired ? 409 : 503);
  }, 't');
  t.after(() => reader.pause());
  let expired = false;
  await reader.start();
  await reader.older();
  assert.deepEqual(reader.snapshot().page, page(['new'], 'older'));
  assert.match(reader.snapshot().error, /unavailable/);
  expired = true;
  await reader.older();
  assert.equal(reader.snapshot().page, undefined);
  await reader.refresh();
  assert.equal(reader.snapshot().error, '');
});

test('foreground polling receives external replies, never overlaps, and ignores late results after pause', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let calls = 0;
  let signal: AbortSignal | undefined;
  let finish!: (result: ThreadPage) => void;
  const reader = new ThreadHistory(async (_, __, request) => {
    calls++;
    if (calls === 1) return page(['first']);
    if (calls === 2) return page(['first', 'external']);
    signal = request;
    return new Promise<ThreadPage>(resolve => { finish = resolve; });
  }, 't');
  await reader.start();
  t.mock.timers.tick(THREAD_POLL_MS);
  await flush();
  assert.equal(reader.snapshot().page?.messages.at(-1)?.id, 'external');
  t.mock.timers.tick(THREAD_POLL_MS * 3);
  assert.equal(calls, 3);
  reader.pause();
  assert.equal(signal?.aborted, true);
  finish(page(['stale']));
  await flush();
  t.mock.timers.tick(THREAD_POLL_MS * 3);
  await reader.refresh();
  assert.equal(calls, 3);
  assert.equal(reader.snapshot().page?.messages.at(-1)?.id, 'external');
});

test('unchanged polls keep the same snapshot but an attachment-only update is published', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let attached = false;
  const reader = new ThreadHistory(async () => {
    const result = page(['1']);
    if (attached) result.messages[0].metadata = { upload_ids: ['att-new.png'] };
    return result;
  }, 't');
  await reader.start();
  const initial = reader.snapshot();
  t.mock.timers.tick(THREAD_POLL_MS);
  await flush();
  assert.equal(reader.snapshot(), initial);
  attached = true;
  t.mock.timers.tick(THREAD_POLL_MS);
  await flush();
  assert.deepEqual(imageGroups(reader.snapshot().page!.messages)[0].images, ['/v1/uploads/att-new.png']);
  reader.pause();
});

test('deactivation cancels console reads even when the transport finishes JSON late', async () => {
  const requests: AbortSignal[] = [];
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  const client = createDaemonClient(connection, async (_, init) => {
    requests.push(init.signal);
    return { status: 200, ok: true, json: async () => { await pending; return {}; } };
  });
  const controller = new AbortController();
  const reads = [client.fetchThreads(controller.signal), client.fetchBacklog(undefined, controller.signal),
    client.fetchSchedules(controller.signal), client.fetchThreadPage('t', undefined, controller.signal)];
  await flush();
  controller.abort();
  finish();
  await Promise.all(reads.map(read => assert.rejects(read, /cancelled/)));
  assert.equal(requests.length, 4);
  assert.ok(requests.every(signal => signal.aborted));
});

test('managed aliases across messages share one preview download', async () => {
  const calls: string[] = [];
  const previews = new ThreadPreviews(async ref => { calls.push(ref); return ref; });
  previews.show(['uploads/att-x.png', '/api/uploads/att-x.png', '/v1/uploads/att-x.png',
    '/v1/media/local?path=uploads%2Fatt-x.png'].map((ref, id) => ({ id: String(id), images: [ref], eager: 1 })));
  await flush();
  assert.deepEqual(calls, ['/v1/uploads/att-x.png']);
});

test('cache budget favors visible rows and cannot loop on oversized warmups', async () => {
  const calls: string[] = [];
  const previews = new ThreadPreviews(async ref => { calls.push(ref); return ref; }, 6);
  previews.layout('g', 'images', 0);
  previews.layout('g', 'card', 0);
  previews.viewport(0, PREVIEW_HEIGHT);
  previews.show([{ id: 'g', images: ['a.png', 'b.png', 'oversize.png'], eager: 3 }]);
  await flush();
  const cached = () => previews.snapshot('g')!.flatMap(row =>
    row.result && 'uri' in row.result ? [row.result.uri] : []);
  assert.deepEqual(cached(), ['a.png']);
  previews.viewport(PREVIEW_HEIGHT, PREVIEW_HEIGHT);
  await flush();
  assert.deepEqual(cached(), ['b.png']);
  previews.viewport(PREVIEW_HEIGHT, PREVIEW_HEIGHT);
  await flush();
  assert.deepEqual(calls, ['a.png', 'b.png', 'oversize.png', 'b.png']);
});

test('transient image failures retry once, cancel when hidden and leave permanent errors manual', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const calls: string[] = [];
  const previews = new ThreadPreviews(async ref => {
    calls.push(ref);
    throw new DaemonError('unavailable', ref === 'denied.png' ? 403 : 503);
  });
  const groups = [{ id: 'g', images: ['retry.png', 'denied.png'], eager: 2 }];
  previews.show(groups);
  await flush();
  t.mock.timers.tick(IMAGE_RETRY_MS);
  await flush();
  t.mock.timers.tick(IMAGE_RETRY_MS * 3);
  assert.deepEqual(calls, ['retry.png', 'denied.png', 'retry.png']);
  previews.pause();
  previews.show(groups);
  await flush();
  previews.pause();
  t.mock.timers.tick(IMAGE_RETRY_MS);
  assert.equal(calls.length, 5);
});

test('a saved tail is the first frame, survives a failed read, and merges later synced tails', async t => {
  let fail = true;
  const reader = new ThreadHistory(async () => {
    if (fail) throw new DaemonError('Could not reach the daemon.');
    return page(['2', '3'], 'c');
  }, 't', page(['1', '2'], 'b'));
  t.after(() => reader.pause());
  assert.deepEqual(reader.snapshot().page?.messages.map(message => message.id), ['1', '2']);
  await reader.start();
  assert.deepEqual(reader.snapshot().page?.messages.map(message => message.id), ['1', '2']);
  assert.match(reader.snapshot().error, /reach/);
  reader.receive(page(['2', '3'], 'c'));
  assert.deepEqual(reader.snapshot().page?.messages.map(message => message.id), ['1', '2', '3']);
  const { page: before } = reader.snapshot();
  reader.receive(null);
  fail = false;
  await reader.refresh();
  assert.equal(reader.snapshot().page, before);
  assert.equal(reader.snapshot().error, '');
});

test('a refresh or poll that began before a newer synced tail cannot overwrite it', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const reads: ((result: ThreadPage) => void)[] = [];
  const reader = new ThreadHistory(() => new Promise(resolve => { reads.push(resolve); }), 't', page(['1']));
  const ids = () => reader.snapshot().page?.messages.map(message => message.id);
  void reader.start();
  reader.receive(page(['1', '2']));
  reads[0](page(['1']));
  await flush();
  assert.deepEqual(ids(), ['1', '2']);
  assert.equal(reader.snapshot().busy, false);
  t.mock.timers.tick(THREAD_POLL_MS);
  assert.equal(reads.length, 2, 'polling continues after a dropped result');
  reader.receive(page(['1', '2', '3']));
  reads[1](page(['1', '2']));
  await flush();
  assert.deepEqual(ids(), ['1', '2', '3']);
  t.mock.timers.tick(THREAD_POLL_MS);
  reads[2](page(['1', '2', '3', '4']));
  await flush();
  assert.deepEqual(ids(), ['1', '2', '3', '4']);
  reader.pause();
});
