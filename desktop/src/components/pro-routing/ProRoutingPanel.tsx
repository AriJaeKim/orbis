import { useMemo, useState } from "react";
import {
  addCustomRule,
  applyDraft,
  createProRoutingState,
  deleteRule,
  discardDraft,
  evaluateRoute,
  FLEET_LIMIT_FIELDS,
  formatLimit,
  isDirty,
  isOffloadTarget,
  OFFLOAD_TARGET_LABELS,
  OFFLOAD_TARGETS,
  formatFallbackChain,
  parseFallbackChain,
  reorderRule,
  resetDefaults,
  sortRulesByPriority,
  updateRule,
  validateConfig,
  validateLimitInput,
  type FleetLimitKey,
  type FleetLimits,
  type OffloadTarget,
  type ProRoutingConfig,
  type ProRoutingState,
  type RoutingRule,
} from "./proRoutingModel";
import { ModelMultiSelect, ModelSelect } from "./ModelPickers";
import "./proRouting.css";

export type LimitRawInputs = Record<FleetLimitKey, string>;

export function limitsToRawInputs(limits: FleetLimits): LimitRawInputs {
  return {
    maxOpenPrs: limits.maxOpenPrs === null ? "" : String(limits.maxOpenPrs),
    maxConcurrentAgents: limits.maxConcurrentAgents === null ? "" : String(limits.maxConcurrentAgents),
    maxBacklogItems: limits.maxBacklogItems === null ? "" : String(limits.maxBacklogItems),
    maxQueueDepth: limits.maxQueueDepth === null ? "" : String(limits.maxQueueDepth),
    maxHourlyDelegates: limits.maxHourlyDelegates === null ? "" : String(limits.maxHourlyDelegates),
  };
}

export interface ProRoutingPanelViewProps {
  draft: ProRoutingConfig;
  committed: ProRoutingConfig;
  limitInputs: LimitRawInputs;
  limitInputErrors: Record<FleetLimitKey, string | null>;
  dryRunTask: string;
  newRuleName: string;
  newRuleTaskMatch: string;
  newRulePrimaryProvider: string;
  newRuleFallbackChain: string;
  newRuleOffloadTarget: OffloadTarget;
  newRuleError: string | null;
  onApply: () => void;
  /// False when no host apply callback is mounted: Apply is disabled and nothing is claimed as applied.
  hostApplyAvailable?: boolean;
  onDiscard: () => void;
  onResetDefaults: () => void;
  onToggleRule: (id: string, enabled: boolean) => void;
  onUpdateRuleField: (
    id: string,
    patch: Partial<Omit<RoutingRule, "id" | "builtIn">>,
  ) => void;
  onReorderRule: (id: string, direction: "up" | "down") => void;
  onDeleteRule: (id: string) => void;
  onDryRunTaskChange: (value: string) => void;
  onNewRuleChange: (field: "name" | "taskMatch" | "primaryProvider" | "fallbackChain" | "offloadTarget", value: string) => void;
  onAddCustomRule: () => void;
  onLimitInputChange: (key: FleetLimitKey, raw: string) => void;
  onLimitUnlimitedToggle: (key: FleetLimitKey, unlimited: boolean) => void;
}

/// Pure view for deterministic SSR testing and stateful panel rendering.
export function ProRoutingPanelView(props: ProRoutingPanelViewProps) {
  const { draft, committed, limitInputs, limitInputErrors } = props;
  const dirty = isDirty(draft, committed);
  const configValidation = validateConfig(draft);

  const combinedLimitErrors: Record<FleetLimitKey, string | null> = {
    maxOpenPrs: limitInputErrors.maxOpenPrs ?? configValidation.limitErrors.maxOpenPrs,
    maxConcurrentAgents:
      limitInputErrors.maxConcurrentAgents ?? configValidation.limitErrors.maxConcurrentAgents,
    maxBacklogItems:
      limitInputErrors.maxBacklogItems ?? configValidation.limitErrors.maxBacklogItems,
    maxQueueDepth: limitInputErrors.maxQueueDepth ?? configValidation.limitErrors.maxQueueDepth,
    maxHourlyDelegates:
      limitInputErrors.maxHourlyDelegates ?? configValidation.limitErrors.maxHourlyDelegates,
  };

  const hasLimitErrors = Object.values(combinedLimitErrors).some((err) => err !== null);
  const hasRuleErrors = Object.keys(configValidation.ruleErrors).length > 0;
  const hasAnyErrors = hasLimitErrors || hasRuleErrors;
  const showDirtyState = dirty || hasLimitErrors;
  const hostApply = props.hostApplyAvailable !== false;

  const orderedRules = sortRulesByPriority(draft.rules);
  const enabledRulesCount = draft.rules.filter((r) => r.enabled).length;
  const unlimitedCount = FLEET_LIMIT_FIELDS.filter((f) => draft.limits[f.key] === null).length;
  const dryRunResult = evaluateRoute(props.dryRunTask, draft.rules);

  return (
    <section
      className="pr-panel"
      data-testid="pro-routing-panel"
      aria-labelledby="pr-panel-heading"
    >
      <div className="pr-head">
        <div>
          <h1 id="pr-panel-heading">Pro Routing Rules &amp; Fleet Limits</h1>
          <p className="muted">
            Provider-agnostic task routing with fallback chains, offload targets, and editable fleet
            limits (default: Unlimited).
          </p>
        </div>
        <div className="pr-head-badges">
          <span className="badge pr-badge-bounded" data-testid="pr-active-rules-badge">
            {enabledRulesCount}/{draft.rules.length} Rules Active
          </span>
          <span className="badge pr-badge-unlimited" data-testid="pr-unlimited-count-badge">
            {unlimitedCount}/{FLEET_LIMIT_FIELDS.length} Limits Unlimited
          </span>
        </div>
      </div>

      <div
        className={`pr-dirty-banner${showDirtyState ? " is-dirty" : ""}${hasAnyErrors ? " has-errors" : ""}`}
        data-testid="pro-routing-dirty-banner"
        role="status"
      >
        <div className="pr-dirty-status">
          <span className="pr-dirty-title">
            {hasAnyErrors
              ? "Fix validation errors before applying changes"
              : showDirtyState
                ? "Unsaved routing or limit changes"
                : hostApply
                  ? "All changes applied"
                  : "Saved in local draft only — not sent to daemon"}
          </span>
          <span className="muted small">
            {!hostApply
              ? "Apply is unavailable: no daemon is connected to this panel. Edits stay as a local draft."
              : showDirtyState
              ? "Apply to commit this draft snapshot, Discard to revert, or Reset to Defaults."
              : "Limits default to Unlimited (null). Edit any rule or limit to stage changes."}
          </span>
        </div>
        <div className="pr-dirty-actions">
          <button
            type="button"
            className="btn primary"
            data-testid="pro-routing-apply-btn"
            disabled={!hostApply || !dirty || hasAnyErrors}
            title={hostApply ? undefined : "Apply is unavailable: no daemon is connected, so changes stay a local draft."}
            onClick={props.onApply}
          >
            {hostApply ? "Apply Changes" : "Apply unavailable (local draft)"}
          </button>
          <button
            type="button"
            className="btn"
            data-testid="pro-routing-discard-btn"
            disabled={!showDirtyState}
            onClick={props.onDiscard}
          >
            Discard
          </button>
          <button
            type="button"
            className="btn"
            data-testid="pro-routing-reset-btn"
            onClick={props.onResetDefaults}
          >
            Reset to Defaults
          </button>
        </div>
      </div>

      {/* Section 1: Routing Rules */}
      <article className="pr-card" data-testid="pr-routing-rules-section">
        <div className="pr-card-head">
          <div>
            <h2>Routing Rules</h2>
            <p className="muted small">
              Evaluated in ascending priority order (lower priority number runs first). Built-in
              rules can be edited and toggled; custom rules can be added, reordered, and deleted.
            </p>
          </div>
        </div>

        <div className="pr-rules-list" data-testid="pr-rules-list">
          {orderedRules.map((rule, index) => {
            const ruleErrs = configValidation.ruleErrors[rule.id] ?? [];
            return (
              <div
                key={rule.id}
                className={`pr-rule-row${rule.enabled ? "" : " is-disabled"}`}
                data-testid={`pr-rule-row-${rule.id}`}
              >
                <div className="pr-rule-top">
                  <label className="pr-rule-toggle">
                    <input
                      type="checkbox"
                      checked={rule.enabled}
                      data-testid={`pr-rule-toggle-${rule.id}`}
                      onChange={(e) => props.onToggleRule(rule.id, e.target.checked)}
                    />
                    <span>{rule.name || "Untitled Rule"}</span>
                    <span className="badge pr-badge-builtin">
                      {rule.builtIn ? "Built-in" : "Custom"}
                    </span>
                  </label>

                  <div className="pr-rule-controls">
                    <label className="pr-field-label" htmlFor={`pr-priority-${rule.id}`}>
                      Priority
                    </label>
                    <input
                      id={`pr-priority-${rule.id}`}
                      type="number"
                      step={1}
                      className="pr-input pr-input-priority"
                      data-testid={`pr-rule-priority-${rule.id}`}
                      value={rule.priority}
                      onChange={(e) => {
                        const parsed = Number.parseInt(e.target.value, 10);
                        if (!Number.isNaN(parsed)) {
                          props.onUpdateRuleField(rule.id, { priority: parsed });
                        }
                      }}
                    />
                    <button
                      type="button"
                      className="pr-btn"
                      aria-label={`Move ${rule.name} up`}
                      data-testid={`pr-rule-up-${rule.id}`}
                      disabled={index === 0}
                      onClick={() => props.onReorderRule(rule.id, "up")}
                    >
                      ↑
                    </button>
                    <button
                      type="button"
                      className="pr-btn"
                      aria-label={`Move ${rule.name} down`}
                      data-testid={`pr-rule-down-${rule.id}`}
                      disabled={index === orderedRules.length - 1}
                      onClick={() => props.onReorderRule(rule.id, "down")}
                    >
                      ↓
                    </button>
                    {!rule.builtIn && (
                      <button
                        type="button"
                        className="pr-btn pr-btn-danger"
                        data-testid={`pr-rule-delete-${rule.id}`}
                        onClick={() => props.onDeleteRule(rule.id)}
                      >
                        Delete
                      </button>
                    )}
                  </div>
                </div>

                <div className="pr-rule-grid">
                  <label className="pr-field">
                    <span className="pr-field-label">Rule Name</span>
                    <input
                      type="text"
                      className="pr-input"
                      data-testid={`pr-rule-name-${rule.id}`}
                      value={rule.name}
                      onChange={(e) => props.onUpdateRuleField(rule.id, { name: e.target.value })}
                    />
                  </label>

                  <label className="pr-field">
                    <span className="pr-field-label">Task Match (glob / tag)</span>
                    <input
                      type="text"
                      className="pr-input"
                      data-testid={`pr-rule-match-${rule.id}`}
                      value={rule.taskMatch}
                      onChange={(e) =>
                        props.onUpdateRuleField(rule.id, { taskMatch: e.target.value })
                      }
                    />
                  </label>

                  <div className="pr-field">
                    <span className="pr-field-label" id={`pr-rule-primary-label-${rule.id}`}>
                      Primary Model
                    </span>
                    <ModelSelect
                      value={rule.primaryProvider}
                      testId={`pr-rule-primary-${rule.id}`}
                      labelledBy={`pr-rule-primary-label-${rule.id}`}
                      onChange={(value) =>
                        props.onUpdateRuleField(rule.id, { primaryProvider: value })
                      }
                    />
                  </div>

                  <div className="pr-field">
                    <span className="pr-field-label" id={`pr-rule-fallbacks-label-${rule.id}`}>
                      Fallback Chain
                    </span>
                    <ModelMultiSelect
                      selected={rule.fallbackChain}
                      testId={`pr-rule-fallbacks-${rule.id}`}
                      labelledBy={`pr-rule-fallbacks-label-${rule.id}`}
                      onChange={(fallbackChain) =>
                        props.onUpdateRuleField(rule.id, { fallbackChain })
                      }
                    />
                  </div>

                  <label className="pr-field">
                    <span className="pr-field-label">Offload Target</span>
                    <select
                      className="pr-select"
                      data-testid={`pr-rule-offload-${rule.id}`}
                      value={rule.offloadTarget}
                      onChange={(e) => {
                        if (isOffloadTarget(e.target.value)) {
                          props.onUpdateRuleField(rule.id, { offloadTarget: e.target.value });
                        }
                      }}
                    >
                      {OFFLOAD_TARGETS.map((target) => (
                        <option key={target} value={target}>
                          {OFFLOAD_TARGET_LABELS[target]}
                        </option>
                      ))}
                    </select>
                  </label>
                </div>

                {ruleErrs.length > 0 && (
                  <p className="pr-error-text" data-testid={`pr-rule-error-${rule.id}`}>
                    {ruleErrs.join(" ")}
                  </p>
                )}
              </div>
            );
          })}
        </div>

        {/* Add Custom Rule */}
        <div className="pr-subpanel" data-testid="pr-add-rule-form">
          <h3 className="pr-subhead">Add Custom Rule</h3>
          <div className="pr-rule-grid">
            <label className="pr-field">
              <span className="pr-field-label">Name</span>
              <input
                type="text"
                className="pr-input"
                placeholder="e.g. Security Audit"
                data-testid="pr-new-rule-name"
                value={props.newRuleName}
                onChange={(e) => props.onNewRuleChange("name", e.target.value)}
              />
            </label>
            <label className="pr-field">
              <span className="pr-field-label">Task Match</span>
              <input
                type="text"
                className="pr-input"
                placeholder="e.g. security-*, custom"
                data-testid="pr-new-rule-match"
                value={props.newRuleTaskMatch}
                onChange={(e) => props.onNewRuleChange("taskMatch", e.target.value)}
              />
            </label>
            <div className="pr-field">
              <span className="pr-field-label" id="pr-new-rule-primary-label">
                Primary Model
              </span>
              <ModelSelect
                value={props.newRulePrimaryProvider}
                testId="pr-new-rule-primary"
                labelledBy="pr-new-rule-primary-label"
                onChange={(value) => props.onNewRuleChange("primaryProvider", value)}
              />
            </div>
            <div className="pr-field">
              <span className="pr-field-label" id="pr-new-rule-fallbacks-label">
                Fallback Chain
              </span>
              <ModelMultiSelect
                selected={parseFallbackChain(props.newRuleFallbackChain)}
                testId="pr-new-rule-fallbacks"
                labelledBy="pr-new-rule-fallbacks-label"
                onChange={(chain) => props.onNewRuleChange("fallbackChain", formatFallbackChain(chain))}
              />
            </div>
            <label className="pr-field">
              <span className="pr-field-label">Offload Target</span>
              <select
                className="pr-select"
                data-testid="pr-new-rule-offload"
                value={props.newRuleOffloadTarget}
                onChange={(e) => props.onNewRuleChange("offloadTarget", e.target.value)}
              >
                {OFFLOAD_TARGETS.map((target) => (
                  <option key={target} value={target}>
                    {OFFLOAD_TARGET_LABELS[target]}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <div className="pr-dry-run-bar">
            <button
              type="button"
              className="btn"
              data-testid="pr-add-rule-btn"
              onClick={props.onAddCustomRule}
            >
              Add Custom Rule
            </button>
            {props.newRuleError && (
              <span className="pr-error-text" data-testid="pr-new-rule-error">
                {props.newRuleError}
              </span>
            )}
          </div>
        </div>

        {/* Dry-Run Route Tester */}
        <div className="pr-subpanel" data-testid="pr-dry-run-tester">
          <h3 className="pr-subhead">Dry-Run Route Tester</h3>
          <div className="pr-dry-run-bar">
            <label className="sr-only" htmlFor="pr-dry-run-input">
              Test task kind
            </label>
            <input
              id="pr-dry-run-input"
              type="text"
              className="pr-input"
              placeholder="Enter task kind (e.g. review, rust-core, ui-polish, custom)"
              data-testid="pr-dry-run-input"
              value={props.dryRunTask}
              onChange={(e) => props.onDryRunTaskChange(e.target.value)}
            />
          </div>
          <div
            className={`pr-dry-run-result${dryRunResult.matched ? " is-matched" : ""}`}
            data-testid="pr-dry-run-result"
          >
            <div>{dryRunResult.reason}</div>
            {dryRunResult.matched && dryRunResult.offloadTarget && (
              <>
                <div className="pr-chain" data-testid="pr-dry-run-chain">
                  {dryRunResult.providerChain.map((provider, idx) => (
                    <span key={provider}>
                      {idx > 0 && <span className="pr-chain-arrow"> → </span>}
                      <span className="pr-chain-step">{provider}</span>
                    </span>
                  ))}
                </div>
                <div className="muted small">
                  Offload target: <strong>{OFFLOAD_TARGET_LABELS[dryRunResult.offloadTarget]}</strong>
                </div>
              </>
            )}
          </div>
        </div>
      </article>

      {/* Section 2: Fleet Limits */}
      <article className="pr-card" data-testid="pr-fleet-limits-section">
        <div className="pr-card-head">
          <div>
            <h2>Fleet Limits (Default: Unlimited)</h2>
            <p className="muted small">
              Every fleet limit is editable and defaults to Unlimited (<code>null</code>). Enter a
              positive integer (1–100000) to cap, or toggle Unlimited to remove the cap.
            </p>
          </div>
        </div>

        <div className="pr-limits-grid" data-testid="pr-limits-grid">
          {FLEET_LIMIT_FIELDS.map((field) => {
            const value = draft.limits[field.key];
            const isUnlimited = value === null && combinedLimitErrors[field.key] === null;
            const rawInput = limitInputs[field.key];
            const error = combinedLimitErrors[field.key];

            return (
              <div
                key={field.key}
                className={`pr-limit-card${error ? " is-invalid" : ""}`}
                data-testid={`pr-limit-card-${field.key}`}
              >
                <div className="pr-limit-head">
                  <span className="strong">{field.label}</span>
                  <span
                    className={`badge ${isUnlimited ? "pr-badge-unlimited" : "pr-badge-bounded"}`}
                    data-testid={`pr-limit-badge-${field.key}`}
                  >
                    {formatLimit(value)}
                  </span>
                </div>
                <p className="muted small">{field.description}</p>
                <div className="pr-limit-controls">
                  <label className="pr-limit-toggle">
                    <input
                      type="checkbox"
                      checked={isUnlimited}
                      data-testid={`pr-limit-unlimited-${field.key}`}
                      onChange={(e) => props.onLimitUnlimitedToggle(field.key, e.target.checked)}
                    />
                    <span>Unlimited</span>
                  </label>
                  <input
                    type="text"
                    inputMode="numeric"
                    aria-label={field.label}
                    className={`pr-input${error ? " is-invalid" : ""}`}
                    placeholder="Unlimited"
                    data-testid={`pr-limit-input-${field.key}`}
                    value={rawInput}
                    onChange={(e) => props.onLimitInputChange(field.key, e.target.value)}
                  />
                </div>
                {error && (
                  <p className="pr-error-text" data-testid={`pr-limit-error-${field.key}`}>
                    {error}
                  </p>
                )}
              </div>
            );
          })}
        </div>
      </article>
    </section>
  );
}

export interface ProRoutingPanelProps {
  initialConfig?: Partial<ProRoutingConfig>;
  initialDryRunTask?: string;
  onApply?: (applied: ProRoutingConfig) => void;
}

const EMPTY_LIMIT_ERRORS: Record<FleetLimitKey, string | null> = {
  maxOpenPrs: null,
  maxConcurrentAgents: null,
  maxBacklogItems: null,
  maxQueueDepth: null,
  maxHourlyDelegates: null,
};

export function ProRoutingPanel(props: ProRoutingPanelProps) {
  const [routingState, setRoutingState] = useState<ProRoutingState>(() =>
    createProRoutingState(props.initialConfig),
  );
  const [limitInputs, setLimitInputs] = useState<LimitRawInputs>(() =>
    limitsToRawInputs(routingState.draft.limits),
  );
  const [limitInputErrors, setLimitInputErrors] =
    useState<Record<FleetLimitKey, string | null>>(EMPTY_LIMIT_ERRORS);
  const [dryRunTask, setDryRunTask] = useState<string>(props.initialDryRunTask ?? "review");

  const [newRuleName, setNewRuleName] = useState("");
  const [newRuleTaskMatch, setNewRuleTaskMatch] = useState("");
  const [newRulePrimaryProvider, setNewRulePrimaryProvider] = useState("");
  const [newRuleFallbackChain, setNewRuleFallbackChain] = useState("");
  const [newRuleOffloadTarget, setNewRuleOffloadTarget] = useState<OffloadTarget>("auto");
  const [newRuleError, setNewRuleError] = useState<string | null>(null);

  const hasRawLimitErrors = useMemo(
    () => Object.values(limitInputErrors).some((err) => err !== null),
    [limitInputErrors],
  );

  const handleApply = () => {
    if (!props.onApply || hasRawLimitErrors) {
      return;
    }
    const result = applyDraft(routingState);
    if (result.applied) {
      setRoutingState(result.next);
      setLimitInputs(limitsToRawInputs(result.next.committed.limits));
      setLimitInputErrors(EMPTY_LIMIT_ERRORS);
      props.onApply?.(result.next.committed);
    }
  };

  const handleDiscard = () => {
    const next = discardDraft(routingState);
    setRoutingState(next);
    setLimitInputs(limitsToRawInputs(next.draft.limits));
    setLimitInputErrors(EMPTY_LIMIT_ERRORS);
    setNewRuleError(null);
  };

  const handleResetDefaults = () => {
    const next = resetDefaults(routingState);
    setRoutingState(next);
    setLimitInputs(limitsToRawInputs(next.draft.limits));
    setLimitInputErrors(EMPTY_LIMIT_ERRORS);
    setNewRuleError(null);
  };

  const handleToggleRule = (id: string, enabled: boolean) => {
    setRoutingState((prev) => ({
      ...prev,
      draft: {
        ...prev.draft,
        rules: updateRule(prev.draft.rules, id, { enabled }),
      },
    }));
  };

  const handleUpdateRuleField = (
    id: string,
    patch: Partial<Omit<RoutingRule, "id" | "builtIn">>,
  ) => {
    setRoutingState((prev) => ({
      ...prev,
      draft: {
        ...prev.draft,
        rules: updateRule(prev.draft.rules, id, patch),
      },
    }));
  };

  const handleReorderRule = (id: string, direction: "up" | "down") => {
    setRoutingState((prev) => ({
      ...prev,
      draft: {
        ...prev.draft,
        rules: reorderRule(prev.draft.rules, id, direction),
      },
    }));
  };

  const handleDeleteRule = (id: string) => {
    setRoutingState((prev) => ({
      ...prev,
      draft: {
        ...prev.draft,
        rules: deleteRule(prev.draft.rules, id),
      },
    }));
  };

  const handleNewRuleChange = (
    field: "name" | "taskMatch" | "primaryProvider" | "fallbackChain" | "offloadTarget",
    value: string,
  ) => {
    setNewRuleError(null);
    if (field === "name") setNewRuleName(value);
    else if (field === "taskMatch") setNewRuleTaskMatch(value);
    else if (field === "primaryProvider") setNewRulePrimaryProvider(value);
    else if (field === "fallbackChain") setNewRuleFallbackChain(value);
    else if (field === "offloadTarget" && isOffloadTarget(value)) {
      setNewRuleOffloadTarget(value);
    }
  };

  const handleAddCustomRule = () => {
    if (!newRuleName.trim() || !newRuleTaskMatch.trim() || !newRulePrimaryProvider.trim()) {
      setNewRuleError("Name, task match, and primary model/provider are required.");
      return;
    }
    setRoutingState((prev) => ({
      ...prev,
      draft: {
        ...prev.draft,
        rules: addCustomRule(prev.draft.rules, {
          name: newRuleName,
          taskMatch: newRuleTaskMatch,
          primaryProvider: newRulePrimaryProvider,
          fallbackChain: parseFallbackChain(newRuleFallbackChain),
          offloadTarget: newRuleOffloadTarget,
        }),
      },
    }));
    setNewRuleName("");
    setNewRuleTaskMatch("");
    setNewRulePrimaryProvider("");
    setNewRuleFallbackChain("");
    setNewRuleOffloadTarget("auto");
    setNewRuleError(null);
  };

  const handleLimitInputChange = (key: FleetLimitKey, raw: string) => {
    setLimitInputs((prev) => ({ ...prev, [key]: raw }));
    const res = validateLimitInput(raw);
    if (res.valid) {
      setLimitInputErrors((prev) => ({ ...prev, [key]: null }));
      setRoutingState((prev) => ({
        ...prev,
        draft: {
          ...prev.draft,
          limits: {
            ...prev.draft.limits,
            [key]: res.value,
          },
        },
      }));
    } else {
      setLimitInputErrors((prev) => ({ ...prev, [key]: res.error }));
    }
  };

  const handleLimitUnlimitedToggle = (key: FleetLimitKey, unlimited: boolean) => {
    if (unlimited) {
      setLimitInputs((prev) => ({ ...prev, [key]: "" }));
      setLimitInputErrors((prev) => ({ ...prev, [key]: null }));
      setRoutingState((prev) => ({
        ...prev,
        draft: {
          ...prev.draft,
          limits: {
            ...prev.draft.limits,
            [key]: null,
          },
        },
      }));
      return;
    }
    const fallbackValue = routingState.draft.limits[key] ?? 10;
    setLimitInputs((prev) => ({ ...prev, [key]: String(fallbackValue) }));
    setLimitInputErrors((prev) => ({ ...prev, [key]: null }));
    setRoutingState((prev) => ({
      ...prev,
      draft: {
        ...prev.draft,
        limits: {
          ...prev.draft.limits,
          [key]: fallbackValue,
        },
      },
    }));
  };

  return (
    <ProRoutingPanelView
      draft={routingState.draft}
      committed={routingState.committed}
      limitInputs={limitInputs}
      limitInputErrors={limitInputErrors}
      dryRunTask={dryRunTask}
      newRuleName={newRuleName}
      newRuleTaskMatch={newRuleTaskMatch}
      newRulePrimaryProvider={newRulePrimaryProvider}
      newRuleFallbackChain={newRuleFallbackChain}
      newRuleOffloadTarget={newRuleOffloadTarget}
      newRuleError={newRuleError}
      onApply={handleApply}
      hostApplyAvailable={Boolean(props.onApply)}
      onDiscard={handleDiscard}
      onResetDefaults={handleResetDefaults}
      onToggleRule={handleToggleRule}
      onUpdateRuleField={handleUpdateRuleField}
      onReorderRule={handleReorderRule}
      onDeleteRule={handleDeleteRule}
      onDryRunTaskChange={setDryRunTask}
      onNewRuleChange={handleNewRuleChange}
      onAddCustomRule={handleAddCustomRule}
      onLimitInputChange={handleLimitInputChange}
      onLimitUnlimitedToggle={handleLimitUnlimitedToggle}
    />
  );
}
