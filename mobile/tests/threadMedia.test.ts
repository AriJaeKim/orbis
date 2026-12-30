import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { createDaemonClient, DaemonError } from '../src/api/daemonClient';
import { UNKNOWN } from '../src/api/formatters';
import {
  buildWebThreadUrl, extractMessageRichMedia, formatByteSize, formatDurationMs, formatPrettyJson,
  isSafeExternalUrl, MAX_CSV_COLS, MAX_CSV_ROWS, mediaRefusalMessage, normalizeAttachmentPath,
  normalizeHtmlPath, parseCsvTable, parseDiffLines, parseDocumentPath, parseMarkdownBlocks,
  prepareInlineHtmlCandidate,
} from '../src/api/threadMedia';
import { V1_ROUTES } from '../src/generated/v1-client';

const TOKEN = 'b'.repeat(32);
const connection = { serverUrl: 'https://orbis.example.org', token: TOKEN, allowPrivateHttp: false };
const jsonResponse = (data: unknown, status = 200) => ({
  status,
  ok: status >= 200 && status < 300,
  json: async () => data,
});

test('extracts video, audio, PDF, SVG, HTML, and workspace artifacts with folder context and upload metadata', () => {
  const content = [
    'Output folder: `output/demo`',
    '- [Clip](walkthrough.mp4)',
    '- `voice.mp3`',
    '- Attached file: summary.pdf',
    '- `diagram.svg`',
    '- [Live view](report.html)',
    '# Artifacts',
    '- [Guide](workspace://docs/guide.md#L12-L20)',
    '- [Metrics](reports/table.csv)',
    '- [Config](C:/repo/settings.json:42)',
    '- [Patch](output/fix.diff)',
    '- [Orbis Docs](https://example.org/docs)',
    '- [Bad link](javascript:alert(1))',
    '- [Other thread](t3-thread://t3_abc123)',
  ].join('\n');

  const rich = extractMessageRichMedia(content, ['att-audio1.wav', 'att-bad.exe', '../att-evil.mp4']);
  assert.deepEqual(
    rich.attachments.map(item => [item.kind, item.path]),
    [
      ['video', 'output/demo/walkthrough.mp4'],
      ['audio', 'output/demo/voice.mp3'],
      ['pdf', 'output/demo/summary.pdf'],
      ['svg', 'output/demo/diagram.svg'],
      ['audio', '/v1/uploads/att-audio1.wav'],
    ],
  );
  assert.deepEqual(
    rich.htmlPreviews.map(item => [item.title, item.path]),
    [['Live view', 'output/demo/report.html']],
  );
  assert.deepEqual(
    rich.artifacts.map(item => [item.kind, item.root ?? null, item.path, item.line ?? null]),
    [
      ['markdown', 'docs', 'guide.md', 12],
      ['csv', null, 'reports/table.csv', null],
      ['json', null, 'C:/repo/settings.json', 42],
      ['diff', null, 'output/fix.diff', null],
    ],
  );
  assert.deepEqual(rich.externalLinks, [{ url: 'https://example.org/docs', label: 'Orbis Docs' }]);
  assert.deepEqual(rich.threadLinks, [{ threadId: 't3_abc123', label: 'Other thread' }]);
});

test('rejects path traversal, secret files, blocked directories, and unsafe URL schemes', () => {
  const blocked = [
    '../secret.mp4',
    'output/%2e%2e/secret.pdf',
    'output/double%252e.svg',
    '//server/share/video.mp4',
    '\\\\host\\share\\audio.mp3',
    'C:/repo/.git/config.json',
    'C:/repo/.env',
    'C:/repo/certs/private.pem',
    'C:/repo/local-api.json',
    'C:/repo/id_rsa.txt',
    'C:/repo/CON.txt',
    'C:/repo/file.txt:ads',
    'output/bad\0name.mp4',
  ];
  for (const path of blocked) {
    assert.equal(normalizeAttachmentPath(path), null, path);
    assert.equal(normalizeHtmlPath(path), null, path);
    assert.equal(parseDocumentPath(path), null, path);
  }
  for (const url of ['javascript:alert(1)', 'data:text/html,<h1>x</h1>', 'vbscript:msgbox(1)', 'file:///etc/passwd', 'blob:https://a/b']) {
    assert.equal(isSafeExternalUrl(url), null, url);
  }
  assert.equal(isSafeExternalUrl('https://orbis.example.org/path?a=1'), 'https://orbis.example.org/path?a=1');
});

test('parses inline HTML preview envelopes and fenced diff, csv, and json artifacts', () => {
  const content = [
    '```html-preview',
    '<!-- orbis_html_preview -->',
    '<section><h1>Hello</h1></section>',
    '```',
    '```json',
    '{"orbis_html_preview":true,"title":"Chart","height":999,"html":"<!doctype html><html><body>ok</body></html>"}',
    '```',
    '```diff',
    '@@ -1,2 +1,2 @@',
    '-old',
    '+new',
    '```',
    '```csv',
    'name,score',
    'alpha,10',
    '```',
    '```json',
    '{"ok":true,"items":[1,2]}',
    '```',
  ].join('\n');

  const rich = extractMessageRichMedia(content);
  assert.equal(rich.htmlPreviews.length, 2);
  assert.equal(rich.htmlPreviews[0].title, 'HTML Preview');
  assert.equal(rich.htmlPreviews[1].title, 'Chart');
  assert.equal(rich.htmlPreviews[1].height, 720);
  assert.match(prepareInlineHtmlCandidate(rich.htmlPreviews[0].html!), /^<!doctype html><html>/);

  assert.deepEqual(rich.artifacts.map(item => item.kind), ['diff', 'csv', 'json']);
  const topJson = extractMessageRichMedia('{"type":"orbis_html_render","title":"Card","html":"<div>Hi</div>"}');
  assert.equal(topJson.htmlPreviews.length, 1);
  assert.equal(topJson.htmlPreviews[0].title, 'Card');
});

test('CSV parser enforces <= 200x24 bounds and handles quoted fields cleanly', () => {
  const quoted = 'name,note\n"Alice, Jr.","Said ""hi"""\nBob,plain';
  const parsed = parseCsvTable(quoted);
  assert.deepEqual(parsed.headers, ['name', 'note']);
  assert.deepEqual(parsed.rows, [['Alice, Jr.', 'Said "hi"'], ['Bob', 'plain']]);
  assert.equal(parsed.truncatedRows, false);
  assert.equal(parsed.truncatedCols, false);

  const wideHeaders = Array.from({ length: 30 }, (_, i) => 'c' + i).join(',');
  const tallLines = [wideHeaders];
  for (let r = 0; r < 250; r++) tallLines.push(Array.from({ length: 30 }, (_, c) => `${r}-${c}`).join(','));
  const bounded = parseCsvTable(tallLines.join('\n'));
  assert.equal(bounded.headers.length, MAX_CSV_COLS);
  assert.equal(bounded.rows.length, MAX_CSV_ROWS);
  assert.equal(bounded.truncatedCols, true);
  assert.equal(bounded.truncatedRows, true);
});

test('formats JSON, classifies diff lines, parses Markdown blocks, and keeps unknown metrics honest', () => {
  assert.equal(formatPrettyJson('{"a":1}').valid, true);
  assert.equal(formatPrettyJson('{bad').valid, false);

  const diff = parseDiffLines('diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n ctx');
  assert.deepEqual(diff.map(line => line.kind), ['meta', 'meta', 'meta', 'hunk', 'remove', 'add', 'context']);

  const blocks = parseMarkdownBlocks('# Title\n\n- one\n- two\n\n```\ncode\n```\n\nBody');
  assert.deepEqual(blocks.map(block => block.type), ['heading', 'list', 'code', 'paragraph']);

  assert.equal(formatByteSize(null), UNKNOWN);
  assert.equal(formatByteSize(0), '0 B');
  assert.equal(formatByteSize(2048), '2.0 KiB');
  assert.equal(formatDurationMs(null), UNKNOWN);
  assert.equal(formatDurationMs(0), UNKNOWN);
  assert.equal(formatDurationMs(65_000), '1:05');
  assert.match(mediaRefusalMessage('viewport_height_not_allowed'), /viewport height/i);
  assert.match(mediaRefusalMessage('file_policy_blocked'), /file policy/i);
});

test('daemonClient probes media, downloads via Bearer header only, prepares HTML, and reads workspace files', async () => {
  const seenUrls: string[] = [];
  const client = createDaemonClient(connection, async (url, init) => {
    seenUrls.push(url);
    assert.equal(init.headers.Authorization, 'Bearer ' + TOKEN);
    assert.ok(!url.includes(TOKEN), 'Bearer token must never appear in request URLs');

    if (url.includes(V1_ROUTES.getMediaProbe)) {
      return jsonResponse({
        ok: true, schema_version: 1, kind: 'video', mime: 'video/mp4', bytes: 4096,
        filename: 'demo.mp4', range_supported: true, previewable: true, duration_ms: 12000,
      });
    }
    if (url.includes(V1_ROUTES.getMediaLocal)) {
      assert.match(url, /download=1/);
      return {
        status: 200, ok: true, json: async () => null,
        headers: new Headers({
          'Content-Type': 'image/svg+xml',
          'Content-Length': '11',
          'Content-Disposition': 'attachment; filename="icon.svg"',
        }),
        arrayBuffer: async () => new TextEncoder().encode('<svg></svg>').buffer,
      };
    }
    if (url.includes(V1_ROUTES.postPreviewHtmlPrepare)) {
      const body = JSON.parse(init.body!);
      if (body.html?.includes('100vh')) {
        return jsonResponse({ ok: false, schema_version: 1, error: 'viewport_height_not_allowed' }, 400);
      }
      return jsonResponse({
        ok: true, schema_version: 1, title: body.title || 'HTML preview', byte_len: 42,
        srcdoc: '<!doctype html><html><head></head><body>ok</body></html>',
        source: '<!doctype html><html><body>ok</body></html>',
        csp: "default-src 'none';", sandbox: 'allow-scripts', warnings: [],
      });
    }
    if (url.includes('/v1/workspace/file')) {
      assert.match(url, /path=docs%2Fmy%20note\.md/);
      assert.match(url, /root=repo/);
      return jsonResponse({
        ok: true, schema_version: 1, root: 'repo', path: 'docs/my note.md',
        size: 12, size_bytes: 12, binary: false, truncated: false, content: '# Hello world',
      });
    }
    throw new Error('Unexpected URL: ' + url);
  });

  const probe = await client.probeMedia('output/demo.mp4');
  assert.equal(probe.kind, 'video');
  assert.equal(probe.durationMs, 12000);
  assert.equal(probe.width, null);
  assert.equal(probe.pageCount, null);

  const download = await client.downloadMedia('output/icon.svg');
  assert.equal(download.filename, 'icon.svg');
  assert.equal(download.mime, 'image/svg+xml');
  assert.equal(download.byteLength, 11);

  await assert.rejects(
    client.downloadMedia('output/icon.svg', { maxBytes: 4 }),
    (err: unknown) => err instanceof DaemonError && err.code === 'media_too_large',
  );

  const prepared = await client.prepareHtmlPreview({ html: '<div>Hi</div>', title: 'Card' });
  assert.equal(prepared.sandbox, 'allow-scripts');
  assert.equal(prepared.title, 'Card');

  await assert.rejects(
    client.prepareHtmlPreview({ html: '<div style="height:100vh">bad</div>' }),
    (err: unknown) => err instanceof DaemonError && err.code === 'viewport_height_not_allowed',
  );

  const doc = await client.fetchWorkspaceFile('docs/my note.md', 'repo');
  assert.equal(doc.content, '# Hello world');
  assert.equal(doc.binary, false);

  await assert.rejects(client.fetchWorkspaceFile('../secret.txt'), /Invalid workspace file path/);

  const webUrl = client.webThreadUrl('t3:abc_1');
  assert.equal(webUrl, 'https://orbis.example.org/?thread=t3%3Aabc_1');
  assert.ok(!webUrl!.includes(TOKEN));
  assert.equal(buildWebThreadUrl('https://user:pass@orbis.example.org/foo?token=xyz', 'main'), 'https://orbis.example.org/?thread=main');
  assert.ok(seenUrls.every(url => !url.includes(TOKEN)));
});

test('mobile rich media wiring keeps package.json exclusions intact and mounts all Slice 9D cards', () => {
  const pkg = JSON.parse(readFileSync(join(__dirname, '../package.json'), 'utf8'));
  assert.deepEqual(pkg.expo.autolinking.exclude, ['@expo/dom-webview']);
  assert.deepEqual(pkg.expo.autolinking.android.exclude, ['@expo/dom-webview', 'react-native-webview']);
  const consoleSrc = readFileSync(join(__dirname, '../src/screens/ConsoleScreen.tsx'), 'utf8');
  for (const name of ['ImageLightboxModal', 'MediaAttachmentCard', 'HtmlPreviewCard', 'ArtifactCard']) {
    assert.match(consoleSrc, new RegExp(name), 'ConsoleScreen must mount ' + name);
  }
});
