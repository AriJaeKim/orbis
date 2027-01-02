import { approvalSummary } from '../src/screens/approvalSummary';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { humanApprovals, OwnerError, type OwnerTransport } from '../src/api/humanApprovals';
import type { ApprovalCard, ApprovalSecretMetadata } from '../src/generated/v1-approvals';
import {
  ApprovalController,
  type ApprovalHostSnapshot,
  bindApprovalLifecycle,
  boundCards,
  createApprovalSessions,
  createSecretDraft,
  SECRET_BACKGROUND_TIMEOUT_MS,
  validReply,
} from '../src/api/approvalController';

const origin = 'https://daemon.example:7443';
const id = 't3r-' + 'a'.repeat(48);
const tuple = { revision: 'd'.repeat(64), action_sha256: 'b'.repeat(64),
  attemptId: '12345678-1234-4123-8123-123456789012' };
const card: ApprovalCard = {
  id, action_sha256: tuple.action_sha256, revision: tuple.revision, thread_id: 'abc', project_id: 'project',
  run_id: 'run', requested_at: 'now', requested_by: 'agent', state: 'pending',
  body: { kind: 'approval', title: 'Test', action: 'Run', scope: 'once', target: 'file', effect: 'read',
    allowed: ['decline'] },
};
const secret: ApprovalSecretMetadata = { request_id: 'sec_' + 'a'.repeat(32), label: 'Test', hint: 'Hint',
  created_at: 'now', expires_at: 'later', delivery: 'file' };
const reply = { kind: 'approval', decision: 'decline' } as const;
const input = { ...tuple, reply };
const signal = new AbortController().signal;
const receipt = { ...tuple, ok: true, id, status: 'recorded' };
const ok = (data: unknown) => ({ status: 200, data });
const error = (status: number, code: string) => ({ status, data: { error: { code } } });
const list = { ok: true, pending: [{ id: 'apr-1', title: 'Test', summary: 'Summary', risk: 'low' }],
  t3: { items: [card], status: 'ok', truncated: true } };
type Request = Parameters<OwnerTransport['request']>;
function fixture() {
  const calls: Request[] = [];
  const cancelled: string[] = [];
  const f = {
    calls, cancelled, stopped: false, list,
    post: async (): ReturnType<OwnerTransport['request']> => ok(receipt),
    transport: {
      async request(...args: Request) {
        calls.push(args);
        const [, url, options] = args;
        if (options.method === 'POST') return f.post();
        if (url.endsWith('/estop')) return ok({ active: f.stopped });
        if (url.endsWith('/secrets/pending')) return ok({ ok: true, pending: [secret] });
        return ok(f.list);
      },
      cancel(key: string) { cancelled.push(key); },
    },
  };
  const api = humanApprovals(origin, f.transport);
  const controller = new ApprovalController('host', api, () => tuple.attemptId);
  async function activate() {
    controller.activate(true);
    await new Promise<void>(resolve => setImmediate(resolve));
  }
  return { f, api, controller, activate };
}

test('missing native session and untrusted URLs never start a request', async () => {
  const { f } = fixture();
  const absent = humanApprovals(origin);
  assert.equal(absent.unavailable, 'owner_session_unavailable');
  const paused = new ApprovalController('host', absent, () => '');
  paused.activate(false);
  assert.equal(paused.snapshot().issue, absent.unavailable);
  assert.equal(paused.snapshot().readOnly, true);
  await assert.rejects(absent.list(signal), { code: 'owner_session_unavailable' });
  for (const url of ['http://orbis.example.test', 'http://evil.example', 'https://example.org/path', 'https://a@localhost']) {
    await assert.rejects(humanApprovals(url, f.transport).list(signal), { code: 'untrusted_connection' });
  }
  assert.equal(f.calls.length, 0);
  await humanApprovals('http://127.0.0.1:7777', f.transport).list(signal);
  assert.equal(f.calls[0][1], 'http://127.0.0.1:7777/v1/approvals');
});

test('owner requests bind generated routes, exact bodies, origin and native session options', async () => {
  const { f, api } = fixture();
  await api.list(signal);
  await api.secrets(signal);
  await api.respond(id, input, signal);
  await api.check(id, input, signal);
  f.post = async () => ok({ ok: true, request_id: secret.request_id, status: 'submitted' });
  await api.secret(secret.request_id, { value: 'fixture' }, signal);
  f.post = async () => ok({ ok: true, request_id: secret.request_id, status: 'cancelled' });
  await api.secret(secret.request_id, undefined, signal);
  assert.deepEqual(f.calls.map(([, url, o]) => [url.slice(origin.length), o.body && JSON.parse(o.body)]), [
    ['/v1/approvals', undefined], ['/v1/secrets/pending', undefined],
    ['/v1/approvals/' + id + '/respond', input], ['/v1/approvals/' + id + '/check', tuple],
    ['/v1/secrets/' + secret.request_id + '/submit', { value: 'fixture' }],
    ['/v1/secrets/' + secret.request_id + '/cancel', {}],
  ]);
  for (const [, url, opts] of f.calls) {
    assert.equal(new URL(url).origin, origin);
    assert.deepEqual(opts.headers, { Origin: origin, 'Content-Type': 'application/json' });
    assert.equal(opts.credentials, 'same-origin');
    assert.equal(opts.redirect, 'error');
    assert.equal(opts.cache, 'no-store');
    assert.equal(opts.timeoutMs, 25000);
  }
});

test('rejects wrong domains, malformed identifiers and oversized Unicode bodies before transport', async () => {
  const { f, api } = fixture();
  for (const bad of ['apr-1', secret.request_id, id.toUpperCase(), id.slice(1), id + '/', id + '?']) {
    await assert.rejects(api.respond(bad, input, signal), OwnerError);
    await assert.rejects(api.check(bad, tuple, signal), OwnerError);
  }
  for (const bad of [id, 'sec_X', secret.request_id + 'f', 'apr-1']) {
    await assert.rejects(api.secret(bad, undefined, signal), OwnerError);
  }
  await assert.rejects(api.secret(secret.request_id, { value: '猫'.repeat(22000) }, signal), OwnerError);
  await assert.rejects(api.respond(id, { ...input, reply: { ...reply, feedback: 'x'.repeat(32768) } }, signal));
  await assert.rejects(api.check(id, { ...tuple, attemptId: 'a'.repeat(1024) }, signal));
  assert.equal(f.calls.length, 0);
});

test('only matching T3 thread sees card, both views share synchronous lock and exact attempt', async () => {
  const { f, controller: c, activate } = fixture();
  await activate();
  assert.equal(c.snapshot().truncated, true);
  assert.equal(c.snapshot().pending?.[0].id, 'apr-1');
  for (const thread of ['main-console', 'abc', 't3:abcd']) assert.deepEqual(boundCards([card], thread), []);
  const [same] = boundCards(c.snapshot().cards, 't3:abc');
  assert.equal(c.respond(same, { kind: 'approval', decision: 'accept' }), undefined);
  const first = c.respond(same, reply);
  assert.equal(c.attempt(card)?.state, 'sending');
  assert.equal(c.respond(card, reply), undefined);
  assert.equal(c.canReply(card), false);
  await first;
  assert.equal(c.attempt(card)?.state, 'recorded');
  assert.equal(f.calls.filter(([, url]) => url.endsWith('/respond')).length, 1);
  assert.notEqual(c.key(card), c.key({ ...card, revision: 'c'.repeat(64) }));
  assert.notEqual(c.key(card), c.key({ ...card, action_sha256: 'e'.repeat(64) }));
  assert.notEqual(c.key(card), new ApprovalController('other', fixture().api, () => '').key(card));
});

for (const scenario of ['202', 'network', '503', 'receipt mismatch', 'invalid receipt', 'conflict']) {
  test(scenario + ' permits only check, including after refresh', async () => {
    const { f, controller: c, activate } = fixture();
    await activate();
    f.post = async () => {
      if (scenario === 'network') throw new Error('private detail');
      if (scenario === '503') return error(503, 'unknown_failure');
      if (scenario === 'invalid receipt') return ok({});
      if (scenario === 'conflict') return error(409, 'attempt_conflict');
      if (scenario === 'receipt mismatch') return ok({ ...receipt, attemptId: 'other' });
      return { status: 202, data: { ...receipt, status: 'sending' } };
    };
    await c.respond(card, reply);
    assert.deepEqual(c.attempt(card), { id, ...tuple, state: 'unconfirmed' });
    await c.refresh();
    assert.equal(c.respond(card, reply), undefined);
    f.post = async () => ok(receipt);
    const check = c.check(c.key(card));
    assert.equal(c.check(c.key(card)), undefined);
    await check;
    assert.equal(c.attempt(card)?.state, 'recorded');
    assert.deepEqual(f.calls.filter(([, , o]) => o.method === 'POST').map(([, url, o]) =>
      [url.split('/').pop(), JSON.parse(o.body!)]), [['respond', input], ['check', tuple]]);
  });
}

test('A to B to A restores only the original profile and origin attempt', async () => {
  const { f, api } = fixture();
  const session = createApprovalSessions();
  async function enter(uuid: string, url = origin) {
    const c = session({ uuid, url }, api, () => tuple.attemptId);
    c.activate(true);
    await new Promise<void>(resolve => setImmediate(resolve));
    return c;
  }
  const first = await enter('A');
  f.post = async () => { throw new Error(); };
  await first.respond(card, reply);
  first.activate(false);
  const other = await enter('B');
  assert.equal(other.canReply(card), true);
  assert.deepEqual(other.missing(), []);
  other.activate(false);
  assert.equal(session({ uuid: 'A', url: 'https://other.example' }, api, () => '').attempt(card), undefined);
  const back = await enter('A');
  assert.equal(back.canReply(card), false);
  assert.equal(back.attempt(card)?.state, 'unconfirmed');
  f.post = async () => ok(receipt);
  await back.check(back.key(card));
  assert.deepEqual(JSON.parse(f.calls.at(-1)![2].body!), tuple);
  assert.equal(back.attempt(card)?.state, 'recorded');
});

for (const [status, code] of [
  [429, 'reply_busy'], [503, 'replies_stopped'], [503, 't3_rpc_unavailable'], [503, 't3_writer_elsewhere'],
  [503, 't3_unavailable'], [503, 'state_unavailable'], [503, 'auth_unavailable'], [404, 'approval_not_found'],
] as const) {
  test(code + ' releases the attempt for manual retry after refresh', async () => {
    const { f, controller: c, activate } = fixture();
    await activate();
    f.post = async () => error(status, code);
    await c.respond(card, reply);
    assert.equal(c.attempt(card), undefined);
    assert.equal(c.snapshot().issue, code);
    if (code === 'replies_stopped' || status === 404) assert.equal(c.canReply(card), false);
    await c.refresh();
    assert.equal(c.canReply(card), true);
    assert.equal(f.calls.filter(([, , o]) => o.method === 'POST').length, 1);
  });
}

test('a failed check preserves the original attempt until approval_not_found', async () => {
  const { f, controller: c, activate } = fixture();
  await activate();
  f.post = async () => error(409, 'attempt_conflict');
  await c.respond(card, reply);
  f.list = { ...list, t3: { ...list.t3, items: [] } };
  await c.refresh();
  f.post = async () => error(503, 'state_unavailable');
  await c.check(c.key(card));
  assert.equal(c.missing().length, 1);
  f.post = async () => error(404, 'approval_not_found');
  await c.check(c.key(card));
  assert.deepEqual(c.missing(), []);
  assert.equal(c.attempt(card), undefined);
});

test('background, disconnect or switch aborts, wipes, ignores late confirmation and never queues', async () => {
  const { f, controller: c, activate } = fixture();
  await activate();
  let draft = 'private';
  c.onWipe(() => { draft = ''; });
  let finish!: (r: ReturnType<typeof ok>) => void;
  f.post = () => new Promise(resolve => { finish = resolve; });
  const pending = c.respond(card, reply);
  c.activate(false, true);
  assert.equal(draft, '');
  assert.equal(c.snapshot().issue, 'offline');
  assert.equal(c.snapshot().cards.length, 0);
  assert.equal(c.respond(card, reply), undefined);
  assert.deepEqual(f.cancelled, [f.calls.at(-1)![0]]);
  finish(ok(receipt));
  await pending;
  await activate();
  assert.equal(c.attempt(card)?.state, 'unconfirmed');
  assert.equal(f.calls.filter(([, , o]) => o.method === 'POST').length, 1);
  assert.equal(JSON.stringify(c.snapshot()).includes('private'), false);
});

test('ESTOP disables reply and secret entry, leaving cancel enabled and locked while pending', async () => {
  const { f, controller: c, activate } = fixture();
  f.stopped = true;
  await activate();
  assert.equal(c.snapshot().stopped, true);
  assert.equal(c.canReply(card), false);
  await c.secret(secret, 'never send');
  f.post = async () => ok({ ok: true, status: 'cancelled', request_id: secret.request_id });
  const pending = c.secret(secret);
  assert.equal(c.canSecret(secret, true), false);
  await pending;
  assert.deepEqual(c.snapshot().secrets, []);
  assert.deepEqual(f.calls.filter(([, , o]) => o.method === 'POST').map(([, , o]) => o.body), ['{}']);
});

test('T3 secrets and missing enrollment never offer replies, native summary survives', async () => {
  const { f, controller: c, activate } = fixture();
  const external: ApprovalCard = { ...card, body: { kind: 'secret', delivery: 't3_only', label: 'Test', hint: '' } };
  f.list = { ...list, t3: { ...list.t3, items: [external] } };
  await activate();
  assert.equal(c.canReply(external), false);
  f.list.t3.status = 'needs_enrollment';
  await c.refresh();
  assert.equal(c.snapshot().section, 'needs_enrollment');
  assert.deepEqual(c.snapshot().cards, []);
  assert.deepEqual(c.snapshot().pending, list.pending);
});

test('question validation binds modes, required answers and option ids', () => {
  const q = { text: 'Pick', options: [{ id: 'a', label: 'A', description: '' }], required: true, allow_text: false };
  const question: ApprovalCard = { ...card, body: { kind: 'question', questions: [
    { ...q, id: 'one', mode: 'single' }, { ...q, id: 'many', mode: 'multiple' },
    { ...q, id: 'free', mode: 'text', allow_text: true },
  ] } };
  const one = { kind: 'single', question_id: 'one', option_id: 'a' } as const;
  const many = { kind: 'multiple' as const, question_id: 'many', option_ids: ['a'] };
  const free = { kind: 'text', question_id: 'free', text: 'answer' } as const;
  assert.ok(validReply(question, { kind: 'question', answers: [one, many, free] }));
  for (const answers of [[one], [one, many, free, one], [one, many, { ...free, text: ' ' }],
    [one, { ...many, option_ids: ['a', 'a'] }, free], [{ ...one, option_id: 'other' }, many, free]]) {
    assert.equal(validReply(question, { kind: 'question', answers }), false);
  }
});

test('session loss clears drafts and changed cards lose stale controls', async () => {
  const { f, controller: c, activate } = fixture();
  await activate();
  f.post = async () => error(409, 't3_thread_transferred');
  await c.respond(card, reply);
  assert.equal(c.snapshot().issue, 'stale_request');
  assert.equal(c.canReply(card), false);
  await c.refresh();
  let wiped = false;
  c.onWipe(() => { wiped = true; });
  f.post = async () => error(403, 'owner_session_ended');
  await c.respond(card, reply);
  assert.equal(c.snapshot().issue, 'owner_session_required');
  assert.equal(wiped, true);
  assert.equal(c.snapshot().secrets, undefined);
});

test('25 second deadline cancels a hung native request and retains check-only recovery', async t => {
  const { f, controller: c, activate } = fixture();
  await activate();
  t.mock.timers.enable({ apis: ['setTimeout'] });
  f.post = () => new Promise(() => {});
  const pending = c.respond(card, reply);
  t.mock.timers.tick(24999);
  assert.equal(f.cancelled.length, 0);
  t.mock.timers.tick(1);
  await pending;
  assert.deepEqual(f.cancelled, [f.calls.at(-1)![0]]);
  assert.equal(c.attempt(card)?.state, 'unconfirmed');
  assert.equal(c.snapshot().issue, 'offline');
  assert.equal(c.canReply(card), false);
});

test('malformed T3 section leaves the native summary intact', async () => {
  const { f, controller: c, activate } = fixture();
  f.list = { ...list, t3: { ...list.t3, items: [{ ...card, id: 'apr-1' }] } };
  await activate();
  assert.deepEqual(c.snapshot().cards, []);
  assert.deepEqual(c.snapshot().pending, list.pending);
  assert.equal(c.snapshot().section, 't3_unavailable');
});

test('known owner failures map to safe messages without echoing server details', async () => {
  const { f, api } = fixture();
  for (const [status, code, mapped = code] of [
    [401, 'expired', 'owner_session_required'], [403, 'owner_session_ended', 'owner_session_required'],
    [403, 'owner_enrollment_required', 'needs_enrollment'], [403, 'untrusted_connection'],
    [403, 't3_refused'], [404, 'approval_not_found'], [409, 'stale_request'],
    [409, 'review_in_t3', 'stale_request'], [409, 't3_thread_transferred', 'stale_request'],
    [409, 'attempt_conflict'], [429, 'reply_busy'], [503, 'replies_stopped'], [503, 't3_rpc_unavailable'],
    [503, 't3_unavailable'], [503, 't3_writer_elsewhere'], [503, 'state_unavailable'], [503, 'auth_unavailable'],
  ] as const) {
    f.post = async () => ({ status, data: { error: { code, message: 'sensitive' } } });
    await assert.rejects(api.respond(id, input, signal), e =>
      e instanceof OwnerError && e.code === mapped && !e.message.includes('sensitive'));
  }
});

test('secret submission cannot be queued or survive background in controller state', async () => {
  const { f, controller: c, activate } = fixture();
  await activate();
  f.post = () => new Promise(() => {});
  const sending = c.secret(secret, 'memory-only');
  assert.equal(c.canSecret(secret, false), false);
  assert.equal(JSON.stringify(c.snapshot()).includes('memory-only'), false);
  c.activate(false);
  await sending;
  assert.equal(c.snapshot().secrets, undefined);
  assert.deepEqual(f.cancelled, [f.calls.at(-1)![0]]);
  await activate();
  assert.equal(f.calls.filter(([, , opts]) => opts.method === 'POST').length, 1);
});

test('Now shows zero only for a fully loaded empty inbox with no outstanding checks', () => {
  const empty = { epoch: 1, pending: [], cards: [], secrets: [] };
  assert.equal(approvalSummary(empty, 0), '0 pending approvals');
  assert.equal(approvalSummary(empty, 1), null);
  assert.equal(approvalSummary({ ...empty, cards: [card] }, 0), null);
  assert.equal(approvalSummary({ ...empty, secrets: [secret] }, 0), null);
  const pending = [{ ...list.pending[0], category: 'action', requested_at: 'now', requested_by: 'agent', revision: '1' }];
  assert.equal(approvalSummary({ ...empty, pending }, 0), null);
  assert.equal(approvalSummary({ ...empty, pending: undefined }, 0), 'Approvals unavailable');
  assert.equal(approvalSummary({ ...empty, secrets: undefined }, 0), 'Approvals unavailable');
  assert.equal(approvalSummary({ ...empty, loading: true }, 0), 'Loading approvals…');
  assert.equal(approvalSummary({ ...empty, held: true }, 0), 'Loading approvals…');
  assert.equal(approvalSummary({ ...empty, stopped: true }, 0), null);
  assert.equal(approvalSummary({ ...empty, truncated: true }, 0), null);
  assert.equal(approvalSummary({ ...empty, section: 't3_unavailable' }, 0), null);
  assert.equal(approvalSummary({ ...empty, issue: 'offline' }, 0), null);
  assert.equal(approvalSummary({ ...empty, secretIssue: 'owner_session_required' }, 0), null);
});

test('M-02: secret draft is kept for Android submit/paste and wipes on submit or cancel', async () => {
  const { f, controller: c, activate } = fixture();
  await activate();
  const pendingSecret = c.snapshot().secrets![0];
  let resets = 0;
  const draft = createSecretDraft(c, () => { resets++; });

  draft.change('pasted-from-password-manager');
  assert.equal(draft.hasValue(), true);
  assert.equal(resets, 0);

  f.post = async () => ok({ ok: true, request_id: pendingSecret.request_id, status: 'submitted' });
  const submitting = draft.submit(pendingSecret, false);
  assert.equal(draft.hasValue(), false, 'submit must wipe secret buffer synchronously');
  assert.equal(resets, 1);
  await submitting;
  assert.deepEqual(
    f.calls.filter(([, , o]) => o.method === 'POST').map(([, url, o]) => [
      url.slice(origin.length),
      JSON.parse(o.body!),
    ]),
    [['/v1/secrets/' + pendingSecret.request_id + '/submit', { value: 'pasted-from-password-manager' }]],
  );

  await c.refresh();
  const refreshedSecret = c.snapshot().secrets![0];
  draft.change('discard-on-cancel');
  assert.equal(draft.hasValue(), true);
  f.post = async () => ok({ ok: true, request_id: refreshedSecret.request_id, status: 'cancelled' });
  const cancelling = draft.submit(refreshedSecret, true);
  assert.equal(draft.hasValue(), false, 'cancel must wipe secret buffer synchronously');
  assert.equal(resets, 2);
  await cancelling;
  assert.deepEqual(JSON.parse(f.calls.at(-1)![2].body!), {});
  draft.dispose();

  const cardSrc = readFileSync(join(__dirname, '../src/screens/InteractionCard.tsx'), 'utf8');
  assert.match(cardSrc, /createSecretDraft\(controller/);
  assert.doesNotMatch(cardSrc, /onBlur/, 'focus loss must not wipe the draft before Submit onPress fires');
  assert.doesNotMatch(cardSrc, /contextMenuHidden/);
  assert.match(cardSrc, /secureTextEntry/);
  assert.match(cardSrc, /importantForAutofill="noExcludeDescendants"/);
});

test('M-02: transient AppState preserves drafts while explicit background timeout wipes', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  assert.equal(SECRET_BACKGROUND_TIMEOUT_MS, 60_000);
  const { f, controller: c } = fixture();
  let host: ApprovalHostSnapshot = {
    foreground: true,
    active: { key: 'host:1', connection: 'live' },
  };
  const lifecycle = bindApprovalLifecycle(c, () => host, 'host:1');
  lifecycle.sync();
  await new Promise<void>(resolve => setImmediate(resolve));

  let wipes = 0;
  let approvalDraft = '2fa-code-pending';
  c.onWipe(() => {
    wipes++;
    approvalDraft = '';
  });
  const secretDraft = createSecretDraft(c);
  secretDraft.change('totp-protected-secret');

  // 2FA notification shade / password manager switch (< 60s) must preserve drafts across reconnect.
  host = { foreground: false, active: { key: 'host:1', connection: 'paused' } };
  lifecycle.sync();
  t.mock.timers.tick(12_000);
  assert.equal(wipes, 0);
  assert.equal(secretDraft.hasValue(), true);
  assert.equal(approvalDraft, '2fa-code-pending');

  const readsBeforeResume = f.calls.length;
  host = { foreground: true, active: { key: 'host:1', connection: 'paused' } };
  lifecycle.sync();
  host = { foreground: true, active: { key: 'host:1', connection: 'connecting' } };
  lifecycle.sync();
  host = { foreground: true, active: { key: 'host:1', connection: 'live' } };
  lifecycle.sync();
  await new Promise<void>(resolve => setImmediate(resolve));

  assert.equal(wipes, 0, 'returning through paused -> connecting -> live must never wipe drafts');
  assert.equal(secretDraft.hasValue(), true);
  assert.equal(approvalDraft, '2fa-code-pending');
  assert.ok(f.calls.length > readsBeforeResume, 'resuming live connection refreshes inbox');

  // Cancelled background timer must never fire while back in foreground.
  t.mock.timers.tick(SECRET_BACKGROUND_TIMEOUT_MS * 2);
  assert.equal(wipes, 0);
  assert.equal(secretDraft.hasValue(), true);

  // Staying in background past SECRET_BACKGROUND_TIMEOUT_MS wipes secrets and drafts.
  host = { foreground: false, active: { key: 'host:1', connection: 'paused' } };
  lifecycle.sync();
  t.mock.timers.tick(SECRET_BACKGROUND_TIMEOUT_MS - 1);
  assert.equal(wipes, 0);
  assert.equal(secretDraft.hasValue(), true);

  t.mock.timers.tick(1);
  assert.equal(wipes, 1);
  assert.equal(secretDraft.hasValue(), false);
  assert.equal(approvalDraft, '');
  assert.equal(c.snapshot().secrets, undefined);

  secretDraft.dispose();
  lifecycle.dispose();
});

test('M-02: host switch and offline disconnect still wipe immediately during background grace window', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  for (const reason of ['switch', 'offline'] as const) {
    const { controller: c } = fixture();
    let host: ApprovalHostSnapshot = {
      foreground: true,
      active: { key: 'host:1', connection: 'live' },
    };
    const lifecycle = bindApprovalLifecycle(c, () => host, 'host:1');
    lifecycle.sync();
    await new Promise<void>(resolve => setImmediate(resolve));

    const draft = createSecretDraft(c);
    draft.change('ephemeral-secret');
    host = { foreground: false, active: { key: 'host:1', connection: 'paused' } };
    lifecycle.sync();
    t.mock.timers.tick(2_000);
    assert.equal(draft.hasValue(), true);

    host = reason === 'switch'
      ? { foreground: false, switchingTo: 'other', active: { key: 'host:1', connection: 'paused' } }
      : { foreground: false, active: { key: 'host:1', connection: 'offline' } };
    lifecycle.sync();
    assert.equal(draft.hasValue(), false, reason + ' must wipe immediately without waiting for timeout');
    if (reason === 'offline') assert.equal(c.snapshot().issue, 'offline');

    draft.dispose();
    lifecycle.dispose();
  }
});

const settle = () => new Promise<void>(resolve => setImmediate(resolve));

async function lifecycleFixture(now?: () => number) {
  const { f, controller: c } = fixture();
  let host: ApprovalHostSnapshot = { foreground: true, active: { key: 'host:1', connection: 'live' } };
  const lifecycle = bindApprovalLifecycle(c, () => host, 'host:1', SECRET_BACKGROUND_TIMEOUT_MS, now);
  const move = (foreground: boolean, connection: 'connecting' | 'live' | 'paused') => {
    host = { foreground, active: { key: 'host:1', connection } };
    lifecycle.sync();
  };
  lifecycle.sync();
  await settle();
  const draft = createSecretDraft(c);
  draft.change('held-secret');
  const posts = () => f.calls.filter(([, , o]) => o.method === 'POST').length;
  return { f, c, lifecycle, move, draft, posts };
}

test('M-02: resume wipes a secret past the wall-clock deadline even when no timer fired', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] }); // Never ticked: the OS suspended JS timers.
  for (const [elapsed, kept] of [
    [SECRET_BACKGROUND_TIMEOUT_MS - 1, true],
    [SECRET_BACKGROUND_TIMEOUT_MS, false],
    [SECRET_BACKGROUND_TIMEOUT_MS * 10, false],
    [-1, false], // Clock rollback.
  ] as const) {
    for (const connection of ['paused', 'connecting', 'live'] as const) {
      let clock = 1_000_000;
      const { c, lifecycle, move, draft } = await lifecycleFixture(() => clock);
      move(false, 'live');
      clock += elapsed / 2;
      move(false, 'paused'); // A later background event must not restart the deadline.
      clock = 1_000_000 + elapsed;
      move(true, connection);
      assert.equal(draft.hasValue(), kept, `${elapsed}ms then ${connection}`);
      if (!kept && connection !== 'live') assert.equal(c.snapshot().secrets, undefined);
      draft.dispose();
      lifecycle.dispose();
    }
  }
});

test('M-02: paused and connecting keep the draft but block every action until a live refresh', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { f, c, lifecycle, move, draft, posts } = await lifecycleFixture();
  const blocked = (when: string) => {
    const held = c.snapshot().secrets![0];
    assert.equal(c.canSecret(held, false), false, when);
    assert.equal(c.canSecret(held, true), false, when);
    assert.equal(draft.submit(held, false), undefined, when);
    assert.equal(draft.submit(held, true), undefined, when);
    assert.equal(c.canReply(c.snapshot().cards[0]), false, when);
    assert.equal(c.respond(c.snapshot().cards[0], reply), undefined, when);
    assert.equal(draft.hasValue(), true, when + ' keeps the draft');
    assert.equal(posts(), 0, when);
  };
  for (const [foreground, connection] of [
    [false, 'live'], [false, 'paused'], [true, 'paused'], [true, 'connecting'],
  ] as const) {
    move(foreground, connection);
    const reads = f.calls.length;
    await c.refresh(); // A tab change while disconnected must not re-read or re-enable.
    assert.equal(f.calls.length, reads);
    blocked(`${foreground ? 'foreground' : 'background'} ${connection}`);
  }
  move(true, 'live');
  blocked('live but not yet refreshed');
  await settle();
  assert.equal(c.canSecret(c.snapshot().secrets![0], false), true);
  assert.equal(c.canReply(c.snapshot().cards[0]), true);
  assert.equal(draft.hasValue(), true);

  // A reconnect without backgrounding holds too.
  move(true, 'connecting');
  blocked('foreground reconnect');
  move(true, 'live');
  await settle();
  assert.equal(c.canSecret(c.snapshot().secrets![0], false), true);
  draft.dispose();
  lifecycle.dispose();
});

test('M-02: Chat approval cards stay mounted across foreground flips', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { c, lifecycle, move, draft } = await lifecycleFixture();
  for (const [foreground, connection] of [[false, 'paused'], [true, 'connecting'], [true, 'live']] as const) {
    move(foreground, connection);
    assert.equal(boundCards(c.snapshot().cards, 't3:abc').length, 1, `${foreground} ${connection}`);
  }
  await settle();
  assert.equal(boundCards(c.snapshot().cards, 't3:abc').length, 1);
  draft.dispose();
  lifecycle.dispose();

  // No React renderer is installed, so pin the mount gate in source: tab only, never foreground.
  const appSrc = readFileSync(join(__dirname, '../src/App.tsx'), 'utf8');
  const chatSrc = readFileSync(join(__dirname, '../src/screens/ConsoleScreen.tsx'), 'utf8');
  assert.match(appSrc, /shown=\{tab === 'Chat'\} \/>/);
  assert.match(chatSrc, /shown=\{shown\}/);
  assert.match(chatSrc, /\{shown && approvals && thread\.id\.startsWith\('t3:'\) && <ThreadApprovals /);
});

test('M-02: a read or send that straddles a reconnect cannot release the hold early', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { f, c, lifecycle, move, draft } = await lifecycleFixture();
  const request = f.transport.request;
  let gate: Promise<void> | undefined;
  let open = () => {};
  const close = () => { gate = new Promise(resolve => { open = resolve; }); };
  f.transport.request = async (...args) => { const wait = gate; const result = request(...args); await wait; return result; };
  const enabled = () => c.canSecret(c.snapshot().secrets![0], false);

  close();
  const stale = c.refresh();
  move(true, 'connecting');
  move(true, 'live');
  const openStale = open;
  close(); // The replacement read stays in flight.
  openStale();
  await stale;
  await settle();
  assert.equal(enabled(), false, 'a read from before the reconnect must not re-enable actions');
  open();
  await settle();
  assert.equal(enabled(), true);

  gate = undefined;
  f.post = async () => ok(receipt);
  close();
  const sending = c.respond(c.snapshot().cards[0], reply);
  move(true, 'connecting');
  move(true, 'live');
  assert.equal(enabled(), false);
  const openSend = open;
  gate = undefined;
  openSend();
  await sending;
  await settle();
  assert.equal(enabled(), true, 'the refresh deferred by an in-flight send must still run');
  assert.equal(draft.hasValue(), true);
  draft.dispose();
  lifecycle.dispose();
});

test('M-02: ESTOP seen by a read that straddles a reconnect still wipes the typed secret', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { f, c, lifecycle, move, draft } = await lifecycleFixture();
  const request = f.transport.request;
  let open = () => {};
  let gate: Promise<void> | undefined = new Promise(resolve => { open = resolve; });
  f.transport.request = async (...args) => { const wait = gate; const result = request(...args); await wait; return result; };

  f.stopped = true;
  const stale = c.refresh(); // Reads ESTOP active, then stays in flight across the reconnect.
  move(true, 'connecting');
  move(true, 'live');
  f.stopped = false; // ESTOP clears before the replacement read.
  gate = undefined;
  assert.equal(draft.hasValue(), true);
  open();
  await stale;
  await settle();
  assert.equal(c.snapshot().stopped, false);
  assert.equal(c.snapshot().held, false);
  assert.equal(draft.hasValue(), false, 'a confirmed ESTOP must wipe even when its read is discarded');
  draft.dispose();
  lifecycle.dispose();
});
