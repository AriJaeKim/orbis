/// Human-in-the-Loop Approval Inbox model: pure, framework-free, no I/O.
///
/// Only a human may decide these categories; the inbox never auto-approves. Every function fails closed:
/// malformed host data yields `null` (unavailable) or is dropped, never a guessed approval.

export const APPROVAL_CATEGORIES = [
  "outbound_connector",
  "prod_deploy",
  "coach_lesson",
  "secret_rotation",
  "policy_change",
] as const;
export type ApprovalCategory = (typeof APPROVAL_CATEGORIES)[number];

export const APPROVAL_RISKS = ["low", "medium", "high", "critical"] as const;
export type ApprovalRisk = (typeof APPROVAL_RISKS)[number];

export type ApprovalDecision = "approve" | "reject";
export type ApprovalFilter = "all" | ApprovalCategory;

export interface ApprovalRequest {
  id: string;
  /// Host-issued opaque revision token identifying the exact request payload shown to the operator.
  revision?: string;
  category: ApprovalCategory;
  risk: ApprovalRisk;
  title: string;
  /// Sanitized, length-capped preview. Raw host text never reaches the view.
  preview: string;
  requestedBy: string;
  requestedAt: string;
}

export const CATEGORY_LABELS: Record<ApprovalCategory, string> = {
  outbound_connector: "Outbound connector",
  prod_deploy: "Production deploy",
  coach_lesson: "Coach lesson",
  secret_rotation: "Secret rotation",
  policy_change: "Policy change",
};

export const RISK_LABELS: Record<ApprovalRisk, string> = {
  low: "Low risk",
  medium: "Medium risk",
  high: "High risk",
  critical: "Critical risk",
};

const RISK_RANK: Record<ApprovalRisk, number> = { critical: 0, high: 1, medium: 2, low: 3 };

export const DECISION_LABELS: Record<ApprovalDecision, string> = { approve: "Approve", reject: "Reject" };
export const DECIDED_LABELS: Record<ApprovalDecision, string> = { approve: "Approved", reject: "Rejected" };

/// Fixed text shown when the host explicitly rejects a decision. The rejection reason is never rendered:
/// it can carry a secret or raw host error text.
export const DECISION_ERROR_NOTICE = "The decision could not be recorded. Nothing was changed; try again.";
/// Fixed text shown when the host rejects a submission because the request changed after it was displayed.
export const DECISION_STALE_NOTICE =
  "This request changed before your decision was recorded. Review the latest details and decide again.";
/// Fixed text shown when a transport failure leaves the decision outcome unconfirmed.
export const DECISION_UNCONFIRMED_NOTICE =
  "Decision status could not be confirmed. Check status to verify whether it was recorded.";
export const DECISION_RECONCILING_NOTICE = "Checking decision status with the host…";
export const CHECK_STATUS_LABEL = "Check status";
export const UNAVAILABLE_NOTICE = "Approval inbox unavailable. No approvals can be decided until it reconnects.";
export const READ_ONLY_NOTICE = "Read-only: no decision handler is connected, so approvals are disabled.";

export const MAX_TITLE_LENGTH = 80;
export const MAX_PREVIEW_LENGTH = 240;
export const MAX_FIELD_LENGTH = 64;
export const REDACTED = "[redacted]";
export const LINK_REDACTED = "[link removed]";

const CONTROL_CHARS = /[\u0000-\u001f\u007f-\u009f]+/g;
const HAS_CONTROL_CHARS = /[\u0000-\u001f\u007f-\u009f]/;
const URL_LIKE = /\b(?:[a-z][a-z0-9+.-]*:\/\/|mailto:|www\.)[^\s"'<>]+/gi;
const BEARER = /\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]{6,}/gi;
const PROVIDER_KEY = /\b(?:sk|pk|rk|ghp|gho|ghs|xox[abprs]|AKIA|AIza)[-_A-Za-z0-9]{8,}/g;
const SECRET_NAME =
  "[A-Za-z0-9_.-]*(?:secret|token|password|passwd|passphrase|credential|apikey|api[_-]?key|private[_-]?key|authorization|cookie)[A-Za-z0-9_.-]*";
/// JSON-style `"key": "value"` (quoted key, any scalar value) runs first so the quoted form is fully removed.
const SECRET_JSON = new RegExp(`(["'])(${SECRET_NAME})\\1\\s*:\\s*("(?:[^"\\\\]|\\\\.)*"|'[^']*'|[^\\s,}\\]]+)`, "gi");
const SECRET_ASSIGN = new RegExp(`\\b(${SECRET_NAME})\\s*[:=]\\s*("[^"]*"|'[^']*'|\\S+)`, "gi");
const LONG_OPAQUE = /\b[A-Za-z0-9+/_-]{32,}={0,2}/g;

/// Strip control characters, redact secret-looking values and links, collapse whitespace, cap the length.
export function sanitizePreview(raw: unknown, maxLength: number = MAX_PREVIEW_LENGTH): string {
  if (typeof raw !== "string") return "";
  const cleaned = raw
    .replace(CONTROL_CHARS, " ")
    .replace(URL_LIKE, LINK_REDACTED)
    .replace(BEARER, (_m, scheme: string) => `${scheme} ${REDACTED}`)
    .replace(SECRET_JSON, (_m, _q: string, name: string) => `${name}=${REDACTED}`)
    .replace(SECRET_ASSIGN, (_m, name: string) => `${name}=${REDACTED}`)
    .replace(PROVIDER_KEY, REDACTED)
    .replace(LONG_OPAQUE, REDACTED)
    .replace(/\s+/g, " ")
    .trim();
  return cleaned.length > maxLength ? `${cleaned.slice(0, Math.max(0, maxLength - 1))}…` : cleaned;
}

function isCategory(value: unknown): value is ApprovalCategory {
  return typeof value === "string" && (APPROVAL_CATEGORIES as readonly string[]).includes(value);
}

function isRisk(value: unknown): value is ApprovalRisk {
  return typeof value === "string" && (APPROVAL_RISKS as readonly string[]).includes(value);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/// Validates a host-issued revision token: non-empty, bounded, no control chars, no surrounding whitespace.
export function isValidRevision(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    value.length <= MAX_FIELD_LENGTH &&
    value === value.trim() &&
    !HAS_CONTROL_CHARS.test(value)
  );
}

/// One host record to a safe request, or `null` when it cannot be shown safely (unknown category/risk, no id, or invalid revision).
export function normalizeApprovalRequest(raw: unknown): ApprovalRequest | null {
  if (!isRecord(raw)) return null;
  const { id, category, risk } = raw;
  if (typeof id !== "string" || id.trim() === "" || id.length > MAX_FIELD_LENGTH) return null;
  if (!isCategory(category) || !isRisk(risk)) return null;
  let revision: string | undefined;
  if ("revision" in raw && raw.revision !== undefined) {
    if (!isValidRevision(raw.revision)) return null;
    revision = raw.revision;
  }
  const title = sanitizePreview(raw.title, MAX_TITLE_LENGTH);
  return {
    id: id.trim(),
    ...(revision !== undefined ? { revision } : {}),
    category,
    risk,
    title: title === "" ? CATEGORY_LABELS[category] : title,
    preview: sanitizePreview(raw.summary ?? raw.preview),
    requestedBy: sanitizePreview(raw.requested_by, MAX_FIELD_LENGTH) || "unknown",
    requestedAt: sanitizePreview(raw.requested_at, MAX_FIELD_LENGTH),
  };
}

/// Host payload to pending requests. `null` (unavailable) when the payload is not an array: fail closed.
/// Invalid or duplicate entries are dropped, never repaired; the riskiest request sorts first.
export function normalizeApprovalRequests(raw: unknown): ApprovalRequest[] | null {
  if (!Array.isArray(raw)) return null;
  const seen = new Set<string>();
  const items: ApprovalRequest[] = [];
  for (const entry of raw) {
    const item = normalizeApprovalRequest(entry);
    if (item === null || seen.has(item.id)) continue;
    seen.add(item.id);
    items.push(item);
  }
  return items.sort(
    (a, b) => RISK_RANK[a.risk] - RISK_RANK[b.risk] || a.requestedAt.localeCompare(b.requestedAt),
  );
}

export function filterApprovalRequests(items: readonly ApprovalRequest[], filter: ApprovalFilter): ApprovalRequest[] {
  return filter === "all" ? [...items] : items.filter((item) => item.category === filter);
}

export function countByCategory(items: readonly ApprovalRequest[]): Record<ApprovalFilter, number> {
  const counts = { all: items.length } as Record<ApprovalFilter, number>;
  for (const category of APPROVAL_CATEGORIES) counts[category] = 0;
  for (const item of items) counts[item.category] += 1;
  return counts;
}

export function isApprovalFilter(value: unknown): value is ApprovalFilter {
  return value === "all" || isCategory(value);
}

export function isApprovalDecision(value: unknown): value is ApprovalDecision {
  return value === "approve" || value === "reject";
}

export type DecisionOutcomeStatus = "confirmed" | "rejected" | "stale" | "unconfirmed";

export interface DecisionAttemptMeta {
  readonly attemptId: string;
  readonly revision?: string;
}

export interface ReconcileContext {
  readonly attemptId: string;
  readonly decision: ApprovalDecision;
  readonly revision?: string;
}

export type HostDecisionResponse =
  | {
      readonly status: "confirmed";
      readonly decision: ApprovalDecision;
      readonly attemptId?: string;
      readonly revision?: string;
    }
  | { readonly status: "rejected"; readonly attemptId?: string; readonly revision?: string }
  | {
      readonly status: "stale";
      readonly attemptId?: string;
      readonly revision?: string;
      readonly currentRevision?: string;
    }
  | { readonly status: "unconfirmed"; readonly attemptId?: string; readonly revision?: string };

export type ItemDecisionState =
  | {
      readonly status: "confirmed";
      readonly decision: ApprovalDecision;
      readonly attemptId?: string;
      readonly revision?: string;
    }
  | { readonly status: "rejected"; readonly attemptId?: string; readonly revision?: string }
  | {
      readonly status: "stale";
      readonly attemptId?: string;
      readonly revision?: string;
      readonly currentRevision?: string;
    }
  | {
      readonly status: "unconfirmed";
      readonly decision: ApprovalDecision;
      readonly attemptId: string;
      readonly revision?: string;
      readonly reconciling: boolean;
    };

export type SubmitDecisionHandler = (
  id: string,
  decision: ApprovalDecision,
  meta: DecisionAttemptMeta,
) => Promise<unknown> | unknown;

export type ReconcileDecisionHandler = (
  id: string,
  context: ReconcileContext,
) => Promise<unknown> | unknown;

export type CancelState = "working" | "failed" | "cancelled";

export interface DecisionControllerSnapshot {
  readonly pendingIds: ReadonlySet<string>;
  readonly states: ReadonlyMap<string, ItemDecisionState>;
  readonly cancelStates: ReadonlyMap<string, CancelState>;
}

export type SubmitOutcome = DecisionOutcomeStatus | "ignored";

export interface DecisionStateStore {
  readonly inFlight: Set<string>;
  readonly states: Map<string, ItemDecisionState>;
  readonly cancelStates: Map<string, CancelState>;
  readonly listeners: Set<(snapshot: DecisionControllerSnapshot) => void>;
}

export function createDecisionStore(): DecisionStateStore {
  return {
    inFlight: new Set<string>(),
    states: new Map<string, ItemDecisionState>(),
    cancelStates: new Map<string, CancelState>(),
    listeners: new Set<(snapshot: DecisionControllerSnapshot) => void>(),
  };
}

const defaultApprovalDecisionStore: DecisionStateStore = createDecisionStore();

export function getDefaultApprovalDecisionStore(): DecisionStateStore {
  return defaultApprovalDecisionStore;
}

/// Clears the default module-level decision store between tests. Does not reset the
/// global attemptId sequence so attempt IDs remain strictly monotonic.
export function resetApprovalDecisionStoreForTests(): void {
  defaultApprovalDecisionStore.inFlight.clear();
  defaultApprovalDecisionStore.states.clear();
  defaultApprovalDecisionStore.cancelStates.clear();
  defaultApprovalDecisionStore.listeners.clear();
}

export interface DecisionControllerOptions {
  onDecision?: SubmitDecisionHandler;
  reconcileDecision?: ReconcileDecisionHandler;
  createAttemptId?: (id: string) => string;
  onStateChange?: (snapshot: DecisionControllerSnapshot) => void;
  store?: DecisionStateStore;
  activeItemIds?: ReadonlySet<string> | null;
}

export interface DecisionController {
  getSnapshot(): DecisionControllerSnapshot;
  isPending(id: string): boolean;
  getState(id: string): ItemDecisionState | undefined;
  submit(id: string, decision: ApprovalDecision, revision?: string): Promise<SubmitOutcome>;
  cancel(id: string, handler: (id: string) => Promise<unknown>): Promise<void>;
  reconcile(id: string): Promise<SubmitOutcome>;
  subscribe(listener: (snapshot: DecisionControllerSnapshot) => void): () => void;
  setActiveItemIds(ids: ReadonlySet<string> | null): void;
  dispose(): void;
}

let globalAttemptSeq = 0;
const ATTEMPT_SESSION_NONCE =
  typeof globalThis.crypto?.randomUUID === "function"
    ? globalThis.crypto.randomUUID().replace(/-/g, "").slice(0, 8)
    : `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;

/// Returns a globally monotonic attemptId generator. The sequence never resets across
/// factory calls or component remounts, and the session nonce prevents cross-session collisions.
export function createAttemptIdFactory(): (id: string) => string {
  return (id: string) => {
    globalAttemptSeq += 1;
    return `${id}:${ATTEMPT_SESSION_NONCE}:${globalAttemptSeq}`;
  };
}

/// Normalize a resolved `onDecision` response. Always fails closed to `unconfirmed` unless
/// `expectedRevision` is valid and the host reply echoes BOTH `attemptId === expectedAttemptId`
/// AND `revision === expectedRevision` alongside an explicit valid `confirmed` decision,
/// `rejected`, or `stale`.
export function normalizeSubmitResponse(
  raw: unknown,
  _requestedDecision: ApprovalDecision,
  attemptId: string,
  expectedRevision?: string,
): HostDecisionResponse {
  const validExpectedRev = isValidRevision(expectedRevision) ? expectedRevision : undefined;
  const revField = validExpectedRev !== undefined ? { revision: validExpectedRev } : {};
  if (validExpectedRev === undefined) {
    return { status: "unconfirmed", attemptId };
  }
  if (!isRecord(raw) || typeof raw.status !== "string") {
    return { status: "unconfirmed", attemptId, ...revField };
  }
  if (typeof raw.attemptId !== "string" || raw.attemptId !== attemptId) {
    return { status: "unconfirmed", attemptId, ...revField };
  }
  if (!isValidRevision(raw.revision) || raw.revision !== validExpectedRev) {
    return { status: "unconfirmed", attemptId, ...revField };
  }

  if (raw.status === "confirmed" && isApprovalDecision(raw.decision)) {
    return { status: "confirmed", decision: raw.decision, attemptId, revision: validExpectedRev };
  }
  if (raw.status === "rejected") {
    return { status: "rejected", attemptId, revision: validExpectedRev };
  }
  if (raw.status === "stale") {
    const currentRevision = isValidRevision(raw.currentRevision) ? raw.currentRevision : undefined;
    return {
      status: "stale",
      attemptId,
      revision: validExpectedRev,
      ...(currentRevision !== undefined ? { currentRevision } : {}),
    };
  }
  return { status: "unconfirmed", attemptId, ...revField };
}

/// Normalize an authoritative host status query (`reconcileDecision`). Always fails closed to `unconfirmed`
/// unless `expectedRevision` is valid and the host reply echoes BOTH `attemptId === expectedAttemptId`
/// AND `revision === expectedRevision` alongside a valid `confirmed` decision, `rejected`/`pending`, or `stale`.
export function normalizeReconcileResponse(
  raw: unknown,
  attemptId: string,
  expectedRevision?: string,
): HostDecisionResponse {
  const validExpectedRev = isValidRevision(expectedRevision) ? expectedRevision : undefined;
  const revField = validExpectedRev !== undefined ? { revision: validExpectedRev } : {};
  if (validExpectedRev === undefined) {
    return { status: "unconfirmed", attemptId };
  }
  if (!isRecord(raw) || typeof raw.status !== "string") {
    return { status: "unconfirmed", attemptId, ...revField };
  }
  if (typeof raw.attemptId !== "string" || raw.attemptId !== attemptId) {
    return { status: "unconfirmed", attemptId, ...revField };
  }
  if (!isValidRevision(raw.revision) || raw.revision !== validExpectedRev) {
    return { status: "unconfirmed", attemptId, ...revField };
  }

  if (raw.status === "confirmed" && isApprovalDecision(raw.decision)) {
    return { status: "confirmed", decision: raw.decision, attemptId, revision: validExpectedRev };
  }
  if (raw.status === "rejected" || raw.status === "pending") {
    return { status: "rejected", attemptId, revision: validExpectedRev };
  }
  if (raw.status === "stale") {
    const currentRevision = isValidRevision(raw.currentRevision) ? raw.currentRevision : undefined;
    return {
      status: "stale",
      attemptId,
      revision: validExpectedRev,
      ...(currentRevision !== undefined ? { currentRevision } : {}),
    };
  }
  return { status: "unconfirmed", attemptId, ...revField };
}

/// Reconciling decision controller. Guarantees:
/// - Synchronous double-click guard per item id.
/// - Globally monotonic `attemptId` idempotency token per decision attempt.
/// - Transport failures / rejected promises NEVER assume nothing changed: item enters `unconfirmed` and
///   queries authoritative host status before offering another action.
/// - Confirmed and unconfirmed items block duplicate or opposite submissions (and persist when backed by a shared store).
/// - Stale responses with a mismatched explicit `attemptId` are ignored (keeping the active attempt `unconfirmed`).
/// - Disposed controllers detach listeners and never trigger new reconciliations; late responses for removed items are ignored.
/// - Thrown errors are discarded and never stored or exposed to the view.
export function createDecisionController(options: DecisionControllerOptions): DecisionController {
  const store = options.store ?? createDecisionStore();
  const ownedListeners = new Set<(snapshot: DecisionControllerSnapshot) => void>();
  const makeAttemptId = options.createAttemptId ?? createAttemptIdFactory();
  let disposed = false;
  let activeItemIds: ReadonlySet<string> | null = options.activeItemIds ?? null;

  if (options.onStateChange) {
    ownedListeners.add(options.onStateChange);
    store.listeners.add(options.onStateChange);
  }

  function isItemActive(id: string): boolean {
    return activeItemIds === null || activeItemIds.has(id);
  }

  function snapshot(): DecisionControllerSnapshot {
    return {
      pendingIds: new Set(store.inFlight),
      states: new Map(store.states),
      cancelStates: new Map(store.cancelStates),
    };
  }

  function emit(): void {
    if (store.listeners.size === 0) return;
    const snap = snapshot();
    for (const listener of store.listeners) {
      listener(snap);
    }
  }

  function markUnconfirmedSettled(
    id: string,
    decision: ApprovalDecision,
    attemptId: string,
    revision?: string,
  ): void {
    const active = store.states.get(id);
    if (active?.status === "unconfirmed" && active.attemptId === attemptId && active.reconciling) {
      store.states.set(id, {
        status: "unconfirmed",
        decision,
        attemptId,
        ...(revision !== undefined ? { revision } : {}),
        reconciling: false,
      });
    }
  }

  async function runReconcile(
    id: string,
    decision: ApprovalDecision,
    attemptId: string,
    revision?: string,
  ): Promise<SubmitOutcome> {
    const revField = revision !== undefined ? { revision } : {};
    if (!isItemActive(id)) {
      markUnconfirmedSettled(id, decision, attemptId, revision);
      return "ignored";
    }
    const reconcileHandler = options.reconcileDecision;
    if (disposed || !reconcileHandler) {
      store.states.set(id, {
        status: "unconfirmed",
        decision,
        attemptId,
        ...revField,
        reconciling: false,
      });
      emit();
      return "unconfirmed";
    }

    store.states.set(id, {
      status: "unconfirmed",
      decision,
      attemptId,
      ...revField,
      reconciling: true,
    });
    emit();

    try {
      const context: ReconcileContext =
        revision !== undefined ? { attemptId, decision, revision } : { attemptId, decision };
      const raw = await reconcileHandler(id, context);
      if (!isItemActive(id)) {
        markUnconfirmedSettled(id, decision, attemptId, revision);
        return "ignored";
      }
      const current = store.states.get(id);
      if (current?.status !== "unconfirmed" || current.attemptId !== attemptId) {
        return "ignored";
      }
      const parsed = normalizeReconcileResponse(raw, attemptId, revision);
      if (parsed.attemptId !== undefined && parsed.attemptId !== attemptId) {
        store.states.set(id, {
          status: "unconfirmed",
          decision,
          attemptId,
          ...revField,
          reconciling: false,
        });
        return "unconfirmed";
      }
      const parsedRev = parsed.revision !== undefined ? { revision: parsed.revision } : revField;
      if (parsed.status === "confirmed") {
        store.states.set(id, {
          status: "confirmed",
          decision: parsed.decision,
          attemptId,
          ...parsedRev,
        });
        return "confirmed";
      }
      if (parsed.status === "rejected") {
        store.states.set(id, {
          status: "rejected",
          attemptId,
          ...parsedRev,
        });
        return "rejected";
      }
      if (parsed.status === "stale") {
        store.states.set(id, {
          status: "stale",
          attemptId,
          ...parsedRev,
          ...(parsed.currentRevision !== undefined ? { currentRevision: parsed.currentRevision } : {}),
        });
        return "stale";
      }
      store.states.set(id, {
        status: "unconfirmed",
        decision,
        attemptId,
        ...revField,
        reconciling: false,
      });
      return "unconfirmed";
    } catch {
      if (!isItemActive(id)) {
        markUnconfirmedSettled(id, decision, attemptId, revision);
        return "ignored";
      }
      const current = store.states.get(id);
      if (current?.status === "unconfirmed" && current.attemptId === attemptId) {
        store.states.set(id, {
          status: "unconfirmed",
          decision,
          attemptId,
          ...revField,
          reconciling: false,
        });
      }
      return "unconfirmed";
    }
  }

  return {
    getSnapshot: snapshot,
    isPending: (id) => store.inFlight.has(id),
    getState: (id) => store.states.get(id),

    subscribe(listener) {
      if (disposed) return () => {};
      ownedListeners.add(listener);
      store.listeners.add(listener);
      return () => {
        ownedListeners.delete(listener);
        store.listeners.delete(listener);
      };
    },

    setActiveItemIds(ids) {
      activeItemIds = ids === null ? null : new Set(ids);
    },

    dispose() {
      if (disposed) return;
      disposed = true;
      for (const listener of ownedListeners) {
        store.listeners.delete(listener);
      }
      ownedListeners.clear();
    },

    async cancel(id, handler) {
      if (disposed || !isItemActive(id) || store.inFlight.has(id) || store.cancelStates.get(id) === "cancelled") return;
      // The host cancels by request ID. Keep the lock through remounts and notify the current subscribers.
      store.inFlight.add(id);
      store.cancelStates.set(id, "working");
      emit();
      try {
        await handler(id);
        store.cancelStates.set(id, "cancelled");
      } catch {
        store.cancelStates.set(id, "failed");
      } finally {
        store.inFlight.delete(id);
        emit();
      }
    },

    async submit(id, decision, revision) {
      const submitHandler = options.onDecision;
      if (disposed || !submitHandler || !isItemActive(id) || store.inFlight.has(id)) return "ignored";
      if (!isValidRevision(revision) || store.cancelStates.get(id) === "cancelled") return "ignored";
      const current = store.states.get(id);
      if (current?.status === "unconfirmed") {
        return "ignored";
      }
      if (current?.status === "confirmed") {
        const isSameConfirmedRevision = isValidRevision(current.revision) && current.revision === revision;
        if (isSameConfirmedRevision) return "ignored";
      }
      if (current?.status === "stale") {
        const isSameStaleRevision = isValidRevision(current.revision) && current.revision === revision;
        if (isSameStaleRevision) return "ignored";
      }

      const attemptId = makeAttemptId(id);
      const revField = { revision };
      store.inFlight.add(id);
      if (current?.status === "rejected" || current?.status === "stale" || current?.status === "confirmed") {
        store.states.delete(id);
      }
      emit();

      try {
        let parsed: HostDecisionResponse;
        try {
          const meta: DecisionAttemptMeta =
            revision !== undefined ? { attemptId, revision } : { attemptId };
          const raw = await submitHandler(id, decision, meta);
          parsed = normalizeSubmitResponse(raw, decision, attemptId, revision);
        } catch {
          parsed = { status: "unconfirmed", attemptId, ...revField };
        }

        if (!isItemActive(id)) {
          if (parsed.status === "unconfirmed") {
            store.states.set(id, {
              status: "unconfirmed",
              decision,
              attemptId,
              ...revField,
              reconciling: false,
            });
            return "unconfirmed";
          }
          return "ignored";
        }

        const parsedRev = parsed.revision !== undefined ? { revision: parsed.revision } : revField;
        if (parsed.status === "confirmed") {
          store.states.set(id, {
            status: "confirmed",
            decision: parsed.decision,
            attemptId: parsed.attemptId ?? attemptId,
            ...parsedRev,
          });
          return "confirmed";
        }
        if (parsed.status === "rejected") {
          store.states.set(id, {
            status: "rejected",
            attemptId: parsed.attemptId ?? attemptId,
            ...parsedRev,
          });
          return "rejected";
        }
        if (parsed.status === "stale") {
          store.states.set(id, {
            status: "stale",
            attemptId: parsed.attemptId ?? attemptId,
            ...parsedRev,
            ...(parsed.currentRevision !== undefined ? { currentRevision: parsed.currentRevision } : {}),
          });
          return "stale";
        }
        if (disposed) {
          store.states.set(id, {
            status: "unconfirmed",
            decision,
            attemptId,
            ...revField,
            reconciling: false,
          });
          return "unconfirmed";
        }
        return await runReconcile(id, decision, attemptId, revision);
      } finally {
        store.inFlight.delete(id);
        emit();
      }
    },

    async reconcile(id) {
      if (disposed || !options.reconcileDecision || !isItemActive(id) || store.inFlight.has(id)) return "ignored";
      const current = store.states.get(id);
      if (current?.status !== "unconfirmed") return "ignored";

      store.inFlight.add(id);
      try {
        return await runReconcile(id, current.decision, current.attemptId, current.revision);
      } finally {
        store.inFlight.delete(id);
        emit();
      }
    },
  };
}

export interface RecordedApprovalDecision {
  readonly id: string;
  readonly revision: string;
  readonly attemptId: string;
  readonly decision: ApprovalDecision;
}

export interface RevisionBoundApprovalHost {
  listPending(): ApprovalRequest[];
  upsertPending(raw: unknown): ApprovalRequest | null;
  removePending(id: string): boolean;
  getRecordedDecisions(): readonly RecordedApprovalDecision[];
  submitDecision: SubmitDecisionHandler;
  lookupDecision: ReconcileDecisionHandler;
}

/// Revision-aware host adapter contract & in-memory reference implementation.
/// - Fails closed when `revision` is missing or malformed on pending requests, submissions, or lookups.
/// - Rejects stale submissions (same `id`, different `revision`) with `{ status: "stale", currentRevision }`
///   without recording any decision against the newer revision.
/// - Matches lost-reply reconciliation strictly on `(id, revision, attemptId)` so decisions never cross revisions.
export function createRevisionBoundApprovalHost(initialRequests: readonly unknown[] = []): RevisionBoundApprovalHost {
  const pending = new Map<string, ApprovalRequest>();
  const recorded: RecordedApprovalDecision[] = [];

  function findRecordedByAttempt(
    id: string,
    revision: string,
    attemptId: string,
  ): RecordedApprovalDecision | undefined {
    return recorded.find(
      (entry) => entry.id === id && entry.revision === revision && entry.attemptId === attemptId,
    );
  }

  function findRecordedByRevision(id: string, revision: string): RecordedApprovalDecision | undefined {
    return recorded.find((entry) => entry.id === id && entry.revision === revision);
  }

  function upsertPending(raw: unknown): ApprovalRequest | null {
    const normalized = normalizeApprovalRequest(raw);
    if (normalized === null || !isValidRevision(normalized.revision)) return null;
    pending.set(normalized.id, normalized);
    return normalized;
  }

  for (const entry of initialRequests) {
    upsertPending(entry);
  }

  return {
    listPending(): ApprovalRequest[] {
      return [...pending.values()].sort(
        (a, b) => RISK_RANK[a.risk] - RISK_RANK[b.risk] || a.requestedAt.localeCompare(b.requestedAt),
      );
    },

    upsertPending,

    removePending(id: string): boolean {
      return pending.delete(id);
    },

    getRecordedDecisions(): readonly RecordedApprovalDecision[] {
      return [...recorded];
    },

    submitDecision(id, decision, meta): HostDecisionResponse {
      if (!isApprovalDecision(decision) || !isValidRevision(meta.revision)) {
        return { status: "rejected", attemptId: meta.attemptId };
      }
      const revision = meta.revision;
      const existingAttempt = findRecordedByAttempt(id, revision, meta.attemptId);
      if (existingAttempt) {
        return {
          status: "confirmed",
          decision: existingAttempt.decision,
          attemptId: meta.attemptId,
          revision,
        };
      }
      if (findRecordedByRevision(id, revision)) {
        return { status: "rejected", attemptId: meta.attemptId, revision };
      }
      const current = pending.get(id);
      if (!current || !isValidRevision(current.revision)) {
        return { status: "rejected", attemptId: meta.attemptId, revision };
      }
      if (current.revision !== revision) {
        return {
          status: "stale",
          attemptId: meta.attemptId,
          revision,
          currentRevision: current.revision,
        };
      }
      recorded.push({ id, revision, attemptId: meta.attemptId, decision });
      pending.delete(id);
      return {
        status: "confirmed",
        decision,
        attemptId: meta.attemptId,
        revision,
      };
    },

    lookupDecision(id, context): HostDecisionResponse {
      if (!isValidRevision(context.revision)) {
        return { status: "unconfirmed", attemptId: context.attemptId };
      }
      const revision = context.revision;
      const matched = findRecordedByAttempt(id, revision, context.attemptId);
      if (matched) {
        return {
          status: "confirmed",
          decision: matched.decision,
          attemptId: context.attemptId,
          revision,
        };
      }
      const current = pending.get(id);
      if (current && isValidRevision(current.revision)) {
        if (current.revision !== revision) {
          return {
            status: "stale",
            attemptId: context.attemptId,
            revision,
            currentRevision: current.revision,
          };
        }
        return { status: "rejected", attemptId: context.attemptId, revision };
      }
      return { status: "rejected", attemptId: context.attemptId, revision };
    },
  };
}

export type DecisionOutcome = "done" | "failed" | "ignored";

export interface DecisionGuard {
  isPending(id: string): boolean;
  /// Run `handler` once per id at a time. A second call while one is in flight is `ignored`, not queued.
  run(id: string, handler: () => Promise<unknown> | unknown): Promise<DecisionOutcome>;
}

/// Synchronous double-click guard: marks the id in flight before the first await, so two clicks in the same
/// tick can never both reach the host. Rejection (or a throw) is `failed`; the error itself is discarded.
export function createDecisionGuard(): DecisionGuard {
  const inFlight = new Set<string>();
  return {
    isPending: (id) => inFlight.has(id),
    async run(id, handler) {
      if (inFlight.has(id)) return "ignored";
      inFlight.add(id);
      try {
        await handler();
        return "done";
      } catch {
        return "failed";
      } finally {
        inFlight.delete(id);
      }
    },
  };
}
