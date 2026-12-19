import assert from 'node:assert/strict';
import test from 'node:test';
import { type Connection, validateConnection, validateServerUrl } from '../src/api/connection';
import { createDaemonClient, DaemonError, type DaemonFetch } from '../src/api/daemonClient';
import { formatMemory, formatPercent, formatReset } from '../src/api/formatters';
import { approvalDraft, editDraft } from '../src/screens/consoleDrafts';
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

test('sendPrompt uses log_in_thread for ordinary chats, record_in_thread for role threads, and surfaces executor errors', async () => {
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
  assert.deepEqual(seen[0], { prompt: 'Hi', thread_id: 'thr_chat_1', log_in_thread: true, clarify: false });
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
