import type {
  ApprovalCard, ApprovalCheckInput, ApprovalReply, ApprovalSecretMetadata, PendingApproval,
} from '../generated/v1-approvals';
import { OwnerError, type Issue, type OwnerClient } from './humanApprovals';

type Attempt = ApprovalCheckInput & {
  id: string; state: 'sending' | 'unconfirmed' | 'recorded' | 'resolved_elsewhere';
};
type Inbox = {
  pending?: PendingApproval[]; cards: ApprovalCard[]; secrets?: ApprovalSecretMetadata[];
  loading?: boolean; stopped?: boolean; truncated?: boolean; issue?: Issue; section?: Issue;
  secretIssue?: Issue; readOnly?: boolean; held?: boolean; epoch: number;
};
const issue = (e: unknown) => e instanceof OwnerError ? e.code : 'offline';
const sessionIssue = (code?: Issue) => code === 'owner_session_required' || code === 'needs_enrollment'
  || code === 'untrusted_connection' || code === 'owner_session_unavailable';
export function boundCards(cards: ApprovalCard[], thread: string) {
  return cards.filter(c => c.thread_id && thread === 't3:' + c.thread_id);
}

export function validReply(card: ApprovalCard, reply: ApprovalReply) {
  const b = card.body;
  if (reply.kind === 'approval') return b.kind === 'approval' && b.allowed.includes(reply.decision);
  if (b.kind !== 'question' || !reply.answers.length) return false;
  const ids = new Set(reply.answers.map(a => a.question_id));
  return ids.size === reply.answers.length && b.questions.every(q => !q.required || ids.has(q.id)) &&
    reply.answers.every(a => {
      const q = b.questions.find(q => q.id === a.question_id);
      if (!q) return false;
      if (a.kind === 'text') return q.allow_text && !!a.text.trim() && a.text.length <= 2000;
      const options = a.kind === 'single' ? [a.option_id] : a.option_ids;
      return q.mode === a.kind && options.length > 0 && new Set(options).size === options.length &&
        options.every(id => q.options.some(o => o.id === id));
    });
}

export const SECRET_BACKGROUND_TIMEOUT_MS = 60_000;

export type SecretDraft = {
  change: (text: string) => void;
  wipe: () => void;
  submit: (card: ApprovalSecretMetadata, cancel: boolean) => Promise<void> | undefined;
  hasValue: () => boolean;
  dispose: () => void;
};

export function createSecretDraft(
  controller: Pick<ApprovalController, 'canSecret' | 'onWipe' | 'secret'>,
  onReset?: () => void,
): SecretDraft {
  let current = '';
  const wipe = () => {
    current = '';
    onReset?.();
  };
  const unsubscribe = controller.onWipe(wipe);
  return {
    change(text: string) {
      current = text;
    },
    wipe,
    submit(card: ApprovalSecretMetadata, cancel: boolean) {
      if (!controller.canSecret(card, cancel)) return;
      const input = current;
      if (!cancel && !input) return;
      wipe();
      return controller.secret(card, cancel ? undefined : input);
    },
    hasValue: () => current.length > 0,
    dispose() {
      unsubscribe();
      current = '';
    },
  };
}

export type ApprovalHostSnapshot = {
  foreground: boolean;
  switchingTo?: string;
  active?: {
    key: string;
    connection: 'connecting' | 'live' | 'offline' | 'paused';
  };
};

export function bindApprovalLifecycle(
  approvals: Pick<ApprovalController, 'activate' | 'hold' | 'release'>,
  readHost: () => ApprovalHostSnapshot,
  activeKey: string | undefined,
  timeoutMs = SECRET_BACKGROUND_TIMEOUT_MS,
  now: () => number = Date.now,
) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let liveOnce = false;
  let backgroundedAt: number | undefined;

  const stopClock = () => {
    if (timer !== undefined) {
      clearTimeout(timer);
      timer = undefined;
    }
    backgroundedAt = undefined;
  };

  // The OS can suspend JS timers in the background, so the wall clock decides on resume.
  // A clock that moved backwards cannot prove the deadline has not passed.
  const expired = () => {
    if (backgroundedAt === undefined) return false;
    const elapsed = now() - backgroundedAt;
    return elapsed < 0 || elapsed >= timeoutMs;
  };

  const deactivate = (offline = false) => {
    stopClock();
    liveOnce = false;
    approvals.activate(false, offline);
  };

  return {
    sync() {
      const host = readHost();
      const sameHost = !host.switchingTo && !!activeKey && host.active?.key === activeKey;
      if (!sameHost) {
        deactivate(false);
        return;
      }
      const connection = host.active?.connection;
      if (connection === 'offline') {
        deactivate(true);
        return;
      }
      if (!host.foreground) {
        if (!liveOnce) {
          approvals.activate(false, false);
          return;
        }
        approvals.hold();
        backgroundedAt ??= now();
        if (timer === undefined) {
          timer = setTimeout(() => {
            timer = undefined;
            if (!readHost().foreground) deactivate(false);
          }, timeoutMs);
        }
        return;
      }
      if (expired()) deactivate(false);
      stopClock();
      if (connection === 'live') {
        liveOnce = true;
        approvals.activate(true, false);
        approvals.release();
        return;
      }
      if (liveOnce) approvals.hold();
      else approvals.activate(false, false);
    },
    dispose() {
      deactivate(false);
    },
  };
}

export function createApprovalSessions() {
  const hosts = new Map<string, Map<string, Attempt>>();
  return (profile: { uuid: string; url: string }, client: OwnerClient, uuid: () => string) => {
    // Host profiles store normalized origins. A reconnect changes only the session key.
    const key = profile.uuid + ':' + profile.url;
    let attempts = hosts.get(key);
    if (!attempts) hosts.set(key, attempts = new Map());
    return new ApprovalController(key, client, uuid, attempts);
  };
}

export class ApprovalController {
  private listeners = new Set<() => void>();
  private wipes = new Set<() => void>();
  private busy = new Set<string>();
  private session = new AbortController();
  private enabled = false;
  private connected = true;
  private link = 0;
  private state: Inbox;
  constructor(readonly hostKey: string, private client: OwnerClient, private uuid: () => string,
    private attempts = new Map<string, Attempt>()) {
    this.state = this.emptyInbox(0);
  }
  private emptyInbox(epoch: number): Inbox {
    return { cards: [], epoch, issue: this.client.unavailable, readOnly: !!this.client.unavailable };
  }
  snapshot = () => this.state;
  subscribe = (fn: () => void) => {
    this.listeners.add(fn);
    return () => { this.listeners.delete(fn); };
  };
  onWipe = (fn: () => void) => {
    this.wipes.add(fn);
    return () => { this.wipes.delete(fn); };
  };
  private update(change: Partial<Inbox>) {
    this.state = { ...this.state, ...change };
    this.listeners.forEach(fn => fn());
  }
  private wipe() {
    this.wipes.forEach(fn => fn());
    this.state = this.emptyInbox(this.state.epoch + 1);
    this.session.abort();
    this.session = new AbortController();
    this.busy.clear();
    for (const attempt of this.attempts.values()) {
      if (attempt.state === 'sending') attempt.state = 'unconfirmed';
    }
  }
  activate(live: boolean, offline = false) {
    if (this.enabled === live && (live || offline === (this.state.issue === 'offline'))) return;
    this.enabled = live;
    if (live) this.connected = true;
    this.wipe();
    this.update({ issue: offline ? 'offline' : this.client.unavailable });
    if (live) void this.refresh();
  }
  // Keeps the inbox and drafts, but blocks every action until release() and a fresh read.
  hold() {
    if (!this.connected) return;
    this.connected = false;
    this.link++;
    this.update({ held: true });
  }
  release() {
    if (this.connected) return;
    this.connected = true;
    void this.refresh();
  }
  private signOut(code: Issue) {
    this.wipe();
    this.update({ issue: code, readOnly: true });
  }
  refresh = async () => {
    if (!this.enabled || !this.connected || this.state.loading || this.busy.size || this.client.unavailable) return;
    const { epoch } = this.state;
    const { signal } = this.session;
    const { link } = this;
    this.update({ loading: true });
    const guarded = async <T>(request: Promise<T>) => {
      try { return await request; }
      catch (error) {
        if (epoch === this.state.epoch && issue(error) === 'owner_session_required') {
          this.signOut('owner_session_required');
        }
        throw error;
      }
    };
    const [list, secrets, stop] = await Promise.allSettled([
      guarded(this.client.list(signal)), guarded(this.client.secrets(signal)), guarded(this.client.stopped(signal)),
    ]);
    if (epoch !== this.state.epoch) return;
    const errors = [list, secrets, stop].flatMap(r => r.status === 'rejected' ? [issue(r.reason)] : []);
    const stopped = errors.includes('replies_stopped') || (stop.status === 'fulfilled' && stop.value);
    // A confirmed ESTOP wipes drafts even when the rest of this read is discarded as stale.
    if (stopped) this.wipes.forEach(fn => fn());
    // The connection dropped during this read. Discard it and read again once it is back.
    if (link !== this.link) {
      this.update({ loading: false });
      void this.refresh();
      return;
    }
    const data = list.status === 'fulfilled' ? list.value : undefined;
    const t3 = data?.t3;
    const section = t3?.status === 'ok' ? undefined : !t3 || t3.status === 'unavailable'
      ? 't3_unavailable' : t3.status;
    const blocked = errors.find(sessionIssue) ?? (section === 'needs_enrollment' ? section : undefined);
    if (blocked) this.wipes.forEach(fn => fn());
    this.update({
      loading: false, held: false, pending: data?.pending,
      cards: t3?.status === 'ok' && !blocked ? t3.items : [], truncated: !section && t3?.truncated,
      secrets: secrets.status === 'fulfilled' && !blocked ? secrets.value : undefined,
      secretIssue: secrets.status === 'rejected' ? issue(secrets.reason) : undefined,
      stopped, readOnly: !!blocked || stop.status === 'rejected' && !stopped,
      section, issue: blocked ?? (list.status === 'rejected' ? issue(list.reason)
        : stop.status === 'rejected' ? issue(stop.reason) : undefined),
    });
  };
  key(card: ApprovalCard) {
    return JSON.stringify([this.hostKey, card.id, card.revision, card.action_sha256]);
  }
  attempt(card: ApprovalCard) { return this.attempts.get(this.key(card)); }
  missing() {
    // A held inbox still lists outstanding checks, so it never reads as empty.
    if (!this.enabled || this.state.loading || this.state.readOnly) return [];
    return [...this.attempts].filter(([key, a]) => (a.state === 'unconfirmed' || a.state === 'sending')
      && !this.state.cards.some(c => this.key(c) === key));
  }
  private ready() {
    return this.enabled && !this.state.loading && !this.state.readOnly && !this.state.held;
  }
  canReply(card: ApprovalCard) {
    return this.ready() && !this.state.stopped && this.state.cards.includes(card) &&
      card.state === 'pending' && card.body.kind !== 'secret' && !this.attempt(card);
  }
  respond(card: ApprovalCard, reply: ApprovalReply) {
    if (!this.canReply(card) || !validReply(card, reply)) return;
    const { id, revision, action_sha256 } = card;
    const attempt: Attempt = { id, revision, action_sha256, attemptId: this.uuid(), state: 'sending' };
    const key = this.key(card);
    this.attempts.set(key, attempt);
    return this.send(key, attempt, reply);
  }
  check(key: string) {
    const a = this.attempts.get(key);
    if (this.ready() && a?.state === 'unconfirmed') return this.send(key, a);
  }
  private async send(key: string, a: Attempt, reply?: ApprovalReply) {
    const { epoch } = this.state;
    const { signal } = this.session;
    const { revision, action_sha256, attemptId } = a;
    const tuple = { revision, action_sha256, attemptId };
    a.state = 'sending';
    this.busy.add(key);
    this.update({ issue: undefined });
    try {
      const status = await (reply ? this.client.respond(a.id, { ...tuple, reply }, signal)
        : this.client.check(a.id, tuple, signal));
      if (epoch !== this.state.epoch) return;
      a.state = status === 'recorded' || status === 'resolved_elsewhere' ? status : 'unconfirmed';
    } catch (error) {
      if (epoch !== this.state.epoch) return;
      if (error instanceof OwnerError && !error.uncertain && (reply || error.code === 'approval_not_found')) {
        this.attempts.delete(key);
      } else a.state = 'unconfirmed';
      this.failed(error, a.id);
    } finally {
      if (epoch === this.state.epoch) {
        this.busy.delete(key);
        this.update({});
        if (this.state.held) void this.refresh();
      }
    }
  }
  private failed(error: unknown, id: string) {
    const code = issue(error);
    if (sessionIssue(code)) return this.signOut(code);
    const discard = ['stale_request', 'approval_not_found', 't3_refused'].includes(code);
    if (code === 'replies_stopped') this.wipes.forEach(fn => fn());
    this.update({ issue: code, stopped: this.state.stopped || code === 'replies_stopped',
      cards: discard ? this.state.cards.filter(c => c.id !== id) : this.state.cards });
  }
  canSecret(s: ApprovalSecretMetadata, cancel: boolean) {
    return this.ready() && (cancel || !this.state.stopped) && this.state.secrets?.includes(s)
      && !this.busy.has(s.request_id);
  }
  async secret(s: ApprovalSecretMetadata, value?: string) {
    if (!this.canSecret(s, value === undefined) || value === '') return;
    const { epoch } = this.state;
    const id = s.request_id;
    this.busy.add(id);
    this.update({ issue: undefined });
    try {
      const result = this.client.secret(id, value === undefined ? undefined : { value }, this.session.signal);
      value = undefined;
      await result;
      if (epoch === this.state.epoch) this.update({ secrets: this.state.secrets?.filter(item => item !== s) });
    } catch (error) {
      if (epoch !== this.state.epoch) return;
      this.failed(error, id);
      if (epoch === this.state.epoch && issue(error) !== 'replies_stopped') {
        this.update({ secrets: this.state.secrets?.filter(item => item !== s) });
      }
    } finally {
      if (epoch === this.state.epoch) {
        this.busy.delete(id);
        this.update({});
        if (this.state.held) void this.refresh();
      }
    }
  }
}
