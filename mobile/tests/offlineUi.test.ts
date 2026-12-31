import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { deliveryRows } from '../src/components/deliveryRows';
import { deleteWarning, draftFrom, planEdit, testTarget } from '../src/components/hostForm';
import { connectionBanner, formatAge, savedCopy } from '../src/components/staleness';
import type { OutboxState } from '../src/screens/threadOutbox';
import type { HostProfile } from '../src/storage/types';

const MINUTE = 60_000;
const NOW = 1_800_000_000_000;

test('stale age is exact, and unknown rather than zero', () => {
  for (const [age, text] of [[0, 'under 1m ago'], [MINUTE, '1m ago'], [59 * MINUTE, '59m ago'],
    [60 * MINUTE, '1h ago'], [47 * 60 * MINUTE, '1d ago'], [-MINUTE, 'under 1m ago']] as const) {
    assert.equal(formatAge(NOW - age, NOW), text);
  }
  for (const value of [null, undefined, NaN, NOW + 2 * MINUTE]) assert.equal(formatAge(value, NOW), null);
  assert.equal(savedCopy(null, NOW), 'Saved copy, age unknown.');
});

test('only a live stream hides the banner', () => {
  const view = { connectionError: 'Could not reach the daemon.', hasCache: true, syncedAt: NOW - 5 * MINUTE };
  assert.equal(connectionBanner({ ...view, connection: 'live' }, NOW), null);
  assert.deepEqual(connectionBanner({ ...view, connection: 'offline' }, NOW),
    { text: 'Offline. Saved copy from 5m ago.', tone: 'error', detail: 'Could not reach the daemon.' });
  assert.equal(connectionBanner({ ...view, connection: 'paused' }, NOW)?.text, 'Paused. Saved copy from 5m ago.');
  assert.equal(connectionBanner({ ...view, connection: 'connecting', syncedAt: null }, NOW)?.text,
    'Connecting. Saved copy, age unknown.');
  assert.equal(connectionBanner({ ...view, connection: 'offline', syncedAt: null, hasCache: false }, NOW)?.text,
    'Offline. Nothing saved for this host yet.');
});

test('every unsent message has one inline row with its status and only the actions that work', () => {
  const item = (id: string) => ({ id, text: id, probeOnBusy: false });
  const state: OutboxState = {
    draft: '', revision: 0, notices: [], sent: [item('sent')], prompt: item('prompt'), steering: item('steer'),
    failed: [{ ...item('failed'), error: 'No receipt.', needsNewId: false }], blocked: [item('blocked')],
    queue: [item('next'), item('last')], saving: [item('saving')],
  };
  const show = (value: OutboxState, live: boolean) => deliveryRows(value, live)
    .map(row => [row.id, row.status, row.canRetry, row.canCancel]);
  assert.deepEqual(show(state, true), [
    ['sent', 'sent', false, false], ['failed', 'failed', true, true], ['blocked', 'held', false, true],
    ['prompt', 'sending', false, false], ['steer', 'sending', false, false],
    ['next', 'queued', false, true], ['last', 'queued', false, true], ['saving', 'queued', false, false],
  ]);
  const waiting = { ...state, prompt: undefined, steering: undefined };
  assert.deepEqual(show(waiting, false).slice(3), [
    ['next', 'queued', true, true], ['last', 'queued', false, true], ['saving', 'queued', false, false],
  ]);
  assert.match(deliveryRows(waiting, false)[3].detail, /Sends when connected/);
  assert.match(deliveryRows({ ...waiting, held: 'busy' }, true)[3].detail, /Thread busy/);
});

const host: HostProfile = {
  uuid: 'u', name: 'PC', url: 'https://one.example.org', allowPrivateHttp: false, createdAt: 1, lastConnectedAt: null,
};
const token = 't'.repeat(32);
const moved = { ...draftFrom(host), url: 'https://two.example.org', token };

test('a host edit keeps a blank token, and an address change warns about unsent messages', () => {
  assert.deepEqual(planEdit(host, { ...draftFrom(host), name: ' New ' }, 3),
    { changes: { name: 'New', url: host.url, allowPrivateHttp: false } });
  assert.throws(() => planEdit(host, { ...moved, token: '' }), /token for the new address/);
  for (const address of ['192.168.1.1', '100.64.0.1']) {
    assert.throws(() => planEdit(host, { ...moved, url: `http://${address}:39280` }));
  }
  assert.throws(() => planEdit(host, { ...moved, name: ' ' }), /name/);
  assert.equal(planEdit(host, moved, 0).warning, undefined);
  assert.match(planEdit(host, moved, 2).warning!, /^2 unsent messages will be held\..*two\.example\.org/);
  assert.match(planEdit(host, moved).warning!, /^Any unsent messages/);
  assert.match(deleteWarning(host, 1), /1 unsent message for PC/);
  assert.match(deleteWarning(host), /any unsent messages/);
});

test('testing a host never sends a saved token to another address', async () => {
  const saved = { serverUrl: host.url, token, allowPrivateHttp: false };
  const load = async () => saved;
  assert.deepEqual(await testTarget(draftFrom(host), host, true, load), saved);
  await assert.rejects(testTarget({ ...moved, token: '' }, host, true, load), /token for this address/);
  await assert.rejects(testTarget(draftFrom(host), host, false, load), /not active/);
  await assert.rejects(testTarget(draftFrom(host), host, true,
    async () => ({ ...saved, serverUrl: 'https://three.example.org' })), /not active/);
  assert.equal((await testTarget(moved, host, true, load)).serverUrl, moved.url);
});

test('the app has no WebView and polls only in the foreground', () => {
  const root = join(__dirname, '../src');
  for (const file of readdirSync(root, { recursive: true, encoding: 'utf8' })) {
    if (/\.tsx?$/.test(file)) assert.doesNotMatch(readFileSync(join(root, file), 'utf8'), /webview/i, file);
  }
  const app = readFileSync(join(root, 'App.tsx'), 'utf8');
  assert.match(app, /controller\.setForeground\(state === 'active'\)/);
  for (const screen of ['HomeScreen', 'MonitorScreen', 'FleetScreen']) {
    assert.match(app, new RegExp('<' + screen + '[^>]*active=\\{foreground\\}'));
  }
  for (const screen of ['MonitorScreen', 'FleetScreen']) {
    assert.match(app, new RegExp('<' + screen + '[^>]*controller=\\{controller\\}'));
    const source = readFileSync(join(root, 'screens', screen + '.tsx'), 'utf8');
    assert.match(source, /refresh=\{[\s\S]*controller\.refresh\(\)|const refresh = [^\n]*controller\.refresh\(\)/);
  }
  const manager = readFileSync(join(root, 'components/HostManager.tsx'), 'utf8');
  assert.match(manager, /if \(activeId && activeId !== owner\) \{\s*setOwner\(activeId\);\s*close\(\);\s*setNotice\(undefined\);/);
  assert.match(app, /active=\{tab === 'Chats' && foreground\}/);
  assert.match(app, /active=\{foreground && tab === 'Work'\}/);
  assert.match(readFileSync(join(root, 'screens/SettingsScreen.tsx'), 'utf8'), /<GrantsEditor key=\{active\.key\}/);
});
