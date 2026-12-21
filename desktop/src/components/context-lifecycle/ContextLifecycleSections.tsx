import type { FormEvent } from "react";

export const BOOL_FIELDS = [
  ["auto_compact_enabled", "Auto-compact enabled"],
  ["auto_clear_enabled", "Auto-clear enabled"],
  ["auto_bookmark_enabled", "Auto-bookmark enabled"],
  ["auto_restore_enabled", "Auto-restore enabled"],
] as const;

export const NUM_FIELDS = [
  ["auto_compact_threshold_pct", "Auto-compact threshold (%)", 50, 95],
  ["auto_compact_threshold_tokens", "Auto-compact threshold (tokens)", 4000, 2000000],
  ["compact_rearm_pct", "Compact rearm hysteresis (%)", 30, 94],
  ["auto_clear_threshold_pct", "Auto-clear threshold (%)", 55, 99],
  ["auto_clear_threshold_tokens", "Auto-clear threshold (tokens)", 4000, 2000000],
] as const;

export const CLEAR_TRIGGERS = [
  ["", "Inherit"],
  ["after_task_handoff", "After task handoff"],
  ["at_95_full", "At 95% full"],
  ["manual_only", "Manual only"],
  ["after_idle_minutes", "After idle minutes"],
] as const;

export type BoolFieldName = (typeof BOOL_FIELDS)[number][0];
export type NumFieldName = (typeof NUM_FIELDS)[number][0];

export interface ProfileDraft {
  auto_compact_enabled: string;
  auto_clear_enabled: string;
  auto_bookmark_enabled: string;
  auto_restore_enabled: string;
  auto_compact_threshold_pct: string;
  auto_compact_threshold_tokens: string;
  compact_rearm_pct: string;
  auto_clear_threshold_pct: string;
  auto_clear_threshold_tokens: string;
  auto_clear_trigger: string;
  auto_clear_idle_minutes: string;
  custom_bookmark_md_path: string;
}

export const EMPTY_PROFILE_DRAFT: ProfileDraft = {
  auto_compact_enabled: "",
  auto_clear_enabled: "",
  auto_bookmark_enabled: "",
  auto_restore_enabled: "",
  auto_compact_threshold_pct: "",
  auto_compact_threshold_tokens: "",
  compact_rearm_pct: "",
  auto_clear_threshold_pct: "",
  auto_clear_threshold_tokens: "",
  auto_clear_trigger: "",
  auto_clear_idle_minutes: "",
  custom_bookmark_md_path: "",
};

export interface EvalDraft {
  provider: string;
  model: string;
  contextWindow: string;
  currentTokens: string;
  cacheState: string;
  bookmarkUnavailable: boolean;
  taskHandoffComplete: boolean;
}

export const DEFAULT_EVAL_DRAFT: EvalDraft = {
  provider: "codex",
  model: "gpt-6.3-astra",
  contextWindow: "200000",
  currentTokens: "150000",
  cacheState: "unknown",
  bookmarkUnavailable: false,
  taskHandoffComplete: false,
};

export function ProfileOverridesSection(props: {
  draft: ProfileDraft;
  effectivePolicy: Record<string, unknown>;
  overriddenFields: ReadonlySet<string>;
  profileError: string;
  controlsDisabled: boolean;
  canReset: boolean;
  busy: boolean;
  onFieldChange: (field: keyof ProfileDraft, dirtyKey: string, value: string) => void;
  onSave: (ev: FormEvent) => void;
  onReset: () => void;
}) {
  const {
    draft, effectivePolicy, overriddenFields, profileError,
    controlsDisabled, canReset, busy, onFieldChange, onSave, onReset,
  } = props;
  const hideIdle = draft.auto_clear_trigger !== "after_idle_minutes";

  return (
    <section className="cl-card" aria-label="Per-Thread Policy Overrides">
      <h3 className="cl-title">Per-Thread Policy Overrides</h3>
      {profileError && (
        <p className="cl-error" role="alert" data-testid="lifecycle-profile-error">
          {profileError}
        </p>
      )}
      <form className="cl-form" onSubmit={onSave}>
        <div className="cl-grid">
          {BOOL_FIELDS.map(([name, label]) => {
            const isOver = overriddenFields.has(name);
            return (
              <label key={name} className="cl-field" data-field={name} data-overridden={isOver ? "true" : "false"}>
                <span>
                  {label}
                  {isOver && <span className="cl-overridden">[overridden]</span>}
                </span>
                <select
                  name={name}
                  className="cl-input"
                  disabled={controlsDisabled || busy}
                  value={draft[name]}
                  onChange={(e) => onFieldChange(name, name, e.target.value)}
                >
                  <option value="">Inherit</option>
                  <option value="true">Enabled</option>
                  <option value="false">Disabled</option>
                </select>
              </label>
            );
          })}
          {NUM_FIELDS.map(([name, label, min, max]) => {
            const isOver = overriddenFields.has(name);
            const eff = effectivePolicy[name];
            return (
              <label key={name} className="cl-field" data-field={name} data-overridden={isOver ? "true" : "false"}>
                <span>
                  {label}
                  {isOver && <span className="cl-overridden">[overridden]</span>}
                </span>
                <input
                  type="number"
                  name={name}
                  min={min}
                  max={max}
                  className="cl-input"
                  disabled={controlsDisabled || busy}
                  placeholder={eff == null ? "inherit" : `effective: ${String(eff)}`}
                  value={draft[name]}
                  onChange={(e) => onFieldChange(name, name, e.target.value)}
                />
              </label>
            );
          })}
          <label
            className="cl-field"
            data-field="auto_clear_trigger"
            data-overridden={overriddenFields.has("auto_clear_trigger") ? "true" : "false"}
          >
            <span>
              Auto-clear trigger
              {overriddenFields.has("auto_clear_trigger") && <span className="cl-overridden">[overridden]</span>}
            </span>
            <select
              name="auto_clear_trigger"
              className="cl-input"
              disabled={controlsDisabled || busy}
              value={draft.auto_clear_trigger}
              onChange={(e) => onFieldChange("auto_clear_trigger", "auto_clear_trigger", e.target.value)}
            >
              {CLEAR_TRIGGERS.map(([val, text]) => (
                <option key={val || "inherit"} value={val}>{text}</option>
              ))}
            </select>
          </label>
          {!hideIdle && (
            <label className="cl-field">
              <span>Idle minutes</span>
              <input
                type="number"
                name="auto_clear_idle_minutes"
                min={1}
                placeholder="Idle minutes"
                className="cl-input"
                disabled={controlsDisabled || busy}
                value={draft.auto_clear_idle_minutes}
                onChange={(e) => onFieldChange("auto_clear_idle_minutes", "auto_clear_trigger", e.target.value)}
              />
            </label>
          )}
          <label
            className="cl-field"
            data-field="custom_bookmark_md_path"
            data-overridden={overriddenFields.has("custom_bookmark_md_path") ? "true" : "false"}
          >
            <span>
              Custom bookmark .md path
              {overriddenFields.has("custom_bookmark_md_path") && <span className="cl-overridden">[overridden]</span>}
            </span>
            <input
              type="text"
              name="custom_bookmark_md_path"
              placeholder="Absolute .md path (blank to inherit)"
              className="cl-input"
              disabled={controlsDisabled || busy}
              value={draft.custom_bookmark_md_path}
              onChange={(e) => onFieldChange("custom_bookmark_md_path", "custom_bookmark_md_path", e.target.value)}
            />
          </label>
        </div>
        <div className="cl-actions">
          <button type="submit" className="btn" disabled={controlsDisabled || busy}>
            Save profile
          </button>
          <button type="button" className="btn" disabled={!canReset || busy} onClick={onReset}>
            Reset overrides
          </button>
        </div>
      </form>
    </section>
  );
}

export function EvaluatorSection(props: {
  draft: EvalDraft;
  output: string;
  disabled: boolean;
  onChange: (next: EvalDraft) => void;
  onSubmit: (ev: FormEvent) => void;
}) {
  const { draft, output, disabled, onChange, onSubmit } = props;
  return (
    <section className="cl-card" aria-label="Lifecycle Dry-Run Evaluator">
      <h3 className="cl-title">Lifecycle Dry-Run Evaluator</h3>
      <form className="cl-form" onSubmit={onSubmit}>
        <div className="cl-grid">
          <label className="cl-field">
            <span>Provider</span>
            <input
              name="eval_provider"
              className="cl-input"
              disabled={disabled}
              value={draft.provider}
              onChange={(e) => onChange({ ...draft, provider: e.target.value })}
            />
          </label>
          <label className="cl-field">
            <span>Model</span>
            <input
              name="eval_model"
              className="cl-input"
              disabled={disabled}
              value={draft.model}
              onChange={(e) => onChange({ ...draft, model: e.target.value })}
            />
          </label>
          <label className="cl-field">
            <span>Context window</span>
            <input
              type="number"
              name="eval_window"
              className="cl-input"
              disabled={disabled}
              value={draft.contextWindow}
              onChange={(e) => onChange({ ...draft, contextWindow: e.target.value })}
            />
          </label>
          <label className="cl-field">
            <span>Current tokens</span>
            <input
              type="number"
              name="eval_tokens"
              className="cl-input"
              disabled={disabled}
              value={draft.currentTokens}
              onChange={(e) => onChange({ ...draft, currentTokens: e.target.value })}
            />
          </label>
          <label className="cl-field">
            <span>Cache state</span>
            <select
              name="eval_cache_state"
              className="cl-input"
              disabled={disabled}
              value={draft.cacheState}
              onChange={(e) => onChange({ ...draft, cacheState: e.target.value })}
            >
              <option value="unknown">unknown</option>
              <option value="warm">warm</option>
              <option value="cold">cold</option>
            </select>
          </label>
        </div>
        <div className="cl-actions">
          <label className="cl-field cl-field-inline">
            <input
              type="checkbox"
              name="eval_bookmark_unavailable"
              disabled={disabled}
              checked={draft.bookmarkUnavailable}
              onChange={(e) => onChange({ ...draft, bookmarkUnavailable: e.target.checked })}
            />
            <span>Bookmark unavailable</span>
          </label>
          <label className="cl-field cl-field-inline">
            <input
              type="checkbox"
              name="eval_task_handoff"
              disabled={disabled}
              checked={draft.taskHandoffComplete}
              onChange={(e) => onChange({ ...draft, taskHandoffComplete: e.target.checked })}
            />
            <span>Task handoff complete</span>
          </label>
          <button type="submit" className="btn" disabled={disabled}>
            Evaluate lifecycle
          </button>
        </div>
      </form>
      <pre className="cl-pre" data-testid="lifecycle-eval-output">{output}</pre>
    </section>
  );
}
