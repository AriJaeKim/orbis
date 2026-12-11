import assert from 'node:assert/strict';
import test from 'node:test';
import { type Connection, validateConnection, validateServerUrl } from '../src/api/connection';
import { createDaemonClient, DaemonError, type DaemonFetch } from '../src/api/daemonClient';
import { formatMemory, formatPercent, formatReset } from '../src/api/formatters';
import { createConnectionStore } from '../src/storage/connectionStore';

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

test('server URL accepts HTTPS, loopback, and opted-in private addresses', () => {
  assert.equal(validateServerUrl(connection.serverUrl), tailnetOrigin);
  assert.equal(validateServerUrl('http://localhost:7777///'), 'http://localhost:7777');
  assert.equal(validateServerUrl('http://127.0.0.1:7777'), 'http://127.0.0.1:7777');
  for (const host of ['192.168.1.1', '10.0.0.1', '172.31.0.1', '100.64.0.1', '100.127.255.255']) {
    assert.throws(() => validateServerUrl('http://' + host));
    assert.equal(validateServerUrl('http://' + host, true), 'http://' + host);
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
        assert.deepEqual(JSON.parse(init.body!), { content: '# Grants' });
        return response(verified);
      case '/api/orchestrator/chat':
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
  assert.equal((await api.saveGrants('# Grants')).sha256, verified.sha256);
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
  const store = createConnectionStore({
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
