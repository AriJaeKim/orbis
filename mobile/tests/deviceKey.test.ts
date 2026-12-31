import assert from 'node:assert/strict';
import test, { type TestContext } from 'node:test';
import type { DaemonFetch } from '../src/api/daemonClient';
import { safeDeviceName } from '../src/storage/deviceName';
import { fixture, input, response } from '../src/storage/nodeSqlite';

const KEY = 'orb_d1_' + 'a'.repeat(64);
const PAIRED = 'Bearer ' + input().token;
const key = (id: string) => 'orbis.host.' + id;
const until = async (ready: () => boolean) => {
  for (let i = 0; i < 400 && !ready(); i++) await new Promise(resolve => setTimeout(resolve, 5));
  assert.ok(ready(), 'Timed out');
};

/** A daemon that accepts `state.accepted` and holds each event stream open until it restarts. */
function daemon(t: TestContext, pairing: DaemonFetch) {
  const state = { accepted: [PAIRED], refused: 0, opened: [] as string[], restart: () => {} };
  const api: DaemonFetch = async (raw, init) => {
    const { Authorization: caller } = init.headers;
    if (!state.accepted.includes(caller)) {
      state.refused++;
      return response({}, 401);
    }
    switch (new URL(raw).pathname) {
      case '/v1/events/stream': {
        state.opened.push(caller);
        const body = new ReadableStream<Uint8Array>({ start(controller) {
          state.restart = () => { try { controller.close(); } catch { /* The client already left. */ } };
          init.signal.addEventListener('abort', state.restart);
        } });
        return { ...response({}), body, headers: new Headers({ 'content-type': 'text/event-stream' }) };
      }
      case '/v1/threads': return response({ schema_version: 1, next_cursor: null, has_more: false, total: 0, threads: [] });
      case '/v1/peers': return response({ schema_version: 1, peers: [] });
      default: return response({ schema_version: 1, status: { meters: {} } });
    }
  };
  return { state, f: fixture(t, api, pairing) };
}

async function connect(f: ReturnType<typeof fixture>) {
  const profiles = await f.open();
  const host = await profiles.add(input());
  const session = await profiles.switchTo(host.uuid);
  const stop = new AbortController();
  const watching = session.watch(stop.signal, () => {});
  const saved = () => JSON.parse(f.secrets.get(key(host.uuid))!);
  return { profiles, host, session, saved, end: () => { stop.abort(); return watching; } };
}

test('a phone gets its own key once, and stays connected when the daemon restarts', { timeout: 8000 }, async t => {
  const asked: { caller: string; body: unknown }[] = [];
  const { state, f } = daemon(t, async (_, init) => {
    asked.push({ caller: init.headers.Authorization, body: JSON.parse(init.body!) });
    return response({ token: KEY, device: {} });
  });
  const app = await connect(f);
  await until(() => app.saved().token === KEY);
  assert.deepEqual(app.saved(), { url: input().url, token: KEY });
  assert.deepEqual(asked, [{ caller: PAIRED, body: { client_id: app.host.uuid, name: 'Orbis phone app' } }]);

  // The daemon restarts: the token this phone was paired with is no longer accepted.
  state.accepted = ['Bearer ' + KEY];
  state.restart();
  await until(() => state.opened.length === 2);
  assert.deepEqual(state.opened, [PAIRED, 'Bearer ' + KEY]);
  await app.session.client.fetchStatus();
  await app.end();

  // So does a new app process, without asking for another key.
  const reopened = (await (await f.open()).active())!;
  await reopened.client.fetchStatus();
  assert.equal(state.refused, 0);
  assert.equal(asked.length, 1);
});

for (const [name, reply] of [
  ['an older daemon', () => response({}, 404)],
  ['a full device list', () => response({ error: { code: 'too_many_devices' } }, 409)],
  ['a malformed key', () => response({ token: 'not a key', device: {} })],
] as const) test('keeps the pairing token after ' + name, { timeout: 8000 }, async t => {
  let asked = 0;
  const { state, f } = daemon(t, async () => { asked++; return reply(); });
  const app = await connect(f);
  await until(() => asked === 1);
  // It asks again only on the next connection.
  state.restart();
  await until(() => asked === 2);
  assert.equal(app.saved().token, input().token);
  await app.session.client.fetchStatus();
  assert.equal(state.refused, 0);
  await app.end();
});

test('a late key never replaces a credential the owner entered meanwhile', { timeout: 8000 }, async t => {
  let answer: (() => void) | undefined;
  const { f } = daemon(t, () => new Promise(resolve => {
    answer = () => resolve(response({ token: KEY, device: {} }));
  }));
  const app = await connect(f);
  await until(() => answer !== undefined);
  const entered = 'n'.repeat(32);
  await app.profiles.edit(app.host.uuid, { token: entered });
  answer!();
  await app.end();
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(app.saved().token, entered);
});

/** Hold every key request until the test answers it. */
function heldKeys(t: TestContext) {
  const answers: ((reply: ReturnType<typeof response>) => void)[] = [];
  return { answers, ...daemon(t, () => new Promise(resolve => { answers.push(resolve); })) };
}
const issued = (token: string) => response({ token, device: {} });
const settled = () => new Promise(resolve => setTimeout(resolve, 30));

test('reconnects during a key exchange never start a second one', { timeout: 8000 }, async t => {
  const { answers, state, f } = heldKeys(t);
  const app = await connect(f);
  await until(() => answers.length === 1);
  state.restart();
  await until(() => state.opened.length === 2);
  // The app goes to the background and returns while the first request still runs.
  await app.end();
  const stop = new AbortController();
  const watching = app.session.watch(stop.signal, () => {});
  await until(() => state.opened.length === 3);
  await settled();
  assert.equal(answers.length, 1, 'one exchange at a time');

  state.accepted.push('Bearer ' + KEY);
  answers[0](issued(KEY));
  await until(() => app.saved().token === KEY);
  await settled();
  assert.equal(answers.length, 1, 'the waiting reconnects see the new key');
  assert.equal(app.saved().token, KEY);
  stop.abort();
  await watching;
});

test('a reconnect that waited asks again after the first exchange fails', { timeout: 8000 }, async t => {
  const { answers, state, f } = heldKeys(t);
  const app = await connect(f);
  await until(() => answers.length === 1);
  state.restart();
  await until(() => state.opened.length === 2);
  answers[0](response({}, 503));
  await until(() => answers.length === 2);
  answers[1](issued(KEY));
  await until(() => app.saved().token === KEY);
  await app.end();
});

test('the device name is always one the daemon accepts', () => {
  for (const missing of [undefined, null, 7, '', '  ', '\u0000\n']) assert.equal(safeDeviceName(missing), 'Orbis phone app');
  assert.equal(safeDeviceName(' Pixel\u0007 9\n'), 'Pixel 9');
  assert.equal(Array.from(safeDeviceName('\u{1F4F1}'.repeat(80))).length, 64);
});
