import assert from 'node:assert/strict';
import test from 'node:test';
import { createDaemonClient } from '../src/api/daemonClient';
import {
  budgetImageGroups, historyImages, imageGroups, managedUpload, mediaBasename, normalizeLocalMediaPath, threadImages,
  threadImageRoute,
} from '../src/api/threadImages';
import { V1_ROUTES } from '../src/generated/v1-client';
import type { T3Message } from '../src/generated/v1-threads';
import { ThreadHistory } from '../src/screens/threadHistory';
import { canSteer } from '../src/screens/threadOutbox';
import { ThreadPreviews } from '../src/screens/threadPreviews';

const connection = { serverUrl: 'https://orbis.example.org', token: 'a'.repeat(32), allowPrivateHttp: false };
const t3 = (id: string) => V1_ROUTES.getIntegrationsT3AttachmentsId.replace('{id}', id);
const local = (path: string) => V1_ROUTES.getMediaLocal + '?path=' + encodeURIComponent(path);
const response = (data: unknown) => ({ status: 200, ok: true, json: async () => data });
const png = { ...response(null), headers: new Headers({ 'Content-Type': 'image/png' }),
  arrayBuffer: async () => new Uint8Array([1]).buffer };

test('T3 Markdown in a prompt reply and saved history loads only via authenticated image reads', async () => {
  const content = '![view](' + t3('pic_1') + ')';
  const calls: string[] = [];
  const api = createDaemonClient(connection, async (url, init) => {
    if (init.method === 'POST') {
      assert.equal(url, connection.serverUrl + V1_ROUTES.postPrompt);
      assert.equal(JSON.parse(init.body!).prompt, content);
      return response({ ok: true, reply: content });
    }
    if (init.headers.Accept === 'application/json') {
      return response({ schema_version: 1, thread: { messages: [{ id: 'm', role: 'assistant', content,
        attachments: [{ type: 'image', id: 'pic_1' }, { type: 'image', id: 'next-2', url: 'https://example.org' }],
      }] } });
    }
    assert.equal(init.headers.Authorization, 'Bearer ' + connection.token);
    assert.equal(init.credentials, 'omit');
    assert.equal(init.redirect, 'error');
    calls.push(url);
    return png;
  });
  const latest = await api.sendPrompt('t', content);
  assert.equal(latest, content);
  assert.deepEqual(imageGroups([], latest)[0].images, [t3('pic_1')]);
  const messages = await api.fetchThread('t');
  const { images } = imageGroups(messages)[0];
  assert.deepEqual(images, [t3('pic_1'), t3('next-2')]);
  for (const ref of images) assert.equal(await api.fetchThreadImage(ref), 'data:image/png;base64,AQ==');
  assert.deepEqual(calls, images.map(path => connection.serverUrl + path));
});

test('an image-only history refresh retains uploads and filters structured T3 attachments', async () => {
  let id = 'before';
  const api = createDaemonClient(connection, async () => response({ schema_version: 1, thread: { messages: [
    { id: 'm', role: 'assistant', content: '', metadata: { upload_ids: ['att-a.png'], attachments: [
      null, { type: 'file', id: 'skip' }, { type: 'image', id: '../bad' }, { type: 'image', url: t3('ignored') },
      { type: 'image', id }, { type: 'image', id },
    ] } },
  ] } }));
  const history = new ThreadHistory(api.fetchThreadPage, 't');
  const upload = managedUpload('uploads/att-a.png');
  assert.ok(upload);
  const images = () => imageGroups(history.snapshot().page!.messages)[0].images;
  try {
    await history.start();
    assert.deepEqual(images(), [upload, t3('before')]);
    id = 'after';
    await history.refresh();
    assert.deepEqual(images(), [upload, t3('after')]);
  } finally { history.pause(); }
});

test('structured T3 messages keep up to the daemon limit even when the body is empty', () => {
  const attachments: T3Message['attachments'] = Array.from({ length: 17 }, (_, i) => ({
    type: 'image', id: 'pic_' + i, url: 'https://example.org/ignored.png',
    name: null, mime_type: null, size_bytes: null,
  }));
  const [group] = imageGroups([{ content: '', attachments }]);
  assert.deepEqual(group.images, attachments.slice(0, 16).map(item => t3(item.id)));
  assert.equal(group.eager, 8);
});

test('clipped message references show managed images and reject arbitrary hidden paths', async () => {
  const image_refs = [t3('photo'), local('media/report.png'), t3('photo'), 'https://example.org/x.png',
    'C:/private.png', local('C:/private.png'), local('media/../private.png'), t3('../outside')];
  const client = createDaemonClient(connection, async () => response({
    schema_version: 1, thread: { messages: [{ id: 'one', role: 'assistant', content: '', image_refs }] },
  }));
  const direct = imageGroups([{ content: '', image_refs }])[0].images;
  assert.deepEqual(direct, [t3('photo'), local('media/report.png')]);
  const history = await client.fetchThread('one');
  assert.deepEqual(imageGroups(history)[0].images, direct);
});

test('only exact T3 image destinations can start private reads', async () => {
  let calls = 0;
  const api = createDaemonClient(connection, async () => { calls++; return png; });
  const valid = t3('x'.repeat(256));
  assert.deepEqual(threadImages('Output folder: output\n![x](<' + valid + '>)'), [valid]);
  assert.deepEqual(threadImages('[view](' + valid + ')\n~~~\n![x](' + valid + ')\n~~~'), []);
  for (const value of [t3(''), t3('_x'), t3('a/b'), t3('a.png'), t3('a%2Fb'), t3('a?x'), t3('a#x'),
    t3('x'.repeat(257)), 'https://example.org' + valid, local(valid)]) {
    assert.deepEqual(threadImages('![x](' + value + ')'), [], value);
    await assert.rejects(api.fetchThreadImage(value), /Invalid image reference/);
  }
  assert.equal(calls, 0);
});

test('absolute filenames are literal while image URLs are decoded once', async () => {
  const calls: string[] = [];
  const api = createDaemonClient(connection, async url => { calls.push(url); return png; });
  for (const name of ['100% done.png', 'A&B.png']) {
    const path = 'C:/work/' + name;
    const raw = path.replaceAll('/', '\\');
    const text = 'See `' + raw + '`';
    assert.equal(canSteer(text), false);
    const file = 'file:///C:/work/' + encodeURIComponent(name);
    assert.deepEqual(threadImages('![x](C:/work/' + encodeURIComponent(name) + ')'), [path]);
    assert.deepEqual(threadImages('Output folder: C:/work\n![x](' + encodeURIComponent(name) + ')'), [path]);
    const refs = threadImages([text, '![x](' + file + ')', local(path)].join('\n'));
    assert.deepEqual(refs, [raw]);
    for (const ref of [raw, file, local(path)]) await api.fetchThreadImage(ref);
    assert.deepEqual(calls.splice(0), Array(3).fill(connection.serverUrl + local(path)));
  }
  for (const bad of ['file:///C:/bad%zz.png', 'workspace://root/bad%.png', local('C:/bad%2e.png'),
    V1_ROUTES.getMediaLocal + '?path=C:/A&B.png', 'C:/bad%2f../test.png']) {
    assert.equal(threadImageRoute(bad), null, bad);
  }
  assert.deepEqual(threadImages('![x](C:/work/100% done.png)'), []);
});

test('shared media path helpers and lightbox focus cache prioritize tapped images', async () => {
  assert.equal(normalizeLocalMediaPath('output/demo.mp4', { extensionRe: /\.mp4$/i }), 'output/demo.mp4');
  assert.equal(normalizeLocalMediaPath('output/../demo.mp4', { extensionRe: /\.mp4$/i }), null);
  assert.equal(normalizeLocalMediaPath('file:///C:/work/demo.mp4', { extensionRe: /\.mp4$/i }), null);
  assert.equal(mediaBasename('/v1/media/local?path=output%2Fchart%201.png'), 'chart 1.png');
  assert.equal(mediaBasename('C:\\work\\views\\shot.webp'), 'shot.webp');
  assert.equal(mediaBasename(t3('pic_42')), 'pic_42');

  const calls: string[] = [];
  let shouldFail = false;
  const previews = new ThreadPreviews(async ref => {
    calls.push(ref);
    if (shouldFail) throw new Error('boom');
    return 'data:image/png;base64,' + Buffer.from(ref).toString('base64');
  });
  const refs = Array.from({ length: 12 }, (_, idx) => 'output/' + idx + '.png');
  previews.show([{ id: 'm1', images: refs, eager: 1 }]);
  await new Promise<void>(resolve => setImmediate(resolve));
  assert.equal(previews.cachedUri(refs[11]), undefined);
  previews.focus(refs[11]);
  await new Promise<void>(resolve => setImmediate(resolve));
  assert.ok(previews.cachedUri(refs[11])?.startsWith('data:image/png;base64,'));
  assert.ok(calls.includes(refs[11]));
  shouldFail = true;
  previews.focus(refs[10]);
  await new Promise<void>(resolve => setImmediate(resolve));
  assert.deepEqual(previews.cachedResult(refs[10]), { failed: true });
  previews.focus(undefined);
  previews.pause();
});

test('the eager budget is recounted from saved history without touching it', () => {
  const messages = Array.from({ length: 10 }, (_, i) => ({ content: '![x](output/' + i + '.png)' }));
  const history = historyImages(messages);
  const before = structuredClone(history);
  for (const latest of [[], ['a', 'b'], Array.from({ length: 12 }, (_, i) => 'r' + i)]) {
    const groups = budgetImageGroups(history, latest);
    assert.equal(groups.length, 11);
    assert.equal(groups.at(-1)!.eager, Math.min(8, latest.length));
    assert.equal(groups.reduce((sum, group) => sum + group.eager, 0), 8);
    assert.equal(groups[0].images, history[0]);
  }
  assert.deepEqual(history, before);
  assert.deepEqual(imageGroups(messages, '![y](output/y.png)'),
    budgetImageGroups(history, threadImages('![y](output/y.png)')));
});
