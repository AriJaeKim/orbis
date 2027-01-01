import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { createConversationMedia, unlistedBoxes } from '../src/api/consoleProjection';
import type { ThreadMessage } from '../src/api/contracts';
import { MAIN_CONSOLE_THREAD_ID } from '../src/api/daemonClient';
import { imageGroups } from '../src/api/threadImages';
import { prepareApprovalDraft } from '../src/screens/consoleDrafts';

function countSets<T>(run: () => T) {
  const Native = globalThis.Set;
  const count = { sets: 0, probes: 0 };
  globalThis.Set = class<V> extends Native<V> {
    constructor(values?: Iterable<V> | null) { super(values); count.sets++; }
    has(value: V) { count.probes++; return super.has(value); }
  } as SetConstructor;
  try { return { result: run(), count }; } finally { globalThis.Set = Native; }
}

function countedThreads(length: number) {
  const visits = { count: 0 };
  const threads = Array.from({ length }, (_, i) => ({ get id() { visits.count++; return 't' + i; } }));
  return { threads, visits };
}

test('unlisted boxes take one pass over 1,000 threads and one probe per box', () => {
  const { threads, visits } = countedThreads(1_000);
  const boxes = Array.from({ length: 100 }, (_, i) => ({ threadId: (i % 2 ? 'gone' : 't') + i }));
  const { result, count } = countSets(() => unlistedBoxes(threads, boxes));
  assert.deepEqual(result, boxes.filter((_, i) => i % 2));
  assert.equal(visits.count, 1_000);
  assert.deepEqual(count, { sets: 1, probes: 100 });
});

test('no boxes means no thread visits and no set', () => {
  const { threads, visits } = countedThreads(1_000);
  const { result, count } = countSets(() => unlistedBoxes(threads, []));
  assert.deepEqual(result, []);
  assert.equal(visits.count, 0);
  assert.deepEqual(count, { sets: 0, probes: 0 });
});

function history(prefix: string, length: number) {
  const reads = { count: 0 };
  const messages: ThreadMessage[] = Array.from({ length }, (_, i) => ({
    id: prefix + i, role: 'assistant',
    get content() { reads.count++; return '![x](output/' + prefix + i + '.png) [docs](https://example.org/' + i + ')'; },
  }));
  return { messages, reads };
}

test('50 reply updates never reparse 500 saved messages', () => {
  const { messages, reads } = history('m', 500);
  const project = createConversationMedia();
  const first = project(messages);
  const parsed = reads.count;
  assert.ok(parsed >= 500);
  for (let i = 0; i < 50; i++) {
    const reply = '![y](output/reply' + i + '.png)';
    const { groups, rich } = project(messages, reply);
    assert.deepEqual(groups.at(-1), { images: ['output/reply' + i + '.png'], eager: 1 });
    assert.equal(groups.length, 501);
    assert.equal(rich.length, 501);
    assert.equal(rich[0], first.rich[0]);
    assert.equal(groups[0].images, first.groups[0].images);
    // The eager budget moves with the reply: the newest eight images only.
    assert.equal(groups.reduce((sum, group) => sum + group.eager, 0), 8);
  }
  assert.equal(reads.count, parsed);
  assert.deepEqual(project(messages).groups, first.groups);
  assert.equal(reads.count, parsed);
});

test('projected groups match a full parse, and a new history replaces the old one', () => {
  const reply = 'Attached file: uploads/att-z.png';
  const project = createConversationMedia();
  for (const { messages } of [history('a', 12), history('b', 3)]) {
    for (const latest of [undefined, reply]) {
      const { groups, rich } = project(messages, latest);
      assert.deepEqual(groups, imageGroups(messages, latest));
      assert.equal(rich.length, messages.length + (latest === undefined ? 0 : 1));
    }
  }
  assert.deepEqual(project(undefined), { groups: [{ images: [], eager: 0 }], rich: [] });
  assert.deepEqual(createConversationMedia()(undefined).rich, []);
});

const item = { id: 'BL-0001', repo: 'org/orbis', title: 'Fix' };

function host(saved: { draft?: string; uploadIds?: string[] } = {}) {
  const state = { draft: saved.draft ?? '', uploadIds: saved.uploadIds };
  const box = {
    threadId: MAIN_CONSOLE_THREAD_ID, snapshot: () => state,
    edit: (text: string) => { state.draft = text; },
  };
  const view = { key: 'a:1', snapshot: { threads: [{ id: MAIN_CONSOLE_THREAD_ID }] }, boxes: [] as typeof box[] };
  const selected: string[] = [];
  const controller = {
    snapshot: () => ({ active: view }),
    select: async (id: string) => { selected.push(id); view.boxes = [box]; },
  };
  return { state, view, selected, controller: controller as unknown as Parameters<typeof prepareApprovalDraft>[0] };
}

test('an approval prompt lands in the main console draft without being sent', async () => {
  const { state, selected, controller } = host();
  assert.deepEqual(await prepareApprovalDraft(controller, item), {});
  assert.equal(state.draft, 'Approve backlog item BL-0001 (org/orbis): Fix');
  assert.deepEqual(selected, [MAIN_CONSOLE_THREAD_ID]);
});

test('an unfinished main console draft or attachment is never overwritten', async () => {
  for (const saved of [{ draft: 'keep me' }, { uploadIds: ['att-a.png'] }]) {
    // The saved draft is only visible once selecting the thread creates its outbox.
    const { state, controller } = host(saved);
    assert.match((await prepareApprovalDraft(controller, item)).error ?? '', /clear/);
    assert.equal(state.draft, saved.draft ?? '');
  }
});

test('a missing main console or a host switch writes nothing', async () => {
  const missing = host();
  missing.view.snapshot.threads = [];
  assert.match((await prepareApprovalDraft(missing.controller, item)).error ?? '', /unavailable/);
  assert.deepEqual(missing.selected, []);

  const switched = host();
  const select = switched.controller.select;
  switched.controller.select = async id => { await select(id); switched.view.key = 'b:2'; };
  assert.match((await prepareApprovalDraft(switched.controller, item)).error ?? '', /host changed/);
  assert.equal(switched.state.draft, '');
});

test('the console screens call the projections and the draft helper', () => {
  const screen = readFileSync(join(__dirname, '../src/screens/ConsoleScreen.tsx'), 'utf8');
  assert.match(screen, /unlistedBoxes\(threads, boxes\)/);
  assert.match(screen, /useState\(createConversationMedia\)/);
  assert.match(screen, /prepareApprovalDraft\(controller, item\)/);
  assert.match(screen, /label="Draft in main console"/);
  assert.match(readFileSync(join(__dirname, '../src/App.tsx'), 'utf8'), /<WorkScreen view=\{active\} controller=\{controller\}/);
});
