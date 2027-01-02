import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import test from 'node:test';
import { type Connection, isPrivateIp, validateConnection, validateServerUrl } from '../src/api/connection';
import { createDaemonClient, DaemonError, type DaemonFetch } from '../src/api/daemonClient';
import { imageGroups, threadImages } from '../src/api/threadImages';
import { latestReply, PREVIEW_HEIGHT, ThreadPreviews } from '../src/screens/threadPreviews';
import { formatMemory, formatPercent, formatReset } from '../src/api/formatters';
import { approvalDraft, editDraft } from '../src/screens/consoleDrafts';
import { createLegacyConnectionStore } from '../src/storage/legacyConnection';

const tailnetOrigin = 'https://' + 'orbis.synthetic.ts.net';
const connection: Connection = {
  serverUrl: tailnetOrigin + '/', token: 'a'.repeat(32), allowPrivateHttp: false,
};
const status = { schema_version: 1, status: { meters: {
  claude: { five_hour: { pct: 0, resets_at_epoch: 200 } },
  codex: { stale: true, primary: { pct: 40 }, weekly: { pct: null } },
} } };
const response = (data: unknown, status = 200) =>
  ({ status, ok: status >= 200 && status < 300, json: async () => data });

test('push operations use authenticated JSON and reject a missing confirmation', async () => {
  const endpoint = 'https://push.example.org/topic';
  const calls: unknown[] = [];
  const api = createDaemonClient(connection, async (url, init) => {
    assert.equal(init.method, 'POST');
    assert.equal(init.headers.Authorization, 'Bearer ' + connection.token);
    assert.equal(init.headers['Content-Type'], 'application/json');
    calls.push([url, JSON.parse(init.body!)]);
    return response({ ok: calls.length <= 2 });
  });
  await api.registerPush(endpoint, 'private');
  await api.unregisterPush();
  assert.deepEqual(calls, [
    [tailnetOrigin + '/v1/push/register', { device_id: 'self', endpoint_url: endpoint, token: 'private' }],
    [tailnetOrigin + '/v1/push/unregister', { device_id: 'self' }],
  ]);
  await assert.rejects(api.unregisterPush());
});

test('thread history and prompt replies preserve the text and identify local raster references', async () => {
  const content = [
    'Check these images.',
    '![Attached image](/v1/uploads/att-one.png)',
    '- uploads/att-one.png',
    'Attached file: C:\\work\\my photo.JPG',
    'See [plot](workspace://demo/output/plot.webp) and `artifacts/chart.gif`.',
    '1. /v1/media/local?path=output%2Fview%201.png',
    '![second view](./output/view%201.png)',
    '```', 'output/example.png', '```',
    'output/readme.txt', 'https://example.org/file.jpg',
  ].join('\n');
  const message = { id: 'm1', role: 'assistant', content };
  const api = createDaemonClient(connection, async (_, init) => response(init.method === 'GET'
    ? { schema_version: 1, thread: { messages: [message] } }
    : { ok: true, reply: content }));
  const history = await api.fetchThread('main-console');
  const reply = await api.sendPrompt('main-console', 'Show me');
  assert.deepEqual(history, [message]);
  assert.equal(reply, content);
  for (const text of [history[0].content, reply]) {
    assert.deepEqual(threadImages(text), [
      '/v1/uploads/att-one.png', 'C:\\work\\my photo.JPG', 'workspace://demo/output/plot.webp',
      'artifacts/chart.gif', '/v1/media/local?path=output%2Fview%201.png',
    ]);
  }
});

test('the newest previews load first and folder context stays inside its message', () => {
  const first = ['**Output folder:**', '`C:/work/views/`', '- `front.png` (front)', '- back.png',
    '- ../other.png', '# Next section', 'ignored.png'].join('\n');
  const latest = Array.from({ length: 7 }, (_, i) => 'output/' + i + '.png').join('\n');
  const groups = imageGroups([{ content: first }, { content: 'back.png' }], latest);
  assert.deepEqual(groups[0], { images: ['C:/work/views/front.png', 'C:/work/views/back.png'], eager: 1 });
  assert.deepEqual(groups[1], { images: [], eager: 0 });
  assert.equal(groups[2].eager, 7);
  assert.deepEqual(threadImages('Output folder: https://example.org\nsecret.png'), []);
});

test('output directories qualify relative links, quotes, code spans and nested standalone paths', () => {
  const text = [
    'Output directory: `C:/work/views/`',
    'See ![front](front.png) and [back](<poses/back view.jpg>).',
    '- "detail/left.png"', "- 'detail/right.png'", 'Also `poses/side.gif` and "more/side.webp".',
    '- nested/deeper/file.png', './nested/latest.png', 'Attached file: next/one.png',
    '[absolute](/tmp/front.png)', '![saved](workspace://project/back.png)',
    '![upload](uploads/att-foo.png)', 'file:///C:/work/views/front.png',
    '# Other', 'ignored/file.png',
  ].join('\n');
  assert.deepEqual(threadImages(text), [
    'C:/work/views/front.png', 'C:/work/views/poses/back view.jpg', 'C:/work/views/detail/left.png',
    'C:/work/views/detail/right.png', 'C:/work/views/poses/side.gif', 'C:/work/views/more/side.webp',
    'C:/work/views/nested/deeper/file.png', 'C:/work/views/nested/latest.png', 'C:/work/views/next/one.png',
    '/tmp/front.png', 'workspace://project/back.png', 'uploads/att-foo.png',
  ]);
  assert.deepEqual(threadImages('Output folder: output/\nsubdir/image.png'), ['output/subdir/image.png']);
  assert.deepEqual(threadImages("Output folder: output\\run\n'one.png' and 'two.png'\noutput\\run\\one.png"),
    ['output\\run/one.png', 'output\\run/two.png']);
  assert.deepEqual(threadImages('[front](front.png)\nsubdir/image.png'), ['front.png']);
});

test('folder qualification cannot turn invalid destinations into local previews', () => {
  for (const value of [
    'https://example.org/remote.png', 'file://host/file.png', '//server/share/test.png',
    '\\\\host\\share\\test.png', '%2F%2Fhost/file.png', 'sub/%2e%2e/test.png', '../other.png',
    '/v1/grants/a.png', 'uploads/bad.png', 'bad%zz.png', 'bad%252e.png', 'a.png?next=b.png',
  ]) {
    const text = ['Output folder: output/run', value, '`' + value + '`', '"' + value + '"',
      '![view](' + value + ')'].join('\n');
    assert.deepEqual(threadImages(text), [], value);
  }
});

test('a generated filename containing an encoded percent reaches the daemon as a literal percent', async () => {
  const references = threadImages('Output folder: output/run\n![view](poses/100%25%20done.png)\nposes/100%25%20done.png');
  assert.deepEqual(references, ['output/run/poses/100%25%20done.png']);
  const api = createDaemonClient(connection, async url => {
    assert.equal(url, tailnetOrigin + '/v1/media/local?path=output%2Frun%2Fposes%2F100%25%20done.png');
    return { ...response(null), headers: new Headers({ 'Content-Type': 'image/png' }),
      arrayBuffer: async () => new Uint8Array([1]).buffer };
  });
  await api.fetchThreadImage(references[0]);
  await api.fetchThreadImage('/v1/media/local?path=output%2Frun%2Fposes%2F100%25%20done.png');
});

const flushImages = () => new Promise<void>(resolve => setImmediate(resolve));
const gallery = (id: string, count: number) => ({
  id, images: Array.from({ length: count }, (_, index) => id + '/' + index + '.png'), eager: Math.min(8, count),
});

test('a long gallery warms newest first, then loads every older window automatically and evicts distant bytes', async () => {
  const calls: string[] = [];
  const previews = new ThreadPreviews(async ref => { calls.push(ref); return ref; });
  const older = gallery('older', 50);
  const newest = gallery('newest', 12);
  previews.show([older, newest]);
  await flushImages();
  assert.deepEqual(calls, newest.images.slice(0, 8));
  previews.conversation(100);
  previews.layout(older.id, 'card', 70);
  previews.layout(older.id, 'images', 90);
  previews.layout(newest.id, 'card', 70 + 50 * PREVIEW_HEIGHT);
  previews.layout(newest.id, 'images', 90);
  for (let index = 0; index < 62; index += 2) {
    previews.viewport(260 + index * PREVIEW_HEIGHT, 2 * PREVIEW_HEIGHT);
    await flushImages();
    const group = index < 50 ? older : newest;
    const rows = previews.snapshot(group.id)!;
    assert.ok(rows.length <= 4);
    for (const row of rows) assert.deepEqual(row.result, { uri: row.reference });
    assert.ok(rows.some(row => row.index === (index < 50 ? index : index - 50)));
  }
  assert.equal(new Set(calls).size, 62);
  assert.equal(previews.snapshot(older.id), undefined);
  previews.viewport(260, PREVIEW_HEIGHT);
  await flushImages();
  assert.equal(calls.filter(ref => ref === older.images[0]).length, 2);
});

test('visible downloads preempt slow warmups and rapid scrolling cannot exceed three requests', async () => {
  const calls: { ref: string; signal: AbortSignal; finish: () => void }[] = [];
  const previews = new ThreadPreviews((ref, signal) => new Promise(resolve => {
    calls.push({ ref, signal: signal!, finish: () => resolve(ref) });
  }));
  const group = gallery('gallery', 100);
  previews.show([group]);
  previews.layout(group.id, 'card', 0);
  previews.layout(group.id, 'images', 0);
  for (let i = 20; i < 80; i++) previews.viewport(i * PREVIEW_HEIGHT, 2 * PREVIEW_HEIGHT);
  assert.equal(calls.length, 3);
  assert.ok(calls.every(call => call.signal.aborted));
  calls.forEach(call => call.finish());
  await flushImages();
  assert.deepEqual(calls.slice(3).map(call => call.ref), [group.images[79], group.images[80], group.images[78]]);
  previews.pause();
  assert.ok(calls.every(call => call.signal.aborted));
  calls.slice(3).forEach(call => call.finish());
  await flushImages();
  assert.equal(calls.length, 6);
  assert.equal(previews.snapshot(group.id), undefined);
});

test('one stalled image does not block siblings, fetch and decode failures retry independently', async () => {
  const group = gallery('retry', 8);
  const calls: string[] = [];
  let finish!: (value: string) => void;
  const previews = new ThreadPreviews(async ref => {
    calls.push(ref);
    if (ref === group.images[0]) return new Promise<string>(resolve => { finish = resolve; });
    if (ref === group.images[1] && calls.length === 2) throw new Error('failed');
    return ref;
  });
  previews.layout(group.id, 'card', 0);
  previews.layout(group.id, 'images', 0);
  previews.viewport(0, 3 * PREVIEW_HEIGHT);
  previews.show([group]);
  await flushImages();
  assert.deepEqual(calls, group.images);
  const result = (index: number) => previews.snapshot(group.id)![index].result;
  assert.equal(result(0), undefined);
  assert.deepEqual(result(1), { failed: true });
  const decoded = result(2)!;
  previews.decodeFailed(group.images[2], decoded);
  assert.deepEqual(result(2), { failed: true });
  previews.retry(group.images[1]);
  previews.retry(group.images[2]);
  finish('slow');
  await flushImages();
  previews.decodeFailed(group.images[2], decoded);
  assert.deepEqual(result(0), { uri: 'slow' });
  assert.deepEqual(result(1), { uri: group.images[1] });
  assert.deepEqual(result(2), { uri: group.images[2] });
  assert.equal(calls.length, 10);
});

test('reply promotion reuses its request, switching hosts or threads discards late results for the same path', async () => {
  const group = gallery('same', 1);
  let calls = 0;
  let finish!: (value: string) => void;
  const previous = new ThreadPreviews(() => new Promise(resolve => { calls++; finish = resolve; }));
  previous.show([{ ...group, id: 'latest' }]);
  previous.show([group]);
  assert.equal(calls, 1);
  previous.pause();
  const current = new ThreadPreviews(async () => 'new');
  current.layout(group.id, 'card', 0);
  current.layout(group.id, 'images', 0);
  current.viewport(0, PREVIEW_HEIGHT);
  current.show([group]);
  await flushImages();
  finish('stale');
  await flushImages();
  assert.equal(previous.snapshot(group.id), undefined);
  assert.deepEqual(current.snapshot(group.id)![0].result, { uri: 'new' });
});

test('a new reply refreshes a reused output path but the same reply and managed upload stay cached', async () => {
  const path = 'output/demo.png';
  const first = { id: 'message:1', images: [path, '/v1/uploads/att-1.png'], eager: 2 };
  const second = { ...first, id: 'message:2' };
  const calls: string[] = [];
  const previews = new ThreadPreviews(async ref => { calls.push(ref); return 'bytes-' + calls.length; });
  previews.show([first]);
  await flushImages();
  previews.show([{ ...first }]);
  previews.layout(second.id, 'card', 0);
  previews.layout(second.id, 'images', 0);
  previews.viewport(0, PREVIEW_HEIGHT);
  previews.show([first, second]);
  assert.equal(previews.snapshot(second.id)![0].result, undefined);
  await flushImages();
  assert.deepEqual(previews.snapshot(second.id)![0].result, { uri: 'bytes-3' });
  previews.show([first, second, { ...second, id: 'latest' }]);
  await flushImages();
  const third = { ...second, id: 'message:3' };
  previews.show([first, second, third]);
  await flushImages();
  assert.deepEqual(calls, [path, '/v1/uploads/att-1.png', path, path]);
});

test('identical prompt replies stay distinct until a new assistant message arrives', () => {
  const old = { id: '1', role: 'assistant', content: 'output/demo.png' };
  const pending = { previousId: old.id, content: old.content };
  assert.equal(latestReply(pending, old), pending.content);
  assert.equal(latestReply(pending, { ...old, id: '2', role: 'user' }), pending.content);
  assert.equal(latestReply(pending, { ...old, id: '3' }), undefined);
});

test('a saved reply with different text and the same image is not a promotion', async () => {
  const latest = { id: 'latest', images: ['output/demo.png'], eager: 1, content: 'First: `output/demo.png`' };
  const saved = { ...latest, id: 'message:2', content: 'Second: `output/demo.png`' };
  let calls = 0;
  const previews = new ThreadPreviews(async () => String(++calls));
  previews.show([latest]);
  await flushImages();
  previews.show([saved]);
  await flushImages();
  assert.equal(calls, 2);
});

test('superseded downloads retain their slots and cannot overwrite promoted reply bytes', async () => {
  const calls: { signal?: AbortSignal; finish: (uri: string) => void }[] = [];
  const previews = new ThreadPreviews((_, signal) => new Promise(finish => calls.push({ signal, finish })));
  const old = gallery('output', 3);
  const latest = { ...old, id: 'latest' };
  const saved = { ...old, id: 'message:2' };
  previews.show([old]);
  previews.show([old, latest]);
  assert.equal(calls.length, 3);
  assert.ok(calls.every(call => call.signal?.aborted));
  calls[0].finish('obsolete');
  await flushImages();
  assert.equal(calls.length, 4);
  previews.show([old, saved]);
  previews.layout(saved.id, 'card', 0);
  previews.layout(saved.id, 'images', 0);
  previews.viewport(0, 3 * PREVIEW_HEIGHT);
  assert.equal(previews.snapshot(saved.id)![0].result, undefined);
  calls.slice(1, 3).forEach(call => call.finish('obsolete'));
  await flushImages();
  assert.equal(calls.length, 6);
  assert.ok(calls.slice(3).every(call => !call.signal?.aborted));
  calls.slice(3).forEach(call => call.finish('fresh'));
  await flushImages();
  assert.deepEqual(previews.snapshot(saved.id)!.map(row => row.result), Array(3).fill({ uri: 'fresh' }));
});

test('returning to the same console during cancellation reloads visible rows without stale bytes', async () => {
  const group = gallery('return', 1);
  const pending: Array<(uri: string) => void> = [];
  const previews = new ThreadPreviews(() => new Promise(resolve => pending.push(resolve)));
  previews.layout(group.id, 'card', 0);
  previews.layout(group.id, 'images', 0);
  previews.viewport(0, PREVIEW_HEIGHT);
  previews.show([group]);
  previews.pause();
  previews.show([group]);
  pending[0]('old');
  await flushImages();
  assert.equal(previews.snapshot(group.id)![0].result, undefined);
  assert.equal(pending.length, 2);
  pending[1]('fresh');
  await flushImages();
  assert.deepEqual(previews.snapshot(group.id)![0].result, { uri: 'fresh' });
});

test('a cancelled image cannot start transport or return data from a late response body', async () => {
  const controller = new AbortController();
  let calls = 0;
  const api = createDaemonClient(connection, async () => {
    calls++;
    return { ...response(null), headers: new Headers({ 'Content-Type': 'image/png' }),
      arrayBuffer: async () => { controller.abort(); return new ArrayBuffer(4); } };
  });
  await assert.rejects(api.fetchThreadImage('output/file.png', controller.signal), /cancelled/);
  await assert.rejects(api.fetchThreadImage('output/file.png', controller.signal), /cancelled/);
  assert.equal(calls, 1);
});

test('image requests are scoped to the daemon and expose only raster bytes to the renderer', async () => {
  const bytes = Uint8Array.from({ length: 13001 }, (_, i) => i % 256);
  const routes = [
    ['/v1/uploads/att-42.png', '/v1/uploads/att-42.png'],
    ['file:///C:/demo/img%201.jpg', 'C:/demo/img 1.jpg'],
    ['%USERPROFILE%\\demo\\a.png', '%USERPROFILE%/demo/a.png'],
    ['workspace://demo/image.webp', 'workspace://demo/image.webp'],
    ['/v1/media/local?path=output%2Ftest+1.png', 'output/test 1.png'],
  ];
  for (const [reference, resolved] of routes) {
    const api = createDaemonClient(connection, async (url, init) => {
      assert.equal(url, tailnetOrigin + '/v1/media/local?path=' + encodeURIComponent(resolved));
      assert.equal(init.headers.Authorization, 'Bearer ' + connection.token);
      assert.equal(init.method, 'GET');
      assert.equal(init.credentials, 'omit');
      assert.equal(init.redirect, 'error');
      return { ...response(null), headers: new Headers({ 'Content-Type': 'image/png; charset=binary' }),
        arrayBuffer: async () => bytes.buffer };
    });
    assert.equal(await api.fetchThreadImage(reference), 'data:image/png;base64,' + Buffer.from(bytes).toString('base64'));
  }
});

test('unsupported URLs, non-images, traversal and malformed paths never reach transport', async () => {
  let calls = 0;
  const api = createDaemonClient(connection, async () => { calls++; return response(null); });
  for (const value of [
    'https://example.org/file.jpg', 'data:image/png;base64,abc', 'file://host/a.png',
    '//host/abc.png', '\\\\host\\share\\x.png', '/v1/uploads/bad.png', 'uploads/att-../test.jpg',
    '/v1/grants/a.png', 'scratch/a.svg', 'output/../foo.jpeg', 'workspace://repo/%2e%2e/foo.png',
    '/v1/media/local?path=output%2Fx.png&token=fake.png', 'output/test%00.jpg', 'output/\ud800.png',
    'output/file.jpg?url=other.png', 'file:///bad%zz.png', 'output/image%252e.png',
  ]) {
    assert.deepEqual(threadImages('![test](' + value + ')'), [], value);
    await assert.rejects(api.fetchThreadImage(value), /Invalid image reference/);
  }
  assert.equal(calls, 0);
});

test('invalid image responses and interrupted requests stay isolated from text', async () => {
  for (const [type, length] of [['text/html', '50'], ['image/svg+xml', '200'], ['image/jpeg', '16000000']]) {
    const api = createDaemonClient(connection, async () => ({
      ...response(null), headers: new Headers({ 'Content-Type': type, 'Content-Length': length }),
      arrayBuffer: async () => new ArrayBuffer(1),
    }));
    await assert.rejects(api.fetchThreadImage('output/file.png'), /unexpected response/);
  }
  const denied = createDaemonClient(connection, async () => response(null, 403));
  await assert.rejects(denied.fetchThreadImage('output/file.png'), /HTTP 403/);
  const controller = new AbortController();
  let cancelled = false;
  const pending = createDaemonClient(connection, async (_, init) => ({
    ...response(null), headers: new Headers({ 'Content-Type': 'image/png' }),
    arrayBuffer: () => new Promise<ArrayBuffer>((_, reject) => {
      init.signal.addEventListener('abort', () => { cancelled = true; reject(new Error('aborted')); });
    }),
  }), 100);
  const request = pending.fetchThreadImage('output/file.png', controller.signal);
  await Promise.resolve();
  controller.abort();
  await assert.rejects(request, DaemonError);
  assert.equal(cancelled, true);
});

test('server URL accepts HTTPS, loopback, and opted-in private addresses', () => {
  assert.equal(validateServerUrl(connection.serverUrl), tailnetOrigin);
  assert.equal(validateServerUrl('http://localhost:7777///'), 'http://localhost:7777');
  assert.equal(validateServerUrl('http://127.0.0.1:7777'), 'http://127.0.0.1:7777');
  for (const host of ['192.168.1.1', '10.0.0.1', '172.31.0.1', '100.64.0.1', '100.127.255.255']) {
    assert.throws(() => validateServerUrl('http://' + host));
    assert.equal(validateServerUrl('http://' + host, true), 'http://' + host);
  }
});

test('private HTTP covers Tailscale and ULA IPv6 literals and refuses other IPv6', () => {
  for (const host of ['[fd7a:115c:a1e0::1]', '[fc00::1]', '[fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]']) {
    const url = 'http://' + host + ':39280';
    assert.equal(validateServerUrl(url, true), url);
    assert.throws(() => validateServerUrl(url), /private or Tailscale/);
  }
  for (const host of ['[2001:4860:4860::8888]', '[fe80::1]', '[fec0::1]', '[fbff::1]', '[fe00::1]', '[::]',
    '[::ffff:10.0.0.1]']) assert.throws(() => validateServerUrl('http://' + host, true), host);
  for (const host of ['::1', '[::1]', 'fd00::', 'FD7A:115C:A1E0::1', '[fd00:1:2:3:4:5:6:7]']) {
    assert.equal(isPrivateIp(host), true, host);
  }
  for (const host of ['', 'fd00', 'fd00:::1', 'fd00::1::2', 'fd00:1:2:3:4:5:6', 'fd00:1:2:3:4:5:6:7:8',
    'fd00:1:2:3::4:5:6:7', 'fd00::g', 'fd00::12345', 'fd00::1%wlan0', '::2', '2001:db8::1']) {
    assert.equal(isPrivateIp(host), false, host);
  }
});

test('server URL and token validation deny ambiguous and unsafe inputs', () => {
  for (const url of [
    'http://example.org', 'http://100.63.0.1', 'http://100.128.0.1', 'http://172.32.0.1',
    'http://' + 'machine.synthetic.ts.net', 'http://127.1', 'http://2130706433', 'http://127.0.0.01',
    'https://user:password@host', 'https://@host', 'https://host/path', 'https://host?',
    'https://host/#', 'https://host\\path', 'https://host:0', 'https://host:99999',
    'file:///abc', 'https://bad_host', 'https://host\n.example',
  ]) assert.throws(() => validateServerUrl(url, true), url);
  for (const token of ['', 'a'.repeat(31), 'a'.repeat(257), connection.token + '\n',
    'a=' + connection.token, '='.repeat(32)]) {
    assert.throws(() => validateConnection({ ...connection, token }), /valid daemon bearer token/);
  }
});

test('missing and non-finite readings are unknown, while measured zero is zero', () => {
  for (const value of [null, undefined, NaN, Infinity, -Infinity, '0']) {
    assert.equal(formatPercent(value), '—');
    assert.equal(formatMemory(value), '—');
    assert.equal(formatReset(value, 0), '—');
  }
  assert.equal(formatPercent(0), '0%');
  assert.equal(formatReset(120, 0), '2m');
  assert.equal(formatReset(120, 120_000), 'Reset time passed');
});

test('status request authenticates and preserves zero and unknown meters', async () => {
  const api = createDaemonClient(connection, async (url, init) => {
    assert.equal(url, tailnetOrigin + '/v1/status');
    assert.equal(init.headers.Authorization, 'Bearer ' + connection.token);
    assert.equal(init.headers.Accept, 'application/json');
    assert.equal(init.method, 'GET');
    assert.equal(init.credentials, 'omit');
    assert.equal(init.redirect, 'error');
    return response(status);
  });
  assert.deepEqual(await api.fetchStatus(), [
    { provider: 'claude', windows: [{ label: '5-hour', percent: 0, resetsAt: 200 }] },
    { provider: 'codex', windows: [
      { label: 'Primary', percent: null, resetsAt: null },
      { label: 'Weekly', percent: null, resetsAt: null },
    ] },
  ]);
});

test('typed route parsers and write payloads match the daemon', async () => {
  const verified = { schema_version: 1, status: 'verified', content: '# Grants', sha256: 'b'.repeat(64) };
  const transport: DaemonFetch = async (url, init) => {
    const path = new URL(url).pathname;
    switch (path) {
      case '/v1/threads':
        return response({ schema_version: 1, threads: [{ id: 'main-console', title: 'Console', provider: 'codex' }] });
      case '/v1/threads/main-console':
        return response({ schema_version: 1, thread: { messages: [{ id: 'm1', role: 'user', content: 'Hello' }] } });
      case '/v1/telemetry/resources':
        return response({ schema_version: 1, samples: [{ sampled_at_ms: 10 }, { sampled_at_ms: 11, cpu_percent: 0 }] });
      case '/v1/delegation/balance':
        return response({ schema_version: 1, nodes: [
          { node_id: 'local', reachable: true, cpu_pct: 0, ram_pct: 41, active_heavy_jobs: 0, capabilities: ['os:windows'] },
          { node_id: 'peer', reachable: false, active_heavy_jobs: 0, capabilities: [] },
        ] });
      case '/v1/grants':
        if (init.method === 'GET') return response({ schema_version: 1, status: 'tampered', content: null, sha256: null });
        assert.equal(init.method, 'PUT');
        assert.equal(init.headers['Content-Type'], 'application/json');
        assert.deepEqual(JSON.parse(init.body!), { content: '# Grants', expected_sha256: verified.sha256 });
        return response(verified);
      case '/v1/prompt':
        assert.equal(init.method, 'POST');
        assert.deepEqual(JSON.parse(init.body!), {
          prompt: 'Hello', thread_id: 'main-console', record_in_thread: true, clarify: false,
        });
        return response({ ok: true, reply: 'Hello back', thread_id: 'main-console' });
      default: throw new Error('Unexpected request');
    }
  };
  const api = createDaemonClient(connection, transport);
  assert.equal((await api.fetchThreads())[0].id, 'main-console');
  assert.deepEqual(await api.fetchThread('main-console'), [{ id: 'm1', role: 'user', content: 'Hello' }]);
  assert.deepEqual(await api.fetchResources(), { sampledAt: 11, cpu: 0, ramBytes: null });
  assert.deepEqual(await api.fetchDelegationBalance(), [
    { id: 'local', reachable: true, cpu: 0, ram: 41, jobs: 0, capabilities: ['os:windows'] },
    { id: 'peer', reachable: false, cpu: null, ram: null, jobs: null, capabilities: null },
  ]);
  assert.deepEqual(await api.fetchGrants(), { status: 'tampered', content: null, sha256: null });
  assert.equal((await api.saveGrants('# Grants', verified.sha256)).sha256, verified.sha256);
  assert.equal(await api.sendPrompt('main-console', 'Hello'), 'Hello back');
});

test('HTTP errors are explicit and malformed or incompatible response envelopes fail closed', async () => {
  for (const code of [401, 503]) {
    const api = createDaemonClient(connection, async () => response(null, code));
    await assert.rejects(api.fetchStatus(), error => error instanceof DaemonError && error.status === code);
  }
  for (const value of [null, { schema_version: 2, status: {} }, { schema_version: 1, status: [] }]) {
    const api = createDaemonClient(connection, async () => response(value));
    await assert.rejects(api.fetchStatus(), /unexpected response/);
  }
  const api = createDaemonClient(connection, async () => { throw new Error(connection.token); });
  await assert.rejects(api.fetchStatus(), { message: 'Could not reach the daemon. Check the server address and network.' });
});

test('timeout aborts transport even when a response body never finishes', async () => {
  let signal: AbortSignal | undefined;
  const api = createDaemonClient(connection, async (_, init) => {
    signal = init.signal;
    return { status: 200, ok: true, json: () => new Promise(() => {}) };
  }, 10);
  await assert.rejects(api.fetchStatus(), /too long/);
  assert.equal(signal?.aborted, true);
});

test('secure connection record saves, loads, rejects invalid data, and clears atomically', async () => {
  const values = new Map<string, string>();
  const store = createLegacyConnectionStore({
    getItemAsync: async key => values.get(key) ?? null,
    setItemAsync: async (key, value) => { values.set(key, value); },
    deleteItemAsync: async key => { values.delete(key); },
  });
  assert.equal(await store.load(), null);
  await store.save(connection);
  const normalized = { ...connection, serverUrl: tailnetOrigin };
  assert.deepEqual(await store.load(), normalized);
  await assert.rejects(store.save({ ...connection, token: '' }));
  assert.deepEqual(await store.load(), normalized);
  const key = [...values.keys()][0];
  values.set(key, JSON.stringify({ ...connection, serverUrl: 'http://public.example', allowPrivateHttp: 'true' }));
  await assert.rejects(store.load(), /saved connection is invalid/);
  await store.clear();
  assert.equal(await store.load(), null);
});

test('secure connection store forwards device-only keychain options and app config enforces ATS/no-backup', async () => {
  const seen: Array<{ op: string; key: string; options: unknown }> = [];
  const values = new Map<string, string>();
  const opts = { keychainAccessible: 5 };
  const store = createLegacyConnectionStore({
    getItemAsync: async (key, options) => { seen.push({ op: 'get', key, options }); return values.get(key) ?? null; },
    setItemAsync: async (key, value, options) => { seen.push({ op: 'set', key, options }); values.set(key, value); },
    deleteItemAsync: async (key, options) => { seen.push({ op: 'del', key, options }); values.delete(key); },
  }, opts);
  await store.save(connection);
  await store.load();
  await store.clear();
  assert.deepEqual(seen, [
    { op: 'set', key: 'orbis.connection.v2', options: opts },
    { op: 'del', key: 'orbis.connection.v1', options: opts },
    { op: 'get', key: 'orbis.connection.v2', options: opts },
    { op: 'del', key: 'orbis.connection.v1', options: opts },
    { op: 'del', key: 'orbis.connection.v2', options: opts },
    { op: 'del', key: 'orbis.connection.v1', options: opts },
  ]);

  const appJson = JSON.parse(readFileSync(resolve(__dirname, '../app.json'), 'utf8')) as {
    expo: {
      android: { allowBackup?: boolean };
      ios: { infoPlist: { NSAppTransportSecurity: Record<string, unknown> } };
    };
  };
  assert.equal(appJson.expo.android.allowBackup, false);
  const ats = appJson.expo.ios.infoPlist.NSAppTransportSecurity;
  assert.equal(ats.NSAllowsLocalNetworking, true);
  assert.equal(ats.NSAllowsArbitraryLoads, undefined);

  const appTsx = readFileSync(resolve(__dirname, '../src/App.tsx'), 'utf8');
  assert.match(appTsx, /keychainAccessible:\s*SecureStore\.WHEN_UNLOCKED_THIS_DEVICE_ONLY/);
  assert.match(appTsx, /createConnectionStore\(SecureStore,\s*KEYCHAIN_OPTIONS\)/);
});

test('secure connection store migrates legacy v1 key to v2 with options and clear deletes both keys', async () => {
  const normalized = { ...connection, serverUrl: tailnetOrigin };
  const values = new Map<string, string>([['orbis.connection.v1', JSON.stringify(connection)]]);
  const ops: Array<{ op: string; key: string; options: unknown }> = [];
  const opts = { keychainAccessible: 5 };
  const store = createLegacyConnectionStore({
    getItemAsync: async (key, options) => { ops.push({ op: 'get', key, options }); return values.get(key) ?? null; },
    setItemAsync: async (key, value, options) => { ops.push({ op: 'set', key, options }); values.set(key, value); },
    deleteItemAsync: async (key, options) => { ops.push({ op: 'del', key, options }); values.delete(key); },
  }, opts);

  assert.deepEqual(await store.load(), normalized);
  assert.deepEqual(ops, [
    { op: 'get', key: 'orbis.connection.v2', options: opts },
    { op: 'get', key: 'orbis.connection.v1', options: opts },
    { op: 'set', key: 'orbis.connection.v2', options: opts },
    { op: 'del', key: 'orbis.connection.v1', options: opts },
  ]);
  assert.equal(values.has('orbis.connection.v1'), false);
  assert.deepEqual(JSON.parse(values.get('orbis.connection.v2')!), normalized);

  // Re-seed v1 alongside v2 to verify clear() removes both keys.
  values.set('orbis.connection.v1', JSON.stringify(connection));
  await store.clear();
  assert.equal(values.has('orbis.connection.v2'), false);
  assert.equal(values.has('orbis.connection.v1'), false);
});

test('sendPrompt uses stored routing for ordinary and role threads and surfaces executor errors', async () => {
  const seen: Record<string, unknown>[] = [];
  const api = createDaemonClient(connection, async (url, init) => {
    assert.equal(new URL(url).pathname, '/v1/prompt');
    const body = JSON.parse(init.body!) as Record<string, unknown>;
    seen.push(body);
    if (body.prompt === 'fail-exec') {
      return response({ ok: false, error: { code: 'executor_unavailable' } });
    }
    return response({ ok: true, reply: 'Logged reply' });
  });
  assert.equal(await api.sendPrompt('thr_chat_1', 'Hi', { role: null }), 'Logged reply');
  assert.deepEqual(seen[0], { prompt: 'Hi', thread_id: 'thr_chat_1', record_in_thread: true, clarify: false });
  assert.equal(await api.sendPrompt('proj_feed_1', 'Update', { role: 'project_feed' }), 'Logged reply');
  assert.deepEqual(seen[1], { prompt: 'Update', thread_id: 'proj_feed_1', record_in_thread: true, clarify: false });
  await assert.rejects(
    api.sendPrompt('thr_chat_1', 'fail-exec'),
    error => error instanceof DaemonError && /No prompt executor/.test(error.message),
  );
});

test('backlog quick-view, approve, and close match canonical /v1/backlog routes for an unkeyed todo', async () => {
  let called = 0;
  const api = createDaemonClient(connection, async (url, init) => {
    called += 1;
    const parsed = new URL(url);
    if (parsed.pathname === '/v1/backlog' && init.method === 'GET') {
      assert.equal(parsed.searchParams.get('limit'), '20');
      return response({
        items: [{
          id: 'BL-0001', repo: 'org/orbis', title: 'Ship console parity',
          priority: 'P1', status: 'todo', branch: null, pr_number: null, notes: null,
        }],
        counts: { total: 1 },
      });
    }
    if (parsed.pathname === '/v1/backlog' && init.method === 'POST') {
      assert.deepEqual(JSON.parse(init.body!), {
        id: 'BL-0001', action: 'approve',
      });
      return response({ ok: true, id: 'BL-0001' });
    }
    if (parsed.pathname === '/v1/backlog/BL-0001/close' && init.method === 'POST') {
      const payload = JSON.parse(init.body!) as { status: string; receipt: { kind: string; note: string } };
      assert.equal(payload.status, 'dropped');
      assert.equal(payload.receipt.kind, 'dropped_by_owner');
      assert.equal(payload.receipt.note, 'Superseded');
      return response({ ok: true, id: 'BL-0001' });
    }
    throw new Error('Unexpected backlog request: ' + parsed.pathname);
  });

  const snapshot = await api.fetchBacklog();
  assert.equal(snapshot.total, 1);
  assert.equal(snapshot.items[0].id, 'BL-0001');
  assert.deepEqual(await api.approveBacklogItem(snapshot.items[0].id), { id: 'BL-0001' });
  assert.deepEqual(await api.closeBacklogItem('BL-0001', 'Superseded'), { id: 'BL-0001' });

  assert.equal(called, 3);
});

test('duplicate approval and stale or terminal items surface 409 without retrying', async () => {
  const ids: string[] = [];
  const api = createDaemonClient(connection, async (url, init) => {
    assert.equal(new URL(url).pathname, '/v1/backlog');
    assert.equal(init.method, 'POST');
    const body = JSON.parse(init.body!);
    assert.deepEqual(body, { id: body.id, action: 'approve' });
    ids.push(body.id);
    return ids.length === 1
      ? response({ ok: true, id: body.id })
      : response({ error: 'backlog_conflict' }, 409);
  });

  await api.approveBacklogItem('BL-0001');
  for (const id of ['BL-0001', 'BL-0002', 'BL-0003']) {
    await assert.rejects(api.approveBacklogItem(id), error =>
      error instanceof DaemonError && error.status === 409 && error.code === 'backlog_conflict');
  }
  assert.deepEqual(ids, ['BL-0001', 'BL-0001', 'BL-0002', 'BL-0003']);
});

test('schedules status and run-now preserve unknown counts and real error codes', async () => {
  const api = createDaemonClient(connection, async (url, init) => {
    const parsed = new URL(url);
    if (parsed.pathname === '/v1/schedules' && init.method === 'GET') {
      assert.equal(parsed.searchParams.get('compact'), '1');
      return response({
        schema_version: 1,
        compact: true,
        schedules: [{
          id: 'sched_1', name: 'Morning digest', status: 'active',
          run_count: 0, next_run_at_ms: null, last_run_at_ms: null, last_outcome: null,
        }],
        counts: { total: 1, active: 1 },
        scheduler: { mode: 'executing', executes: true, degraded: false, reason: null },
      });
    }
    if (parsed.pathname === '/v1/schedules/sched_1/run' && init.method === 'POST') {
      assert.deepEqual(JSON.parse(init.body!), {});
      return response({ schema_version: 1, queued: true, schedule: { id: 'sched_1' } }, 202);
    }
    if (parsed.pathname === '/v1/schedules/sched_busy/run' && init.method === 'POST') {
      return response({ error: { code: 'schedule_run_backlog_full' } }, 429);
    }
    throw new Error('Unexpected schedules request: ' + parsed.pathname);
  });

  const snapshot = await api.fetchSchedules();
  assert.equal(snapshot.total, 1);
  assert.equal(snapshot.active, 1);
  assert.equal(snapshot.schedules[0].runCount, 0);
  assert.equal(snapshot.scheduler.executes, true);
  assert.deepEqual(await api.runSchedule('sched_1'), { id: 'sched_1', queued: true });
  await assert.rejects(
    api.runSchedule('sched_busy'),
    error => error instanceof DaemonError && error.status === 429 && /queue is full/.test(error.message),
  );
});

test('approval refuses to report success when the daemon returns another ID', async () => {
  const api = createDaemonClient(connection, async () => response({ ok: true, id: 'BL-0002' }));
  await assert.rejects(api.approveBacklogItem('BL-0001'),
    error => error instanceof DaemonError && /BL-0002 instead of BL-0001/.test(error.message));
});

test('thread drafts survive switching, console approval and clearing a sent prompt', () => {
  const threads = [{ id: 'chat' }, { id: 'main-console' }];
  const item = { id: 'BL-0001', repo: 'org/orbis', title: 'Fix' };
  const drafts = editDraft(new Map(), 'chat', 'private draft');
  assert.equal(drafts.get('main-console'), undefined);
  assert.match(approvalDraft(drafts, [threads[0]], item).error ?? '', /unavailable/);
  const draft = approvalDraft(drafts, threads, item);
  assert.equal(draft.target, 'main-console');
  assert.equal(draft.text, 'Approve backlog item BL-0001 (org/orbis): Fix');
  const prepared = editDraft(drafts, draft.target, draft.text);
  const blocked = approvalDraft(prepared, threads, { ...item, id: 'BL-0002' });
  assert.equal(blocked.text, undefined);
  assert.match(blocked.error ?? '', /clear/);
  assert.equal(prepared.get('main-console'), draft.text);
  const sent = editDraft(prepared, 'main-console', '');
  assert.equal(sent.has('main-console'), false);
  assert.equal(sent.get('chat'), 'private draft');
});

test('prompt HTTP failures preserve daemon codes and safely fall back without JSON', async () => {
  for (const [status, code, message] of [
    [503, 'prompt_executor_unavailable', /No prompt executor/],
    [503, 'executor_unavailable', /No prompt executor/],
    [409, 'thread_prompt_already_running', /already running/],
    [409, 'other_conflict', /conflicted/],
  ] as const) {
    const error = code === 'executor_unavailable' ? code : { code };
    const api = createDaemonClient(connection, async () => response({ error }, status));
    await assert.rejects(api.sendPrompt('chat', 'Hello'), failure =>
      failure instanceof DaemonError && failure.status === status && failure.code === code
      && message.test(failure.message));
  }
  const api = createDaemonClient(connection, async () => ({
    ...response(null, 503), json: async () => { throw new SyntaxError(); },
  }));
  await assert.rejects(api.sendPrompt('chat', 'Hello'), /temporarily unavailable/);
});

test('literal ports, IPv6 loopback and partial legacy clear', async () => {
  for (const url of ['https://example.com:00080', 'http://localhost:080', 'https://example.com:0443']) {
    assert.throws(() => validateServerUrl(url));
  }
  assert.equal(validateServerUrl('http://[::1]:8080'), 'http://[::1]:8080');
  const removed: string[] = [];
  const store = createLegacyConnectionStore({
    async getItemAsync() { return null; }, async setItemAsync() {},
    async deleteItemAsync(key) {
      removed.push(key);
      if (key.endsWith('v2')) throw new Error('locked');
    },
  });
  await assert.rejects(store.clear(), /locked/);
  assert.deepEqual(removed, ['orbis.connection.v2', 'orbis.connection.v1']);
});
