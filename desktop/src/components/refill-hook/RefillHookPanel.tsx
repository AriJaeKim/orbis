import { useState } from "react";

import { BurnMinStreamsField } from "./BurnMinStreamsField";
import "./refillHook.css";
import {
  applyDraft,
  cloneRefillHookConfig,
  configToRawInputs,
  createRefillHookState,
  DEFAULT_MIN_ACTIVE_STREAMS,
  DEFAULT_RAM_CEILING_PCT,
  EMPTY_FIELD_ERRORS,
  formatMaxActiveStreams,
  isDirty,
  MIN_ACTIVE_STREAMS_MAX,
  MIN_ACTIVE_STREAMS_MIN,
  RAM_CEILING_MAX,
  RAM_CEILING_MIN,
  resetDraft,
  restoreDefaults,
  UNLIMITED_LABEL,
  validateBurnMinStreams,
  validateMaxActiveStreams,
  validateMinActiveStreams,
  validateRamCeilingPct,
  validateRefillHookConfig,
  type RefillHookConfig,
  type RefillHookFieldErrors,
  type RefillHookRawInputs,
  type RefillHookState,
} from "./refillHookModel";

export interface RefillHookPanelViewProps {
  draft: RefillHookConfig;
  committed: RefillHookConfig;
  rawInputs: RefillHookRawInputs;
  rawErrors: RefillHookFieldErrors;
  onToggleEnabled: (enabled: boolean) => void;
  onMinActiveStreamsChange: (raw: string) => void;
  onMaxActiveStreamsChange: (raw: string) => void;
  onMaxUnlimitedToggle: (unlimited: boolean) => void;
  onBurnMinStreamsChange: (raw: string) => void;
  onRamCeilingChange: (raw: string) => void;
  onApply: () => void;
  onReset: () => void;
  onRestoreDefaults?: () => void;
}

/** Pure presentational view for deterministic SSR testing and stateful panel rendering. */
export function RefillHookPanelView(props: RefillHookPanelViewProps) {
  const { draft, committed, rawInputs, rawErrors } = props;
  const dirty = isDirty(draft, committed);
  const validation = validateRefillHookConfig(draft);

  const errors: RefillHookFieldErrors = {
    minActiveStreams: rawErrors.minActiveStreams ?? validation.errors.minActiveStreams,
    maxActiveStreams: rawErrors.maxActiveStreams ?? validation.errors.maxActiveStreams,
    burnMinStreams: rawErrors.burnMinStreams ?? validation.errors.burnMinStreams,
    ramCeilingPct: rawErrors.ramCeilingPct ?? validation.errors.ramCeilingPct,
  };

  const hasAnyErrors =
    errors.minActiveStreams !== null ||
    errors.maxActiveStreams !== null ||
    errors.burnMinStreams !== null ||
    errors.ramCeilingPct !== null;
  const showActionBar = dirty;
  const isMaxUnlimited = draft.maxActiveStreams === null && errors.maxActiveStreams === null;

  return (
    <section
      className="rh-root"
      data-testid="refill-hook-panel"
      aria-labelledby="rh-panel-heading"
    >
      <header className="rh-header">
        <div className="rh-title-block">
          <h2 id="rh-panel-heading" className="rh-title">
            Engine Refill Hook &amp; Min Active Streams Floor
          </h2>
          <p className="rh-subtitle">
            Keep active worker streams above your configured floor while staying under the RAM
            ceiling. Disabled by default on new installs.
          </p>
        </div>
        <div className="rh-badges">
          <span
            className={`rh-pill ${draft.enabled ? "rh-pill-on" : "rh-pill-off"}`}
            data-testid="refill-hook-status-badge"
          >
            {draft.enabled ? "Hook Enabled" : "Hook Off"}
          </span>
          <span className="rh-pill" data-testid="refill-hook-floor-badge">
            Floor: {draft.minActiveStreams}
          </span>
          <span
            className={`rh-pill${isMaxUnlimited ? " rh-pill-unlimited" : ""}`}
            data-testid="refill-hook-max-badge"
          >
            Max: {formatMaxActiveStreams(draft.maxActiveStreams)}
          </span>
          <span className="rh-pill" data-testid="refill-hook-ram-badge">
            RAM &lt; {draft.ramCeilingPct}%
          </span>
        </div>
      </header>

      <div className="rh-card">
        <div className="rh-toggle-row">
          <label className="rh-toggle-label">
            <input
              type="checkbox"
              checked={draft.enabled}
              aria-label="Enable Refill Hook"
              data-testid="refill-hook-enabled-toggle"
              onChange={(e) => props.onToggleEnabled(e.target.checked)}
            />
            <span className="rh-toggle-text">
              <span className="rh-toggle-heading">
                <span>Enable Refill Hook</span>
                <code className="rh-code">slot_refill.enabled</code>
              </span>
              <span className="rh-desc">
                Off by default for new installs. When enabled, the engine refills idle slots
                whenever active streams fall below the floor and system RAM is below the ceiling.
              </span>
            </span>
          </label>
          {props.onRestoreDefaults && (
            <button
              type="button"
              className="rh-btn"
              data-testid="refill-hook-defaults-btn"
              onClick={props.onRestoreDefaults}
            >
              Restore Defaults
            </button>
          )}
        </div>

        <div className="rh-grid">
          {/* Min Active Streams Floor */}
          <div
            className={`rh-field-card${errors.minActiveStreams ? " is-invalid" : ""}`}
            data-testid="refill-hook-min-card"
          >
            <div className="rh-field-head">
              <label className="rh-field-title" htmlFor="rh-min-streams-input">
                Min Active Streams
              </label>
              <span className="rh-pill">{draft.minActiveStreams}</span>
            </div>
            <p className="rh-hint">
              Minimum concurrent stream floor ({MIN_ACTIVE_STREAMS_MIN}–{MIN_ACTIVE_STREAMS_MAX},
              default {DEFAULT_MIN_ACTIVE_STREAMS}).
            </p>
            <div className="rh-input-row">
              <input
                id="rh-min-streams-input"
                type="text"
                inputMode="numeric"
                className={`rh-input${errors.minActiveStreams ? " is-invalid" : ""}`}
                aria-invalid={Boolean(errors.minActiveStreams)}
                aria-describedby={errors.minActiveStreams ? "rh-min-streams-error" : undefined}
                data-testid="refill-hook-min-input"
                value={rawInputs.minActiveStreams}
                onChange={(e) => props.onMinActiveStreamsChange(e.target.value)}
              />
            </div>
            {errors.minActiveStreams && (
              <p
                id="rh-min-streams-error"
                className="rh-error"
                role="alert"
                data-testid="refill-hook-min-error"
              >
                {errors.minActiveStreams}
              </p>
            )}
          </div>

          {/* Max Active Streams Cap */}
          <div
            className={`rh-field-card${errors.maxActiveStreams ? " is-invalid" : ""}`}
            data-testid="refill-hook-max-card"
          >
            <div className="rh-field-head">
              <label className="rh-field-title" htmlFor="rh-max-streams-input">
                Max Active Streams
              </label>
              <span className={`rh-pill${isMaxUnlimited ? " rh-pill-unlimited" : ""}`}>
                {formatMaxActiveStreams(draft.maxActiveStreams)}
              </span>
            </div>
            <p className="rh-hint">
              Optional upper cap. Defaults to {UNLIMITED_LABEL} (<code>null</code>).
            </p>
            <div className="rh-input-row">
              <label className="rh-check">
                <input
                  type="checkbox"
                  checked={isMaxUnlimited}
                  data-testid="refill-hook-max-unlimited"
                  onChange={(e) => props.onMaxUnlimitedToggle(e.target.checked)}
                />
                <span>{UNLIMITED_LABEL}</span>
              </label>
              <input
                id="rh-max-streams-input"
                type="text"
                inputMode="numeric"
                className={`rh-input${errors.maxActiveStreams ? " is-invalid" : ""}`}
                placeholder={UNLIMITED_LABEL}
                aria-invalid={Boolean(errors.maxActiveStreams)}
                aria-describedby={errors.maxActiveStreams ? "rh-max-streams-error" : undefined}
                data-testid="refill-hook-max-input"
                value={rawInputs.maxActiveStreams}
                onChange={(e) => props.onMaxActiveStreamsChange(e.target.value)}
              />
            </div>
            {errors.maxActiveStreams && (
              <p
                id="rh-max-streams-error"
                className="rh-error"
                role="alert"
                data-testid="refill-hook-max-error"
              >
                {errors.maxActiveStreams}
              </p>
            )}
          </div>

          <BurnMinStreamsField
            value={draft.burnMinStreams}
            raw={rawInputs.burnMinStreams}
            error={errors.burnMinStreams}
            onChange={props.onBurnMinStreamsChange}
          />

          {/* RAM Ceiling % */}
          <div
            className={`rh-field-card${errors.ramCeilingPct ? " is-invalid" : ""}`}
            data-testid="refill-hook-ram-card"
          >
            <div className="rh-field-head">
              <label className="rh-field-title" htmlFor="rh-ram-ceiling-input">
                RAM Ceiling %
              </label>
              <span className="rh-pill">{draft.ramCeilingPct}%</span>
            </div>
            <p className="rh-hint">
              Refill pauses at or above this RAM usage ({RAM_CEILING_MIN}%–{RAM_CEILING_MAX}%,
              default {DEFAULT_RAM_CEILING_PCT}%).
            </p>
            <div className="rh-input-row">
              <input
                id="rh-ram-ceiling-input"
                type="text"
                inputMode="numeric"
                className={`rh-input${errors.ramCeilingPct ? " is-invalid" : ""}`}
                aria-invalid={Boolean(errors.ramCeilingPct)}
                aria-describedby={errors.ramCeilingPct ? "rh-ram-ceiling-error" : undefined}
                data-testid="refill-hook-ram-input"
                value={rawInputs.ramCeilingPct}
                onChange={(e) => props.onRamCeilingChange(e.target.value)}
              />
            </div>
            <input
              type="range"
              className="rh-range"
              aria-label="RAM Ceiling % slider"
              min={RAM_CEILING_MIN}
              max={RAM_CEILING_MAX}
              step={1}
              data-testid="refill-hook-ram-slider"
              value={Math.min(RAM_CEILING_MAX, Math.max(RAM_CEILING_MIN, draft.ramCeilingPct))}
              onChange={(e) => props.onRamCeilingChange(e.target.value)}
            />
            {errors.ramCeilingPct && (
              <p
                id="rh-ram-ceiling-error"
                className="rh-error"
                role="alert"
                data-testid="refill-hook-ram-error"
              >
                {errors.ramCeilingPct}
              </p>
            )}
          </div>
        </div>
      </div>

      {/* Dirty-only Apply / Reset bar — completely hidden until dirty */}
      {showActionBar && (
        <div
          className={`rh-bar${hasAnyErrors ? " has-errors" : ""}`}
          data-testid="refill-hook-action-bar"
          role="region"
          aria-label="Pending refill hook changes"
        >
          <span className="rh-bar-msg" data-testid="refill-hook-bar-msg">
            {hasAnyErrors
              ? "Fix validation errors before applying."
              : "Unsaved refill hook changes"}
          </span>
          <button
            type="button"
            className="rh-btn"
            data-testid="refill-hook-reset-btn"
            onClick={props.onReset}
          >
            Reset
          </button>
          <button
            type="button"
            className="rh-btn rh-btn-primary"
            data-testid="refill-hook-apply-btn"
            disabled={!dirty || hasAnyErrors}
            onClick={props.onApply}
          >
            Apply Changes
          </button>
        </div>
      )}
    </section>
  );
}

export interface RefillHookPanelProps {
  initialConfig?: Partial<RefillHookConfig>;
  /** Called with a cloned RefillHookConfig snapshot when the user applies valid changes. */
  onApply?: (config: RefillHookConfig) => void;
}

export function RefillHookPanel(props: RefillHookPanelProps) {
  const [state, setState] = useState<RefillHookState>(() =>
    createRefillHookState(props.initialConfig),
  );
  const [rawInputs, setRawInputs] = useState<RefillHookRawInputs>(() =>
    configToRawInputs(state.draft),
  );
  const [rawErrors, setRawErrors] = useState<RefillHookFieldErrors>({ ...EMPTY_FIELD_ERRORS });

  const hasRawErrors =
    rawErrors.minActiveStreams !== null ||
    rawErrors.maxActiveStreams !== null ||
    rawErrors.burnMinStreams !== null ||
    rawErrors.ramCeilingPct !== null;

  const handleToggleEnabled = (enabled: boolean) => {
    setState((prev) => ({
      ...prev,
      draft: { ...prev.draft, enabled },
    }));
  };

  const handleMinActiveStreamsChange = (raw: string) => {
    setRawInputs((prev) => ({ ...prev, minActiveStreams: raw }));
    const res = validateMinActiveStreams(raw);
    if (res.valid) {
      const maxRes = validateMaxActiveStreams(rawInputs.maxActiveStreams, res.value);
      setRawErrors((prev) => ({
        ...prev,
        minActiveStreams: null,
        maxActiveStreams: maxRes.error,
      }));
      setState((prev) => ({
        ...prev,
        draft: {
          ...prev.draft,
          minActiveStreams: res.value,
          maxActiveStreams: maxRes.valid ? maxRes.value : prev.draft.maxActiveStreams,
        },
      }));
    } else {
      setRawErrors((prev) => ({ ...prev, minActiveStreams: res.error }));
    }
  };

  const handleMaxActiveStreamsChange = (raw: string) => {
    setRawInputs((prev) => ({ ...prev, maxActiveStreams: raw }));
    const res = validateMaxActiveStreams(raw, state.draft.minActiveStreams);
    if (res.valid) {
      setRawErrors((prev) => ({ ...prev, maxActiveStreams: null }));
      setState((prev) => ({
        ...prev,
        draft: { ...prev.draft, maxActiveStreams: res.value },
      }));
    } else {
      setRawErrors((prev) => ({ ...prev, maxActiveStreams: res.error }));
    }
  };

  const handleMaxUnlimitedToggle = (unlimited: boolean) => {
    if (unlimited) {
      setRawInputs((prev) => ({ ...prev, maxActiveStreams: "" }));
      setRawErrors((prev) => ({ ...prev, maxActiveStreams: null }));
      setState((prev) => ({
        ...prev,
        draft: { ...prev.draft, maxActiveStreams: null },
      }));
      return;
    }
    const fallbackCap = Math.max(state.draft.minActiveStreams, 16);
    setRawInputs((prev) => ({ ...prev, maxActiveStreams: String(fallbackCap) }));
    setRawErrors((prev) => ({ ...prev, maxActiveStreams: null }));
    setState((prev) => ({
      ...prev,
      draft: { ...prev.draft, maxActiveStreams: fallbackCap },
    }));
  };

  const handleBurnMinStreamsChange = (raw: string) => {
    setRawInputs((prev) => ({ ...prev, burnMinStreams: raw }));
    // The cross-field limit against the maximum is checked on the whole draft.
    const res = validateBurnMinStreams(raw);
    if (res.valid) {
      setRawErrors((prev) => ({ ...prev, burnMinStreams: null }));
      setState((prev) => ({ ...prev, draft: { ...prev.draft, burnMinStreams: res.value } }));
    } else {
      setRawErrors((prev) => ({ ...prev, burnMinStreams: res.error }));
    }
  };

  const handleRamCeilingChange = (raw: string) => {
    setRawInputs((prev) => ({ ...prev, ramCeilingPct: raw }));
    const res = validateRamCeilingPct(raw);
    if (res.valid) {
      setRawErrors((prev) => ({ ...prev, ramCeilingPct: null }));
      setState((prev) => ({
        ...prev,
        draft: { ...prev.draft, ramCeilingPct: res.value },
      }));
    } else {
      setRawErrors((prev) => ({ ...prev, ramCeilingPct: res.error }));
    }
  };

  const handleApply = () => {
    if (hasRawErrors) {
      return;
    }
    const result = applyDraft(state);
    if (result.applied) {
      setState(result.next);
      setRawInputs(configToRawInputs(result.next.committed));
      setRawErrors({ ...EMPTY_FIELD_ERRORS });
      props.onApply?.(cloneRefillHookConfig(result.next.committed));
    }
  };

  const handleReset = () => {
    const next = resetDraft(state);
    setState(next);
    setRawInputs(configToRawInputs(next.draft));
    setRawErrors({ ...EMPTY_FIELD_ERRORS });
  };

  const handleRestoreDefaults = () => {
    const next = restoreDefaults(state);
    setState(next);
    setRawInputs(configToRawInputs(next.draft));
    setRawErrors({ ...EMPTY_FIELD_ERRORS });
  };

  return (
    <RefillHookPanelView
      draft={state.draft}
      committed={state.committed}
      rawInputs={rawInputs}
      rawErrors={rawErrors}
      onToggleEnabled={handleToggleEnabled}
      onMinActiveStreamsChange={handleMinActiveStreamsChange}
      onMaxActiveStreamsChange={handleMaxActiveStreamsChange}
      onMaxUnlimitedToggle={handleMaxUnlimitedToggle}
      onBurnMinStreamsChange={handleBurnMinStreamsChange}
      onRamCeilingChange={handleRamCeilingChange}
      onApply={handleApply}
      onReset={handleReset}
      onRestoreDefaults={handleRestoreDefaults}
    />
  );
}
