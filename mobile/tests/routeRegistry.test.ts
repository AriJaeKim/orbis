import test from 'node:test';
import assert from 'node:assert/strict';
import { destinationReads, projectsFrom, restoreDestination, scoped, tabs, workFrom } from '../src/routeRegistry';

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
  const origin = 'https://local.test';
  let current = true, calls = 0;
  const reads = destinationReads(async () => ({ serverUrl: origin, token: 't'.repeat(32), allowPrivateHttp: false }),
    async () => {
      calls++;
      current = false;
      return { ok: true, status: 200, json: async () => ({ projects: [] }) };
    }, origin, () => current);
  const signal = new AbortController().signal;
  await assert.rejects(reads.projects(signal));
  await assert.rejects(reads.projects(signal));
  assert.equal(calls, 1);
});

test('only loads memory for the selected project through the generated route', async () => {
  const origin = 'https://local.test';
  const paths: string[] = [];
  const reads = destinationReads(async () => ({ serverUrl: origin, token: 't'.repeat(32), allowPrivateHttp: false }),
    async url => {
      paths.push(String(url));
      return { ok: true, status: 200, json: async () => ({ memories: [
        { project_id: 'a', content: 'Review' }, { project_id: 'b', content: 'Hold' },
      ] }) };
    }, origin, () => true);
  const signal = new AbortController().signal;
  assert.deepEqual(await reads.memory('a', signal), ['Review']);
  await assert.rejects(reads.memory('../b', signal));
  assert.deepEqual(paths, [origin + '/v1/projects/a/memory']);
});
