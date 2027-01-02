import { useSyncExternalStore } from "react";
import { isLiveTauri } from "../../api";
import type { ApprovalAvailability, ApprovalCard, ApprovalReply, ApprovalSecretMetadata } from "../../generated/v1-approvals";
import { ownerApi, subscribeOwnerLogout, type OwnerApi } from "../../humanApprovals";
import { isPageHidden } from "../../useIdlePreload";
import {
  READY, SIGN_IN_CODES, afterCheckError, afterReceipt, afterRespondError, afterSecretError, isBusy, stateFor, toOwnerError,
  type Attempt, type InteractionState,
} from "./approvalInteractionModel";

export const POLL_MS = 5_000;
export const BACKOFF_MS = 30_000;

export interface InteractionSnapshot {
  /** `null`: not known. It is never shown as zero. */
  cards: readonly ApprovalCard[] | null;
  truncated: boolean;
  /** Why T3 requests cannot be answered now. The last known cards stay visible but read-only. */
  t3Problem: string | null;
  secrets: readonly ApprovalSecretMetadata[] | null;
  secretsProblem: string | null;
  signInNeeded: boolean;
  /** Emergency Stop refused a reply. Lasts until the owner refreshes. */
  stopped: boolean;
  loading: boolean;
  states: ReadonlyMap<string, InteractionState>;
}

const INITIAL: InteractionSnapshot = {
  cards: null, truncated: false, t3Problem: null, secrets: null, secretsProblem: null,
  signInNeeded: false, stopped: false, loading: false, states: new Map(),
};
/** Without these the owner cannot act, so cards and drafts are removed. */
const HIDE_CODES: ReadonlySet<string> = new Set([...SIGN_IN_CODES, "owner_enrollment_required"]);
const OFFLINE_CODES: ReadonlySet<string> = new Set(["daemon_offline", "daemon_shutting_down"]);
const AVAILABILITY_CODES: Record<Exclude<ApprovalAvailability, "ok">, string> = {
  offline: "t3_unavailable",
  unavailable: "t3_unavailable",
  unsupported: "t3_unsupported",
  needs_enrollment: "owner_enrollment_required",
};

/** One store serves the inbox and every open thread, so a click in one locks the other at once. */
export class InteractionStore {
  private view = INITIAL;
  private readonly listeners = new Set<() => void>();
  private timer: ReturnType<typeof setTimeout> | undefined;
  private reading: Promise<void> | null = null;
  private activeLoadSession = -1;
  private activeLoadInvalidated = false;
  private pendingFreshLoad = false;
  private daemonOffline = false;
  /** Changes on sign-in, sign-out and a refusal that hides the cards, so an older read cannot publish. */
  private session = 0;
  private signingOut = false;

  constructor(private readonly api: OwnerApi = ownerApi) {
    if (api === ownerApi) {
      subscribeOwnerLogout(() => {
        if (!this.signingOut) this.clearSession("owner_session_required");
      });
    }
  }

  readonly getSnapshot = () => this.view;

  readonly subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    if (this.listeners.size === 1) {
      document.addEventListener("visibilitychange", this.onVisible);
      if (isPageHidden()) {
        if (isLiveTauri()) this.clearSession("owner_session_required");
      } else {
        void this.poll();
      }
    }
    return () => {
      this.listeners.delete(listener);
      if (this.listeners.size > 0) return;
      document.removeEventListener("visibilitychange", this.onVisible);
      this.clearPollTimer();
    };
  };

  private clearPollTimer() {
    if (this.timer !== undefined) {
      clearTimeout(this.timer);
      this.timer = undefined;
    }
  }

  private armNextPoll() {
    this.clearPollTimer();
    if (this.listeners.size === 0 || isPageHidden()) return;
    const failing = this.view.t3Problem !== null || this.view.secretsProblem !== null;
    this.timer = setTimeout(() => void this.poll(), failing ? BACKOFF_MS : POLL_MS);
  }

  private readonly onVisible = () => {
    if (isPageHidden()) {
      this.pendingFreshLoad = false;
      if (this.reading) this.activeLoadInvalidated = true;
      this.clearPollTimer();
      if (isLiveTauri()) {
        this.clearSession("owner_session_required");
      }
      return;
    }
    void this.poll();
  };

  private async poll() {
    this.clearPollTimer();
    if (!isPageHidden()) await this.read();
    this.armNextPoll();
  }

  private publish(patch: Partial<InteractionSnapshot>) {
    this.view = { ...this.view, ...patch };
    for (const listener of [...this.listeners]) listener();
  }

  private setState(id: string, state: InteractionState) {
    this.publish({ states: new Map(this.view.states).set(id, state) });
  }

  private retainUnconfirmedAttempts(): Map<string, InteractionState> {
    const next = new Map<string, InteractionState>();
    for (const [id, state] of this.view.states) {
      if (!state.attempt) continue;
      if (state.phase === "unconfirmed" || state.phase === "sending" || state.phase === "checking") {
        const { revision, action_sha256, attemptId } = state.attempt;
        next.set(id, {
          phase: "unconfirmed",
          attempt: { revision, action_sha256, attemptId },
          notice: state.phase === "unconfirmed" && state.notice === "no_record" ? "no_record" : "unconfirmed",
        });
      }
    }
    return next;
  }

  private demoteBusyAttempts(): Map<string, InteractionState> {
    const next = new Map(this.view.states);
    for (const [id, state] of next) {
      if (!isBusy(state)) continue;
      if (state.attempt) {
        const { revision, action_sha256, attemptId } = state.attempt;
        next.set(id, {
          phase: "unconfirmed",
          attempt: { revision, action_sha256, attemptId },
          notice: "unconfirmed",
        });
      } else {
        next.set(id, { phase: "unconfirmed", notice: "secret_unconfirmed" });
      }
    }
    return next;
  }

  /** Clears local owner session state and cached cards/secrets/drafts immediately, retaining unconfirmed attempts. */
  clearSession(code = "owner_session_required") {
    this.session += 1;
    this.pendingFreshLoad = false;
    if (this.reading) this.activeLoadInvalidated = true;
    this.clearPollTimer();
    this.publish({
      cards: null,
      truncated: false,
      secrets: null,
      t3Problem: code,
      secretsProblem: code,
      signInNeeded: SIGN_IN_CODES.has(code),
      stopped: false,
      loading: false,
      states: this.retainUnconfirmedAttempts(),
    });
    this.armNextPoll();
  }

  /** Syncs store state across daemon offline/online transitions. */
  syncOnline(online: boolean) {
    if (!online) {
      this.daemonOffline = true;
      this.session += 1;
      this.pendingFreshLoad = false;
      if (this.reading) this.activeLoadInvalidated = true;
      this.clearPollTimer();
      this.publish({
        cards: null,
        truncated: false,
        secrets: null,
        loading: false,
        stopped: false,
        t3Problem: "daemon_offline",
        secretsProblem: "daemon_offline",
        signInNeeded: false,
        states: this.retainUnconfirmedAttempts(),
      });
      this.armNextPoll();
      return;
    }
    const wasOffline =
      this.daemonOffline
      || (this.view.t3Problem !== null && OFFLINE_CODES.has(this.view.t3Problem))
      || (this.view.secretsProblem !== null && OFFLINE_CODES.has(this.view.secretsProblem));
    this.daemonOffline = false;
    if (!wasOffline) return;
    if ((this.listeners.size > 0 || this.reading !== null) && !isPageHidden()) {
      void this.poll();
    } else {
      this.publish({
        t3Problem: this.view.t3Problem && OFFLINE_CODES.has(this.view.t3Problem) ? null : this.view.t3Problem,
        secretsProblem: this.view.secretsProblem && OFFLINE_CODES.has(this.view.secretsProblem)
          ? null
          : this.view.secretsProblem,
      });
    }
  }

  stateOf(id: string): InteractionState {
    const card = this.view.cards?.find(row => row.id === id);
    const state = this.view.states.get(id);
    return card ? stateFor(state, card) : state ?? READY;
  }

  /** Reads the lists again. It never sends a reply. */
  async refresh() {
    this.publish({ stopped: false });
    if (this.reading) this.activeLoadInvalidated = true;
    await this.poll();
  }

  /** One read at a time. A caller that arrives meanwhile shares it, or queues a fresh read if obsolete. */
  read(): Promise<void> {
    if (this.reading) {
      if (this.activeLoadInvalidated || this.activeLoadSession !== this.session) {
        this.pendingFreshLoad = true;
      }
      return this.reading;
    }
    this.reading = this.runReadLoop().finally(() => {
      this.reading = null;
      this.activeLoadSession = -1;
      this.activeLoadInvalidated = false;
    });
    return this.reading;
  }

  private async runReadLoop() {
    do {
      this.pendingFreshLoad = false;
      this.activeLoadSession = this.session;
      this.activeLoadInvalidated = false;
      await this.load();
    } while (this.pendingFreshLoad && !this.daemonOffline && !isPageHidden());
    this.pendingFreshLoad = false;
  }

  private async load() {
    const session = this.session;
    // A secret whose result was unknown before this read can be judged by it.
    const lost = [...this.view.states].filter(([id, state]) => id.startsWith("sec_") && state.phase === "unconfirmed");
    const stale = [...this.view.states].filter(([id, state]) => id.startsWith("t3r-") && state.phase === "stale");
    this.publish({ loading: true });
    const [t3, secrets] = await Promise.allSettled([this.api.t3Requests(), this.api.secrets()]);
    if (session !== this.session) {
      if (this.view.loading) this.publish({ loading: false });
      return;
    }
    const patch: Partial<InteractionSnapshot> = { loading: false };
    if (t3.status === "rejected") patch.t3Problem = toOwnerError(t3.reason).code;
    else if (t3.value === null) patch.t3Problem = "owner_session_required";
    else if (t3.value.status !== "ok") patch.t3Problem = AVAILABILITY_CODES[t3.value.status];
    else Object.assign(patch, { t3Problem: null, cards: t3.value.items, truncated: t3.value.truncated });
    if (secrets.status === "rejected") patch.secretsProblem = toOwnerError(secrets.reason).code;
    else Object.assign(patch, { secretsProblem: null, secrets: secrets.value });
    if (patch.t3Problem && HIDE_CODES.has(patch.t3Problem)) {
      patch.cards = null;
      patch.truncated = false;
    }
    if (patch.secretsProblem && HIDE_CODES.has(patch.secretsProblem)) patch.secrets = null;
    patch.signInNeeded = [patch.t3Problem, patch.secretsProblem].some(code => !!code && SIGN_IN_CODES.has(code));
    const states = new Map(this.view.states);
    if (!patch.t3Problem) {
      // The daemon still lists this exact card, so it can be reviewed again. The notice stays.
      for (const [id, before] of stale) {
        if (states.get(id) === before) states.set(id, { phase: "ready", notice: before.notice });
      }
    }
    if (secrets.status === "fulfilled") {
      for (const [id, before] of lost) {
        if (states.get(id) === before) states.set(id, { phase: "ready", notice: "secret_still_open" });
      }
    }
    // Forget requests that a complete list no longer has.
    const open = new Set((patch.cards ?? []).map(card => card.id));
    const openSecrets = new Set((patch.secrets ?? []).map(secret => secret.request_id));
    for (const [id, state] of states) {
      const complete = id.startsWith("sec_") ? !patch.secretsProblem : !patch.t3Problem && !patch.truncated;
      if (complete && !isBusy(state) && !open.has(id) && !openSecrets.has(id)) states.delete(id);
    }
    this.publish({ ...patch, states });
  }

  /** Applies what a refused action says about the session it was sent in. A newer session is unaffected. */
  private noteRefusal(code: string, session: number) {
    if (session !== this.session) return;
    if (code === "replies_stopped") this.publish({ stopped: true });
    if (HIDE_CODES.has(code)) {
      this.clearSession(code);
      return;
    }
    if (OFFLINE_CODES.has(code)) {
      this.daemonOffline = true;
      this.session += 1;
      this.pendingFreshLoad = false;
      if (this.reading) this.activeLoadInvalidated = true;
      this.clearPollTimer();
      this.publish({
        loading: false,
        t3Problem: code,
        secretsProblem: code,
        signInNeeded: false,
        states: this.demoteBusyAttempts(),
      });
      this.armNextPoll();
    }
  }

  async respond(card: ApprovalCard, reply: ApprovalReply) {
    const current = this.view.cards?.find(row => row.id === card.id);
    if (this.stateOf(card.id).phase !== "ready" || this.view.stopped || this.view.t3Problem !== null) return;
    if (current?.state !== "pending" || current.revision !== card.revision || current.action_sha256 !== card.action_sha256) return;
    const attempt: Attempt = { revision: card.revision, action_sha256: card.action_sha256, attemptId: crypto.randomUUID() };
    const session = this.session;
    // Lock every mounted copy before the first await.
    this.setState(card.id, { phase: "sending", attempt });
    try {
      const receipt = await this.api.respond(card.id, { ...attempt, reply });
      if (session === this.session) this.setState(card.id, afterReceipt(receipt, attempt));
    } catch (raw) {
      const error = toOwnerError(raw);
      if (session === this.session) this.setState(card.id, afterRespondError(error, attempt));
      this.noteRefusal(error.code, session);
    }
  }

  /** Looks up the saved attempt. It never sends the reply again. */
  async check(id: string) {
    const { phase, attempt } = this.stateOf(id);
    if (phase !== "unconfirmed" || !attempt) return;
    const session = this.session;
    this.setState(id, { phase: "checking", attempt });
    try {
      const receipt = await this.api.check(id, attempt);
      if (session === this.session) this.setState(id, afterReceipt(receipt, attempt));
    } catch (raw) {
      const error = toOwnerError(raw);
      if (session === this.session) this.setState(id, afterCheckError(error, attempt));
      this.noteRefusal(error.code, session);
    }
  }

  submitSecret(id: string, value: string) {
    if (this.view.stopped) return Promise.resolve();
    return this.finishSecret(id, () => this.api.submitSecret(id, value));
  }

  /** Allowed during Emergency Stop, because it only closes the prompt. */
  cancelSecret(id: string) {
    return this.finishSecret(id, () => this.api.cancelSecret(id));
  }

  private async finishSecret(id: string, action: () => Promise<unknown>) {
    // A failed or outdated list cannot show that the prompt is still open.
    const listed = this.view.secretsProblem === null && this.view.secrets?.some(row => row.request_id === id);
    if (!listed || this.stateOf(id).phase !== "ready") return;
    const session = this.session;
    this.setState(id, { phase: "sending" });
    try {
      await action();
      if (session === this.session) this.setState(id, { phase: "recorded" });
    } catch (raw) {
      const error = toOwnerError(raw);
      if (session === this.session) this.setState(id, afterSecretError(error));
      this.noteRefusal(error.code, session);
    }
  }

  /** Returns a notice code, or `null` when signed in. */
  async signIn(username: string, password: string): Promise<string | null> {
    this.session += 1;
    this.pendingFreshLoad = false;
    if (this.reading) this.activeLoadInvalidated = true;
    if ([...this.view.states.values()].some(isBusy)) {
      this.publish({ states: this.demoteBusyAttempts() });
    }
    try {
      await this.api.signIn(username, password);
    } catch (raw) {
      const { code } = toOwnerError(raw);
      if (OFFLINE_CODES.has(code)) {
        this.daemonOffline = true;
        this.publish({ loading: false, t3Problem: code, secretsProblem: code, signInNeeded: false });
      }
      // Here a plain 401 means the password was wrong, not that a session is missing.
      return code === "unauthorized" ? "invalid_login" : code;
    }
    this.daemonOffline = false;
    this.session += 1;
    await this.refresh();
    return null;
  }

  async signOut() {
    this.signingOut = true;
    this.clearSession("owner_session_required");
    try {
      await this.api.signOut();
    } catch (raw) {
      const { code } = toOwnerError(raw);
      if (OFFLINE_CODES.has(code)) {
        this.publish({ t3Problem: code, secretsProblem: code, signInNeeded: false });
      }
    } finally {
      this.signingOut = false;
    }
  }
}

export const interactionStore = new InteractionStore();

export function useInteractions(store: InteractionStore = interactionStore): InteractionSnapshot {
  return useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot);
}

/** Text for a badge. Anything that is not a complete list says so. */
export function ownerPendingLabel({ cards, truncated, t3Problem }: InteractionSnapshot): string {
  if (cards === null || t3Problem !== null) return "Unknown";
  const pending = cards.filter(card => card.state === "pending").length;
  return `${pending}${truncated ? "+" : ""}`;
}
