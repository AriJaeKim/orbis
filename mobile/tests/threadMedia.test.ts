import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { createDaemonClient, DAEMON_DOWNLOAD_TIMEOUT_MS, DaemonError } from '../src/api/daemonClient';
import { UNKNOWN } from '../src/api/formatters';
import { normalizeLocalMediaPath } from '../src/api/threadImages';
import {
  buildWebThreadUrl, extractMessageRichMedia, formatByteSize, formatDurationMs,
  formatExternalLinkLabel, formatPrettyJson, isBlockedPath, isSafeExternalUrl, isValidWorkspaceRoot,
  MAX_CSV_COLS, MAX_CSV_ROWS, mediaRefusalMessage, normalizeAttachmentPath, normalizeHtmlPath,
  normalizeProbePath, parseCsvTable, parseDiffLines, parseDocumentPath, parseMarkdownBlocks,
  prepareInlineHtmlCandidate, resolveThreadLinkId,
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
  assert.deepEqual(rich.externalLinks, [{ url: 'https://example.org/docs', label: 'example.org (Orbis Docs)' }]);
  assert.deepEqual(rich.threadLinks, [{ threadId: 't3_abc123', label: 'Other thread', scheme: 't3' }]);
});

test('rejects path traversal, file:///, secret files, blocked roots/devices, and unsafe URL schemes', () => {
  const blocked = [
    '../secret.mp4',
    'output/%2e%2e/secret.pdf',
    'output/double%252e.svg',
    '//server/share/video.mp4',
    '\\\\host\\share\\audio.mp3',
    'file:///C:/repo/demo.mp4',
    'file:///C:/repo/report.html',
    'file:///C:/repo/notes.md',
    '/v1/media/local?path=file%3A%2F%2F%2FC%3A%2Frepo%2Fdemo.mp4',
    'workspace://.git/notes.md',
    'workspace://CON/notes.md',
    'workspace://bad..root/notes.md',
    'C:/repo/.git/config.json',
    'C:/repo/.env',
    'C:/repo/certs/private.pem',
    'C:/repo/local-api.json',
    'C:/repo/id_rsa.txt',
    'C:/repo/CON.txt',
    'C:/repo/CON .mp4',
    'C:/repo/conin$.txt',
    'C:/repo/conout$.log',
    'C:/repo/clock$.md',
    'C:/repo/file.txt:ads',
    'output/bad\0name.mp4',
  ];
  for (const path of blocked) {
    assert.equal(normalizeAttachmentPath(path), null, path);
    assert.equal(normalizeHtmlPath(path), null, path);
    assert.equal(normalizeProbePath(path), null, path);
    assert.equal(parseDocumentPath(path), null, path);
  }
  assert.equal(normalizeLocalMediaPath('file:///C:/repo/demo.mp4', { extensionRe: /\.mp4$/i }), null);
  assert.equal(isBlockedPath('workspace://.git/notes.md'), true);
  assert.equal(isBlockedPath('workspace://CON/notes.md'), true);
  assert.equal(isBlockedPath('C:/repo/CON .mp4'), true);
  assert.equal(isBlockedPath('C:/repo/conin$.txt'), true);
  assert.equal(isBlockedPath('C:/repo/conout$.txt'), true);
  assert.equal(isBlockedPath('C:/repo/clock$.txt'), true);
  assert.equal(isBlockedPath('file:///C:/repo/notes.md'), true);
  assert.equal(isValidWorkspaceRoot('docs'), true);
  assert.equal(isValidWorkspaceRoot('.git'), false);
  assert.equal(isValidWorkspaceRoot('CON'), false);
  assert.equal(isValidWorkspaceRoot('../escape'), false);

  const fileMsg = extractMessageRichMedia('[clip](file:///C:/repo/demo.mp4)\nfile:///C:/repo/report.html\nfile:///C:/repo/notes.md');
  assert.deepEqual(fileMsg.attachments, []);
  assert.deepEqual(fileMsg.htmlPreviews, []);
  assert.deepEqual(fileMsg.artifacts, []);
  assert.deepEqual(fileMsg.externalLinks, []);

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
    if (url.includes(V1_ROUTES.getWorkspaceFile)) {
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
  for (const badPath of [
    '.env', 'C:/repo/id_rsa.txt', 'C:/repo/CON .txt', 'C:/repo/conin$.log',
    'file:///C:/repo/doc.md', 'workspace://.git/doc.md', 'a'.repeat(4097), 'docs/a%2e%2e/b.md',
  ]) {
    await assert.rejects(
      client.fetchWorkspaceFile(badPath),
      (err: unknown) => err instanceof DaemonError && err.code === 'blocked_path',
      badPath,
    );
  }
  for (const badRoot of ['', '.git', '../evil', 'CON', 'bad/root', 'bad root']) {
    await assert.rejects(
      client.fetchWorkspaceFile('docs/guide.md', badRoot),
      (err: unknown) => err instanceof DaemonError && err.code === 'blocked_path',
      badRoot,
    );
  }

  const webUrl = client.webThreadUrl('t3:abc_1');
  assert.equal(webUrl, 'https://orbis.example.org/?thread=t3%3Aabc_1');
  assert.ok(!webUrl!.includes(TOKEN));
  assert.equal(buildWebThreadUrl('https://user:pass@orbis.example.org/foo?token=xyz', 'main'), 'https://orbis.example.org/?thread=main');
  assert.ok(seenUrls.every(url => !url.includes(TOKEN)));
});

test('downloadMedia streams with byte-cap abort without Content-Length and honors AbortSignal', async () => {
  assert.equal(DAEMON_DOWNLOAD_TIMEOUT_MS, 60_000);
  let reads = 0;
  let cancelled = false;
  const streamingClient = createDaemonClient(connection, async () => ({
    status: 200,
    ok: true,
    json: async () => null,
    headers: new Headers({ 'Content-Type': 'image/svg+xml' }),
    body: {
      getReader() {
        return {
          async read() {
            reads++;
            if (reads <= 4) return { done: false, value: new Uint8Array(64) };
            return { done: true, value: undefined };
          },
          async cancel() { cancelled = true; },
        };
      },
    },
  }));

  await assert.rejects(
    streamingClient.downloadMedia('output/large.svg', { maxBytes: 100 }),
    (err: unknown) => err instanceof DaemonError && err.code === 'media_too_large',
  );
  assert.equal(reads, 2, 'must abort streaming immediately after cap is exceeded');
  assert.equal(cancelled, true);

  const ac = new AbortController();
  let abortCancelled = false;
  const slowClient = createDaemonClient(connection, async () => ({
    status: 200,
    ok: true,
    json: async () => null,
    headers: new Headers({ 'Content-Type': 'image/svg+xml' }),
    body: {
      getReader() {
        return {
          async read() {
            ac.abort();
            return { done: false, value: new Uint8Array(10) };
          },
          async cancel() { abortCancelled = true; },
        };
      },
    },
  }));
  await assert.rejects(slowClient.downloadMedia('output/icon.svg', { signal: ac.signal }), /cancelled/i);
  assert.equal(abortCancelled, true);
});

test('resolves t3-thread:// prefixes, guards unknown threads, handles balanced-paren URLs, and flags spoofed hosts', () => {
  const threads = [{ id: 'main-console' }, { id: 't3:abc123' }];
  const rich = extractMessageRichMedia([
    'Jump to t3-thread://abc123 or orbis-thread://main-console or t3-thread://missing_99',
    'See (https://en.wikipedia.org/wiki/A_(b)) and https://en.wikipedia.org/wiki/C_(d).',
    'Also [https://bank.com](https://evil.com) and [www.bank.com](https://evil.com/login)',
    'Legit [README.md](https://github.com/AriJaeKim/orbis) and [https://example.org](https://example.org/ok)',
  ].join('\n'));

  const resolved = rich.threadLinks.map(link => [link.threadId, link.scheme, resolveThreadLinkId(link, threads)]);
  assert.deepEqual(resolved, [
    ['abc123', 't3', 't3:abc123'],
    ['main-console', 'orbis', 'main-console'],
    ['missing_99', 't3', null],
  ]);
  assert.equal(resolveThreadLinkId({ threadId: 't3:abc123', scheme: 't3' }, threads), 't3:abc123');
  assert.equal(resolveThreadLinkId({ threadId: 'abc123', scheme: 'orbis' }, threads), null);

  assert.deepEqual(
    rich.externalLinks.map(link => link.url),
    [
      'https://en.wikipedia.org/wiki/A_(b)',
      'https://en.wikipedia.org/wiki/C_(d)',
      'https://evil.com/',
      'https://evil.com/login',
      'https://github.com/AriJaeKim/orbis',
      'https://example.org/ok',
    ],
  );
  assert.match(rich.externalLinks[2].label, /^evil\.com\b/);
  assert.match(rich.externalLinks[3].label, /^evil\.com\b/);
  assert.equal(rich.externalLinks[4].label, 'github.com (README.md)');
  assert.equal(rich.externalLinks[5].label, 'example.org (https://example.org)');
  assert.match(formatExternalLinkLabel('https://evil.com', 'https://bank.com'), /^evil\.com\b/);
});

test('mobile rich media wiring keeps package.json exclusions, nested scrolls, lightbox capture, and honest labels', () => {
  const pkg = JSON.parse(readFileSync(join(__dirname, '../package.json'), 'utf8'));
  assert.deepEqual(pkg.expo.autolinking.exclude, ['@expo/dom-webview']);
  assert.deepEqual(pkg.expo.autolinking.android.exclude, ['@expo/dom-webview', 'react-native-webview']);
  const consoleSrc = readFileSync(join(__dirname, '../src/screens/ConsoleScreen.tsx'), 'utf8');
  for (const name of ['ImageLightboxModal', 'MediaAttachmentCard', 'HtmlPreviewCard', 'ArtifactCard']) {
    assert.match(consoleSrc, new RegExp(name), 'ConsoleScreen must mount ' + name);
  }
  assert.match(consoleSrc, /Linking\.openURL\(safe\)\.catch\(/);
  assert.match(consoleSrc, /Share\.share\(\{ message: link\.url \}\)\.catch\(/);
  assert.match(consoleSrc, /resolveThreadLinkId/);

  const lightboxSrc = readFileSync(join(__dirname, '../src/components/ImageLightboxModal.tsx'), 'utf8');
  assert.match(lightboxSrc, /onMoveShouldSetPanResponderCapture/);
  assert.doesNotMatch(lightboxSrc, /onStartShouldSetPanResponder/);
  assert.match(lightboxSrc, /SafeAreaView/);
  assert.match(lightboxSrc, /Share\.share/);
  assert.match(lightboxSrc, /current\.failed/);

  for (const file of ['ArtifactCard.tsx', 'HtmlPreviewCard.tsx', 'MediaAttachmentCard.tsx']) {
    const src = readFileSync(join(__dirname, '../src/components/' + file), 'utf8');
    assert.match(
      src,
      /<ScrollView[^>]*nestedScrollEnabled[^>]*>[\s\S]*?<ScrollView[^>]*horizontal[^>]*>/,
      file + ' must nest horizontal ScrollView inside vertical nestedScrollEnabled ScrollView',
    );
  }
  const artifactSrc = readFileSync(join(__dirname, '../src/components/ArtifactCard.tsx'), 'utf8');
  assert.match(artifactSrc, /MAX_CODE_RENDER_LINES = 400/);
  assert.match(artifactSrc, /Share \/ Copy/);

  const mediaSrc = readFileSync(join(__dirname, '../src/components/MediaAttachmentCard.tsx'), 'utf8');
  assert.doesNotMatch(mediaSrc, /Authenticated download/);
  assert.match(mediaSrc, /Verify & Open in Orbis Web/);
  assert.match(mediaSrc, /downloadMedia\(item\.path, \{ signal: controller\.signal \}\)/);
});

test('external link labels show the destination once across extraction and rendering', () => {
  const url = 'https://evil.test/a';
  for (const label of [
    'google.com', 'paypal.de', 'google.co.uk', 'google.com.', '//google.com',
    'google.com login', 'https://google.com@evil.test',
  ]) {
    const formatted = formatExternalLinkLabel(url, label);
    assert.equal(formatted, `evil.test (${label})`);
    assert.equal(formatExternalLinkLabel(url, formatted), formatted);
  }
  assert.equal(formatExternalLinkLabel('https://example.org/docs', 'docs.example.jp'), 'example.org (docs.example.jp)');
  assert.equal(formatExternalLinkLabel(url, url), url);
  assert.equal(formatExternalLinkLabel(url, ' evil.test '), 'evil.test');
  const userInfo = 'https://google.com@evil.test/';
  assert.equal(formatExternalLinkLabel(userInfo, userInfo), `evil.test (${userInfo})`);
});

test('formatByteSize enforces 1024-based KiB/MiB boundaries and rejects invalid inputs', () => {
  assert.equal(formatByteSize(0), '0 B');
  assert.equal(formatByteSize(999), '999 B');
  assert.equal(formatByteSize(1000), '1000 B');
  assert.equal(formatByteSize(1023), '1023 B');
  assert.equal(formatByteSize(1024), '1.0 KiB');
  assert.equal(formatByteSize(1048575), '1024.0 KiB');
  assert.equal(formatByteSize(1048576), '1.0 MiB');

  assert.equal(formatByteSize(1.5), '1.5 B');
  assert.equal(formatByteSize(-1), UNKNOWN);
  assert.equal(formatByteSize(Number.NaN), UNKNOWN);
  assert.equal(formatByteSize(Number.POSITIVE_INFINITY), UNKNOWN);
  assert.equal(formatByteSize(Number.NEGATIVE_INFINITY), UNKNOWN);
  assert.equal(formatByteSize(null), UNKNOWN);
  assert.equal(formatByteSize(undefined), UNKNOWN);
});
