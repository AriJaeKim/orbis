import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  APPROVAL_CATEGORIES,
  CATEGORY_LABELS,
  CHECK_STATUS_LABEL,
  DECIDED_LABELS,
  DECISION_ERROR_NOTICE,
  DECISION_LABELS,
  DECISION_RECONCILING_NOTICE,
  DECISION_STALE_NOTICE,
  DECISION_UNCONFIRMED_NOTICE,
  READ_ONLY_NOTICE,
  RISK_LABELS,
  UNAVAILABLE_NOTICE,
  countByCategory,
  createDecisionController,
  filterApprovalRequests,
  getDefaultApprovalDecisionStore,
  isApprovalFilter,
  isValidRevision,
  normalizeApprovalRequests,
  type ApprovalDecision,
  type ApprovalFilter,
  type ApprovalRequest,
  type CancelState,
  type DecisionController,
  type DecisionControllerSnapshot,
  type ItemDecisionState,
  type ReconcileDecisionHandler,
  type SubmitDecisionHandler,
} from "./approvalInboxModel";
import { isLiveTauri } from "../../api";
import { noticeFor, secretInteraction, t3Interaction } from "./approvalInteractionModel";
import { MasterDetailPane } from "../MasterDetailPane";
import { InteractionCard, SignInForm } from "./InteractionCard";
import { interactionStore, ownerPendingLabel, useInteractions, type InteractionStore } from "./useInteractions";
import "./approvalInbox.css";

export type { CancelState } from "./approvalInboxModel";

const CANCEL_LABELS: Record<CancelState | "idle", string> = {
  idle: "Cancel request",
  working: "Cancelling…",
  failed: "Cancel failed. Retry",
  cancelled: "Cancelled",
};

export interface ApprovalInboxPanelViewProps {
  /// `null` = unavailable (fail closed): no list, no actions.
  items: readonly ApprovalRequest[] | null;
  filter: ApprovalFilter;
  pendingIds: ReadonlySet<string>;
  failedIds?: ReadonlySet<string>;
  decided?: ReadonlyMap<string, ApprovalDecision>;
  /// Explicit per-item outcome state (`confirmed` | `rejected` | `stale` | `unconfirmed`).
  itemStates?: ReadonlyMap<string, ItemDecisionState>;
  /// False when no handler is wired: actions render disabled.
  canDecide: boolean;
  /// True when an authoritative host reconciliation callback is wired.
  canReconcile?: boolean;
  onFilterChange: (filter: ApprovalFilter) => void;
  onDecide: (id: string, decision: ApprovalDecision, revision?: string) => void;
  onReconcile?: (id: string, revision?: string) => void;
  /// Closes a waiting request so it can never be decided or executed. Omitted: no cancel action.
  onCancel?: (id: string) => void;
  cancelStates?: ReadonlyMap<string, CancelState>;
}

const requestKey = (item: ApprovalRequest) => item.id;

/// Read-only details of one request, including the revision a decision binds to. Decisions stay in the list.
function RequestInspector({ items }: { items: readonly ApprovalRequest[] }) {
  return (
    <details className="ai-inspector">
      <summary>Inspect request details</summary>
      <MasterDetailPane
        items={items}
        getKey={requestKey}
        storageKey="fw:approval-inbox-master-width"
        masterTitle="Requests"
        listAriaLabel="Requests to inspect"
        detailAriaLabel="Request details"
        renderMasterItem={(item) => <span>{item.title} · {RISK_LABELS[item.risk]}</span>}
        renderDetail={(item) => (
          <dl className="ai-meta">
            <dt>Request</dt><dd>{item.id}</dd>
            <dt>Revision</dt><dd>{item.revision ?? "—"}</dd>
            <dt>Category</dt><dd>{CATEGORY_LABELS[item.category]}</dd>
            <dt>Requested by</dt><dd>{item.requestedBy}</dd>
            <dt>Requested at</dt><dd>{item.requestedAt || "—"}</dd>
            <dt>Preview</dt><dd>{item.preview || "—"}</dd>
          </dl>
        )}
      />
    </details>
  );
}

/// Pure view for deterministic SSR testing and the stateful panel.
export function ApprovalInboxPanelView(props: ApprovalInboxPanelViewProps) {
  const {
    items,
    filter,
    pendingIds,
    itemStates,
    canDecide,
    canReconcile = false,
    onFilterChange,
    onDecide,
    onReconcile,
    onCancel,
    cancelStates,
  } = props;

  if (items === null) {
    return (
      <section className="ai-panel" aria-label="Approval inbox" data-state="unavailable">
        <h2 className="ai-title">Approval inbox</h2>
        <p className="ai-notice ai-notice-unavailable" role="status">
          {UNAVAILABLE_NOTICE}
        </p>
      </section>
    );
  }

  const counts = countByCategory(items);
  const visible = filterApprovalRequests(items, filter);
  const filters: ApprovalFilter[] = ["all", ...APPROVAL_CATEGORIES];

  return (
    <section className="ai-panel" aria-label="Approval inbox" data-state="ready">
      <header className="ai-head">
        <h2 className="ai-title">Approval inbox</h2>
        <span className="ai-count" aria-live="polite">
          {counts.all} pending
        </span>
      </header>
      <p className="ai-sub">Human-only decisions. Nothing here is approved automatically.</p>
      {!canDecide && (
        <p className="ai-notice" role="status">
          {READ_ONLY_NOTICE}
        </p>
      )}
      <div className="ai-filters" role="group" aria-label="Filter by category">
        {filters.map((value) => (
          <button
            key={value}
            type="button"
            className="ai-filter"
            aria-pressed={filter === value}
            data-active={filter === value ? "true" : "false"}
            onClick={() => onFilterChange(value)}
          >
            {value === "all" ? "All" : CATEGORY_LABELS[value]} ({counts[value]})
          </button>
        ))}
      </div>
      {visible.length === 0 ? (
        <p className="ai-empty" role="status">
          No pending approvals{filter === "all" ? "" : ` in ${CATEGORY_LABELS[filter]}`}.
        </p>
      ) : (
        <ul className="ai-list">
          {visible.map((item) => {
            const hasValidRevision = isValidRevision(item.revision);
            const rawExplicitState = itemStates?.get(item.id);
            const hasMatchingRevision =
              rawExplicitState !== undefined &&
              isValidRevision(rawExplicitState.revision) &&
              hasValidRevision &&
              rawExplicitState.revision === item.revision;
            const explicitState =
              rawExplicitState !== undefined &&
              (rawExplicitState.status === "confirmed" || rawExplicitState.status === "rejected")
                ? hasMatchingRevision
                  ? rawExplicitState
                  : undefined
                : rawExplicitState;
            const resolvedState: ItemDecisionState | undefined = explicitState;
            const busy = pendingIds.has(item.id);
            const cancel = cancelStates?.get(item.id);
            const actionLocked = busy || cancel === "working" || cancel === "cancelled";
            const isStaleSameRevision =
              resolvedState?.status === "stale" &&
              isValidRevision(resolvedState.revision) &&
              hasValidRevision &&
              resolvedState.revision === item.revision;
            const locked =
              !canDecide || !hasValidRevision || actionLocked || resolvedState?.status === "confirmed" || isStaleSameRevision;
            return (
              <li
                key={item.id}
                className="ai-item"
                data-risk={item.risk}
                data-category={item.category}
                data-revision={item.revision}
              >
                <div className="ai-item-head">
                  <span className="ai-item-title">{item.title}</span>
                  <span className="ai-badge" data-risk={item.risk}>
                    {RISK_LABELS[item.risk]}
                  </span>
                </div>
                <div className="ai-meta">
                  {CATEGORY_LABELS[item.category]} · requested by {item.requestedBy}
                  {item.requestedAt === "" ? "" : ` · ${item.requestedAt}`}
                </div>
                {item.preview !== "" && <p className="ai-preview">{item.preview}</p>}
                {resolvedState?.status === "rejected" && (
                  <p className="ai-notice ai-notice-error" role="alert" data-outcome="rejected">
                    {DECISION_ERROR_NOTICE}
                  </p>
                )}
                {resolvedState?.status === "stale" && (
                  <p className="ai-notice ai-notice-stale" role="alert" data-outcome="stale">
                    {DECISION_STALE_NOTICE}
                  </p>
                )}
                {resolvedState?.status === "confirmed" ? (
                  <p
                    className="ai-decided"
                    role="status"
                    data-decision={resolvedState.decision}
                    data-outcome="confirmed"
                  >
                    {DECIDED_LABELS[resolvedState.decision]}
                  </p>
                ) : resolvedState?.status === "unconfirmed" ? (
                  <>
                    <p className="ai-notice ai-notice-unconfirmed" role="status" data-outcome="unconfirmed">
                      {resolvedState.reconciling || busy ? DECISION_RECONCILING_NOTICE : DECISION_UNCONFIRMED_NOTICE}
                    </p>
                    <div className="ai-actions">
                      <button
                        type="button"
                        className="ai-action"
                        data-action="reconcile"
                        disabled={!canReconcile || resolvedState.reconciling || busy}
                        aria-busy={resolvedState.reconciling || busy}
                        aria-label={`${CHECK_STATUS_LABEL}: ${item.title}`}
                        onClick={() => onReconcile?.(item.id, item.revision)}
                      >
                        {resolvedState.reconciling || busy ? "Checking…" : CHECK_STATUS_LABEL}
                      </button>
                    </div>
                  </>
                ) : (
                  <div className="ai-actions">
                    {(["approve", "reject"] as const).map((decision) => (
                      <button
                        key={decision}
                        type="button"
                        className="ai-action"
                        data-decision={decision}
                        disabled={locked}
                        aria-busy={busy}
                        aria-label={`${DECISION_LABELS[decision]}: ${item.title}`}
                        onClick={() => {
                          if (locked) return;
                          onDecide(item.id, decision, item.revision);
                        }}
                      >
                        {busy ? "Working…" : DECISION_LABELS[decision]}
                      </button>
                    ))}
                    {onCancel && (
                      <button
                        type="button"
                        className="ai-action"
                        data-action="cancel"
                        disabled={actionLocked}
                        aria-busy={cancel === "working"}
                        aria-label={`${CANCEL_LABELS.idle}: ${item.title}`}
                        onClick={() => onCancel(item.id)}
                      >
                        {CANCEL_LABELS[cancel ?? "idle"]}
                      </button>
                    )}
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {visible.length > 0 && <RequestInspector items={visible} />}
    </section>
  );
}

/// T3 requests and native secret prompts. Both need the owner's session, unlike the approvals above.
export function OwnerRequests({ store = interactionStore }: { store?: InteractionStore }) {
  const view = useInteractions(store);
  const { cards, secrets, t3Problem, secretsProblem } = view;
  const problems = new Set([view.stopped ? "replies_stopped" : null, t3Problem, secretsProblem].filter(code => code !== null));
  const signedIn = cards !== null || secrets !== null;
  return (
    <section className="ai-panel" aria-label="Owner requests" data-state={signedIn ? "ready" : "unavailable"}>
      <header className="ai-head">
        <h2 className="ai-title">T3 Approvals &amp; Questions</h2>
        <span className="ai-count" data-count="t3">
          {ownerPendingLabel(view)} pending{view.truncated && cards ? " · More requests in T3" : ""}
        </span>
      </header>
      {[...problems].map(code => (
        <p key={code} className="ai-notice ai-notice-stale" role="alert" data-code={code}>{noticeFor(code)}</p>
      ))}
      {t3Problem === "owner_enrollment_required" && <p className="ai-sub">Settings → Enable Login</p>}
      {view.signInNeeded && <SignInForm store={store} />}
      {cards && cards.length > 0 && (
        <ul className="ai-list" aria-label="T3 requests">
          {cards.map(card => (
            <InteractionCard key={card.id} item={t3Interaction(card)} store={store}
              readOnly={view.stopped || t3Problem !== null} />
          ))}
        </ul>
      )}
      {cards?.length === 0 && t3Problem === null && !view.truncated && <p className="ai-empty">No open T3 requests.</p>}
      <h2 className="ai-title">Owner Secrets</h2>
      {secrets === null ? <p className="ai-empty">Unknown</p> : secrets.length === 0 ? (
        <p className="ai-empty">No secrets requested.</p>
      ) : (
        <ul className="ai-list" aria-label="Secret requests">
          {secrets.map(secret => (
            <InteractionCard key={secret.request_id} item={secretInteraction(secret)} store={store}
              readOnly={view.stopped || secretsProblem !== null} />
          ))}
        </ul>
      )}
      <div className="ai-actions">
        <button type="button" className="ai-action" disabled={view.loading} onClick={() => void store.refresh()}>Refresh</button>
        {isLiveTauri() && signedIn && !view.signInNeeded && (
          <button type="button" className="ai-action" onClick={() => void store.signOut()}>Sign out</button>
        )}
      </div>
    </section>
  );
}

export interface ApprovalInboxPanelProps {
  /// Raw host payload. Anything that is not an array renders the unavailable state.
  requests: unknown;
  /// Records the human decision. A rejected promise is treated as unconfirmed (reconciled against host)
  /// rather than proof nothing changed; raw errors are always discarded.
  onDecision?: SubmitDecisionHandler;
  /// Queries authoritative host status after a lost reply or when the user checks an unconfirmed decision.
  reconcileDecision?: ReconcileDecisionHandler;
  /// Optional caller-owned decision controller. When omitted, the panel uses a controller backed by the
  /// module-level decision store so unconfirmed/confirmed guards survive remounts.
  controller?: DecisionController;
  /// Cancels a waiting request on the host. A rejected promise leaves the request open.
  onCancel?: (id: string) => Promise<unknown>;
}

export function ApprovalInboxPanel({
  requests,
  onDecision,
  reconcileDecision,
  controller: externalController,
  onCancel,
}: ApprovalInboxPanelProps) {
  const items = useMemo(() => normalizeApprovalRequests(requests), [requests]);
  const [filter, setFilter] = useState<ApprovalFilter>("all");

  const onDecisionRef = useRef(onDecision);
  onDecisionRef.current = onDecision;
  const reconcileRef = useRef(reconcileDecision);
  reconcileRef.current = reconcileDecision;
  const externalControllerRef = useRef(externalController);
  externalControllerRef.current = externalController;

  const internalControllerRef = useRef<DecisionController | null>(null);
  const createInternalController = useCallback(
    () =>
      createDecisionController({
        store: getDefaultApprovalDecisionStore(),
        onDecision: (id, decision, meta) => {
          const handler = onDecisionRef.current;
          if (!handler) return { status: "unconfirmed", attemptId: meta.attemptId };
          return handler(id, decision, meta);
        },
        reconcileDecision: (id, context) => {
          const handler = reconcileRef.current;
          if (!handler) return { status: "unconfirmed", attemptId: context.attemptId };
          return handler(id, context);
        },
      }),
    [],
  );

  const activeController =
    externalController ?? (internalControllerRef.current ??= createInternalController());
  const activeControllerRef = useRef<DecisionController>(activeController);
  activeControllerRef.current = activeController;

  const [snapshot, setSnapshot] = useState<DecisionControllerSnapshot>(() =>
    activeController.getSnapshot(),
  );

  // eslint-disable-next-line no-restricted-syntax -- decision-controller subscription, disposed on cleanup.
  useEffect(() => {
    let ctrl = externalController ?? internalControllerRef.current;
    if (!ctrl) {
      ctrl = createInternalController();
      internalControllerRef.current = ctrl;
    }
    activeControllerRef.current = ctrl;
    const unsubscribe = ctrl.subscribe(setSnapshot);
    setSnapshot(ctrl.getSnapshot());
    return () => {
      unsubscribe();
      if (!externalController && internalControllerRef.current === ctrl) {
        ctrl.dispose();
        internalControllerRef.current = null;
      }
    };
  }, [createInternalController, externalController]);

  // eslint-disable-next-line no-restricted-syntax -- tell the external decision controller which items are active.
  useEffect(() => {
    const activeIds = items === null ? null : new Set(items.map((item) => item.id));
    activeControllerRef.current.setActiveItemIds(activeIds);
  }, [items, externalController]);

  const handleDecide = useCallback((id: string, decision: ApprovalDecision, revision?: string) => {
    if (!onDecisionRef.current && !externalControllerRef.current) return;
    if (!isValidRevision(revision)) return;
    void activeControllerRef.current.submit(id, decision, revision);
  }, []);

  const handleReconcile = useCallback((id: string, _revision?: string) => {
    if (!reconcileRef.current && !externalControllerRef.current) return;
    void activeControllerRef.current.reconcile(id);
  }, []);

  return (
    <>
      <ApprovalInboxPanelView
        items={items}
        filter={filter}
        pendingIds={snapshot.pendingIds}
        itemStates={snapshot.states}
        canDecide={onDecision !== undefined}
        canReconcile={reconcileDecision !== undefined}
        onFilterChange={(value) => setFilter(isApprovalFilter(value) ? value : "all")}
        onDecide={handleDecide}
        onReconcile={handleReconcile}
        onCancel={onCancel ? id => void activeControllerRef.current.cancel(id, onCancel) : undefined}
        cancelStates={snapshot.cancelStates}
      />
      <OwnerRequests />
    </>
  );
}
