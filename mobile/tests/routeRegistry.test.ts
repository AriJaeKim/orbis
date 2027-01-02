import test from 'node:test';
import assert from 'node:assert/strict';
import { validateConnection } from '../src/api/connection';
import { createDaemonClient, DaemonError, type DaemonFetch } from '../src/api/daemonClient';
import { unauthorized } from '../src/api/hostSession';
import { destinationReads, projectsFrom, restoreDestination, scoped, tabs, workFrom } from '../src/routeRegistry';
import { movedSetting } from '../src/storage/movedSetting';
import { response } from '../src/storage/nodeSqlite';

const origin = 'https://local.test';
const client = (transport: DaemonFetch) => createDaemonClient(
  validateConnection({ serverUrl: origin, token: 't'.repeat(32), allowPrivateHttp: false }), transport);
const signal = new AbortController().signal;

test('four destinations restore current and legacy tabs, defaulting safely to Now', () => {
  assert.deepEqual(tabs, ['Now', 'Chat', 'Work', 'System']);
  for (const tab of tabs) assert.equal(restoreDestination(tab), tab);
  for (const value of ['Home', 'Approvals', null, 'unknown', 'constructor']) assert.equal(restoreDestination(value), 'Now');
  for (const value of ['Console', 'Chats']) assert.equal(restoreDestination(value), 'Chat');
  for (const value of ['Fleet', 'Usage', 'Monitor', 'Settings']) assert.equal(restoreDestination(value), 'System');
});

test('project pins, detail and backlog scope use project IDs, including duplicate names', () => {
  const projects = projectsFrom([{ id: 'a', name: 'Shared', pinnedOverview: true, timeline: [{ title: 'First' }],
    threads: [{ thread_id: 'live', title: 'Lane' }, { id: 'old', archived: true }] },
    { id: 'b', name: 'Shared' }, { id: 'z', name: 'Archived', archived: true }]);
  assert.deepEqual(projects.map(p => p.id), ['a', 'b']);
  assert.equal(projects[0].pinned, true);
  assert.deepEqual(projects[0].milestones, ['First']);
  assert.deepEqual(projects[0].lanes, [{ id: 'live', title: 'Lane' }]);
  const { items } = workFrom({ items: ['a', 'b', null].map((project_id, i) =>
    ({ id: String(i), project_id, repo: 'Shared', title: 'Review' })) });
  assert.equal(scoped(items, '').length, 3);
  assert.deepEqual(scoped(items, 'b', projects[1].repoKeys).map(row => row.id), ['1']);
});

test('daemon backlog repo matches project ID, repository tag and workspace, with explicit IDs taking priority', () => {
  const [project] = projectsFrom([{ id: 'p1', name: 'Shared', repoTag: 'Orbis', workspace: 'C:\\src\\client' }]);
  const { items } = workFrom({ items: ['p1', 'owner/orbis', 'CLIENT', 'other', 'orbis'].map((repo, i) =>
    ({ id: String(i), title: 'Review', repo, ...(i === 4 ? { project_id: 'p2' } : {}) })) });
  assert.deepEqual(scoped(items, 'p1', project.repoKeys).map(row => row.id), ['0', '1', '2']);
  assert.equal(scoped(items, 'p1').length, 1);
  assert.equal(scoped(items, '').length, 5);
});

test('a host change discards both late starts and replies', async () => {
  let current = true, calls = 0;
  const reads = destinationReads(client(async () => {
    calls++;
    current = false;
    return response({ projects: [] });
  }), () => current);
  await assert.rejects(reads.projects(signal));
  await assert.rejects(reads.projects(signal));
  assert.equal(calls, 1);
});

test('only loads memory for the selected project through the generated route', async () => {
  const paths: string[] = [];
  const reads = destinationReads(client(async url => {
    paths.push(url);
    return response({ memories: [{ project_id: 'a', content: 'Review' }, { project_id: 'b', content: 'Hold' }] });
  }), () => true);
  assert.deepEqual(await reads.memory('a', signal), ['Review']);
  await assert.rejects(reads.memory('../b', signal));
  assert.deepEqual(paths, [origin + '/v1/projects/a/memory']);
});

test('a refused token reaches the screen as 401; other failures ask for a refresh', async () => {
  let status = 401;
  const reads = destinationReads(client(async () => response({}, status)), () => true);
  for (const read of [() => reads.projects(signal), () => reads.decisions(signal), () => reads.jobs(signal),
    () => reads.backlog(signal), () => reads.memory('a', signal)]) {
    await assert.rejects(read(), error => error instanceof DaemonError && unauthorized(error));
  }
  status = 503;
  await assert.rejects(reads.projects(signal), error =>
    !unauthorized(error) && /Refresh to retry/.test((error as Error).message));
});

const ROUTE_KEY = 'orbis.destination';
function stores(stored: Record<string, string> = {}) {
  const keystore = new Map(Object.entries(stored));
  const preferences = new Map<string, string>();
  const state = { full: false, reads: 0 };
  const setting = movedSetting(ROUTE_KEY, {
    async getItem(key) { return preferences.get(key) ?? null; },
    async setItem(key, value) {
      if (state.full) throw new Error('disk full');
      preferences.set(key, value);
    },
  }, {
    async getItemAsync(key) { state.reads++; return keystore.get(key) ?? null; },
    async deleteItemAsync(key) { keystore.delete(key); },
  }, {});
  return { keystore, preferences, state, setting };
}

test('the saved destination moves out of the Keystore once', async () => {
  const { keystore, preferences, state, setting } = stores({ [ROUTE_KEY]: 'Work', 'orbis.host.a': 'secret' });
  assert.equal(await setting.load(), 'Work');
  assert.equal(preferences.get(ROUTE_KEY), 'Work');
  assert.deepEqual([...keystore.keys()], ['orbis.host.a']);
  assert.equal(await setting.load(), 'Work');
  assert.equal(state.reads, 1);
});

test('a failed move keeps the Keystore copy and the next read retries it', async () => {
  const { keystore, preferences, state, setting } = stores({ [ROUTE_KEY]: 'Chat' });
  state.full = true;
  assert.equal(await setting.load(), 'Chat');
  assert.equal(keystore.get(ROUTE_KEY), 'Chat');
  state.full = false;
  assert.equal(await setting.load(), 'Chat');
  assert.equal(preferences.get(ROUTE_KEY), 'Chat');
  assert.equal(keystore.size, 0);
});

test('a destination chosen during the move is not overwritten by the old one', async () => {
  const { preferences, setting } = stores({ [ROUTE_KEY]: 'Work' });
  await Promise.all([setting.load(), setting.save('System')]);
  assert.equal(preferences.get(ROUTE_KEY), 'System');
  assert.equal(await setting.load(), 'System');
  assert.equal(await stores().setting.load(), null);
});
