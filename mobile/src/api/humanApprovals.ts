import { validateServerUrl } from './connection';
import { daemonErrorCode } from './contracts';
import { V1_CLIENT } from '../generated/v1-client';
import type {
  ApprovalCard, ApprovalCheckInput, ApprovalReceipt, ApprovalRespondInput, ApprovalsResponse,
  ApprovalSecretMetadata, ApprovalSecretReceipt, ApprovalSecretsResponse, ApprovalSecretSubmit,
} from '../generated/v1-approvals';

// orbis-owner owns the cookie jar. Only the decoded response body crosses the bridge.
export interface OwnerTransport {
  request(id: string, url: string, options: {
    method: 'GET' | 'POST'; headers: { Origin: string; 'Content-Type': 'application/json' };
    credentials: 'same-origin'; cache: 'no-store'; redirect: 'error'; body?: string; timeoutMs: number;
  }): Promise<{ status: number; data: unknown }>;
  cancel(id: string): void;
}

export const messages = {
  owner_session_unavailable: 'Owner session unavailable on this device. Read only.',
  needs_enrollment: 'Confirm ownership on this computer to answer T3 requests.',
  owner_session_required: 'Owner sign-in required. Sign in with your browser session.',
  untrusted_connection: 'Direct loopback or HTTPS connection required for owner actions.',
  t3_refused: 'T3 refused this reply. Review the request in T3.',
  approval_not_found: 'Request no longer open.',
  stale_request: 'Request changed or moved. Review the updated card before replying.',
  attempt_conflict: 'Another reply attempt is already recorded for this request.',
  reply_busy: 'Another reply is in flight. Wait and check status.',
  replies_stopped: 'Replies paused by Emergency Stop. Clear ESTOP to resume.',
  t3_rpc_unavailable: 'T3 reply channel unavailable. Complete in T3 or retry when T3 reconnects.',
  t3_unavailable: 'T3 requests unavailable. Refresh to check again.',
  t3_writer_elsewhere: 'Another computer is handling T3 replies.',
  state_unavailable: 'Request status unavailable. Refresh to check again.',
  auth_unavailable: 'Owner verification unavailable. Refresh to check again.',
  offline: 'Offline or connection timed out. No replies will be queued.',
  invalid_reply: 'Check the reply and its size before submitting.',
  unsupported: 'This host does not support T3 requests.',
};
export type Issue = keyof typeof messages;
export class OwnerError extends Error {
  constructor(readonly code: Issue, readonly uncertain = false) { super(messages[code]); }
}
function failure(status: number, data: unknown) {
  const value = daemonErrorCode(data);
  let code: Issue = 'state_unavailable';
  if (status === 401 || value === 'owner_session_ended') code = 'owner_session_required';
  else if (value === 'owner_enrollment_required') code = 'needs_enrollment';
  else if (value === 'review_in_t3' || value === 't3_thread_transferred') code = 'stale_request';
  else if (status === 404) code = 'approval_not_found';
  else if (typeof value === 'string' && Object.hasOwn(messages, value)) code = value as Issue;
  else if (status === 403) code = 'owner_session_required';
  else if (status === 400 || status === 413) code = 'invalid_reply';
  const refused = (status === 429 && value === 'reply_busy') ||
    (status === 503 && value !== null && ['replies_stopped', 't3_rpc_unavailable', 't3_writer_elsewhere',
      't3_unavailable', 'state_unavailable', 'auth_unavailable'].includes(value));
  return new OwnerError(code, !refused && (status >= 500 || status === 408 || status === 429 ||
    (status === 404 && value !== 'approval_not_found') || code === 'attempt_conflict'));
}

const t3 = /^t3r-[0-9a-f]{48}$/;
const secret = /^sec_[0-9a-f]{32}$/;
const string = (value: unknown) => typeof value === 'string';
function validCard(card: ApprovalCard) {
  const b = card?.body;
  return card && string(card.id) && t3.test(card.id) && string(card.revision) && /^[a-f0-9]{64}$/.test(card.revision) &&
    (card.expires_at == null || string(card.expires_at)) &&
    string(card.action_sha256) && /^[a-f0-9]{64}$/.test(card.action_sha256) &&
    [card.thread_id, card.project_id, card.run_id, card.requested_at, card.requested_by].every(string) &&
    ['pending', 'sending', 'recorded', 'unconfirmed', 'unavailable'].includes(card.state) &&
    (b?.kind === 'approval' ? [b.title, b.action, b.target, b.scope, b.effect].every(string) &&
      Array.isArray(b.allowed) && b.allowed.every(c => ['accept', 'decline', 'cancel'].includes(c))
      : b?.kind === 'question' ? Array.isArray(b.questions) && b.questions.every(q =>
        string(q?.id) && string(q.text) && ['single', 'multiple', 'text'].includes(q.mode) &&
        typeof q.required === 'boolean' && typeof q.allow_text === 'boolean' && Array.isArray(q.options) &&
        q.options.every(o => string(o?.id) && string(o.label) && string(o.description)))
      : b?.kind === 'secret' && b.delivery === 't3_only' && string(b.label) && string(b.hint));
}
function validSecret(s: ApprovalSecretMetadata) {
  return string(s?.request_id) && secret.test(s.request_id) && string(s.label) && string(s.hint) &&
    string(s.expires_at) && (s.delivery === 'file' || s.delivery === 'token');
}
function requireValid(ok: unknown): asserts ok {
  if (!ok) throw new OwnerError('state_unavailable', true);
}

let serial = 0;
export function humanApprovals(url: string, transport?: OwnerTransport | null) {
  let origin = '';
  try { origin = validateServerUrl(url); } catch { /* Block even opted-in private HTTP profiles. */ }
  const unavailable: Issue | undefined = !origin ? 'untrusted_connection'
    : !transport ? 'owner_session_unavailable' : undefined;

  function request<T>(signal: AbortSignal, input?: object, limit = 1024) {
    let body: string | undefined = JSON.stringify(input);
    input = undefined;
    return async (method: 'POST' | 'GET', path: string) => {
      if (!transport || unavailable) throw new OwnerError(unavailable ?? 'owner_session_unavailable');
      if (signal.aborted) throw new OwnerError('offline', true);
      if (body && new TextEncoder().encode(body).length > limit) throw new OwnerError('invalid_reply');
      const id = 'owner-' + ++serial;
      let abort!: () => void;
      const stopped = new Promise<never>((_, reject) => {
        abort = () => {
          reject(new OwnerError('offline', true));
          try { transport.cancel(id); } catch { /* Still discard a late reply. */ }
        };
      });
      const timer = setTimeout(abort, 25000);
      signal.addEventListener('abort', abort);
      try {
        const pending = transport.request(id, origin + path, {
          method, headers: { Origin: origin, 'Content-Type': 'application/json' },
          credentials: 'same-origin', cache: 'no-store', redirect: 'error', timeoutMs: 25000,
          ...(body && { body }),
        });
        body = undefined;
        const { status, data } = await Promise.race([stopped, pending]);
        if (status !== 200 && !(status === 202 && path.endsWith('/respond'))) {
          if (status < 400 || !Number.isInteger(status)) throw new OwnerError('state_unavailable', true);
          throw failure(status, data);
        }
        requireValid(data && typeof data === 'object');
        return { status, data: data as T };
      } catch (e) {
        throw e instanceof OwnerError ? e : new OwnerError('offline', true);
      } finally {
        clearTimeout(timer);
        signal.removeEventListener('abort', abort);
      }
    };
  }
  async function receipt(id: string, tuple: ApprovalCheckInput, signal: AbortSignal, input?: ApprovalRespondInput) {
    if (!t3.test(id)) throw new OwnerError('approval_not_found');
    const send = request<ApprovalReceipt>(signal, input ?? tuple, input ? 32768 : 1024);
    const { data, status } = input ? await V1_CLIENT.postApprovalsIdRespond(send, id)
      : await V1_CLIENT.postApprovalsIdCheck(send, id);
    requireValid(data.ok === true && data.id === id && data.revision === tuple.revision &&
      data.action_sha256 === tuple.action_sha256 && data.attemptId === tuple.attemptId &&
      ['recorded', 'sending', 'unconfirmed', 'resolved_elsewhere', 'unknown'].includes(data.status));
    return status === 202 ? 'unconfirmed' : data.status;
  }
  return {
    unavailable,
    async list(signal: AbortSignal) {
      const { data } = await V1_CLIENT.getApprovals(request<ApprovalsResponse>(signal));
      requireValid(data.ok === true && Array.isArray(data.pending) && data.pending.every(p =>
        string(p?.id) && p.id.startsWith('apr-') && string(p.title) && string(p.summary) && string(p.risk)));
      const section = data.t3;
      if (section && (!['ok', 'needs_enrollment', 'offline', 'unsupported', 'unavailable'].includes(section.status)
        || typeof section.truncated !== 'boolean' || !Array.isArray(section.items) || !section.items.every(validCard))) {
        return { ...data, t3: null };
      }
      return data;
    },
    async secrets(signal: AbortSignal) {
      const { data } = await V1_CLIENT.getSecretsPending(request<ApprovalSecretsResponse>(signal));
      requireValid(data.ok === true && Array.isArray(data.pending) && data.pending.every(validSecret));
      return data.pending;
    },
    async stopped(signal: AbortSignal) {
      const { data } = await V1_CLIENT.getEstop(request<{ active: boolean; corrupt: boolean }>(signal));
      requireValid(typeof data.active === 'boolean');
      return data.active || data.corrupt === true;
    },
    respond: (id: string, input: ApprovalRespondInput, signal: AbortSignal) => receipt(id, input, signal, input),
    check: (id: string, { revision, action_sha256, attemptId }: ApprovalCheckInput, signal: AbortSignal) =>
      receipt(id, { revision, action_sha256, attemptId }, signal),
    async secret(id: string, input: ApprovalSecretSubmit | undefined, signal: AbortSignal) {
      if (!secret.test(id)) throw new OwnerError('approval_not_found');
      const send = request<ApprovalSecretReceipt>(signal, input ?? {}, input ? 65536 : 1024);
      const expected = input ? 'submitted' : 'cancelled';
      input = undefined;
      const { data } = expected === 'submitted' ? await V1_CLIENT.postSecretsIdSubmit(send, id)
        : await V1_CLIENT.postSecretsIdCancel(send, id);
      requireValid(data.ok === true && data.request_id === id && data.status === expected);
      return data.status;
    },
  };
}
export type OwnerClient = ReturnType<typeof humanApprovals>;
