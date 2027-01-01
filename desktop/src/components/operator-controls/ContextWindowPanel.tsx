import { useId, useRef, useState } from "react";

import {
  AUTO_CLEAR_POLICIES,
  AUTO_COMPACT_MAX,
  AUTO_COMPACT_MIN,
  AUTO_COMPACT_PRESETS,
  CONTEXT_WINDOW_MAX_K,
  CONTEXT_WINDOW_MIN_K,
  CONTEXT_WINDOW_PRESETS,
  computeContextImpact,
  formatWindowTokens,
  loadContextWindowConfig,
  normalizeContextWindowConfig,
  reduceContextWindowConfig,
  saveContextWindowConfig,
  type ContextWindowAction,
  type ContextWindowConfig,
} from "./contextWindowState";
import type { StorageLike } from "./storage";
import "./operator-controls.css";

export interface ContextWindowPanelViewProps {
  config: ContextWindowConfig;
  hostConfirmed?: boolean;
  readOnly?: boolean;
  dispatch: (action: ContextWindowAction) => void;
}

export function ContextWindowPanelView({ config, hostConfirmed = false, readOnly = false, dispatch }: ContextWindowPanelViewProps) {
  const baseId = useId();
  const impact = computeContextImpact(config);
  const compactInputId = `${baseId}-compact-pct`;
  const windowInputId = `${baseId}-window-k`;

  return (
    <section className="op-panel" aria-labelledby={`${baseId}-heading`}>
      <header className="op-panel-head">
        <div className="op-panel-title-group">
          <h2 id={`${baseId}-heading`} className="op-panel-title">
            Context Window &amp; Compaction
          </h2>
          <p className="op-panel-subtitle">
            Control automatic compaction, safe context clearing, and token window sizing.
          </p>
          <p className="op-control-hint" role="status">
            {readOnly
              ? hostConfirmed
                ? "Host confirmed · Read-only (apply to daemon not wired)"
                : "Local draft only · Apply to daemon unavailable (read-only)"
              : hostConfirmed
                ? "Host confirmed"
                : "Draft · Pending host confirmation"}
          </p>
          {readOnly && (
            <button type="button" className="btn" disabled data-testid="context-window-apply-btn">
              Apply to daemon (unavailable — read-only)
            </button>
          )}
        </div>
        <span className="op-pill op-pill-info" data-testid="context-window-summary">
          {config.contextWindowMode === "auto"
            ? "Auto (Model Max)"
            : `${formatWindowTokens(config.contextWindowK)} window`}
        </span>
      </header>

      {/* Auto-Compact */}
      <div className="op-control-card" data-section="auto-compact">
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">Auto-Compact</span>
            <p className="op-control-hint">
              Automatically summarize older turns before context fills up.
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={config.autoCompactEnabled}
            aria-label="Toggle Auto-Compact"
            className={`op-switch ${config.autoCompactEnabled ? "is-on" : ""}`}
            onClick={() => dispatch({ type: "toggle_auto_compact" })}
          >
            <span className="op-switch-thumb" aria-hidden="true" />
            <span className="op-switch-text">{config.autoCompactEnabled ? "ON" : "OFF"}</span>
          </button>
        </div>

        <div className="op-control-body">
          <div className="op-preset-group" role="group" aria-label="Auto-Compact threshold presets">
            {AUTO_COMPACT_PRESETS.map((pct) => {
              const active = config.autoCompactThresholdPct === pct;
              return (
                <button
                  key={pct}
                  type="button"
                  aria-pressed={active}
                  disabled={!config.autoCompactEnabled}
                  className={`op-preset-btn ${active ? "is-active" : ""}`}
                  onClick={() => dispatch({ type: "set_auto_compact_threshold", pct })}
                >
                  {pct}%
                </button>
              );
            })}
          </div>

          <div className="op-number-field">
            <label htmlFor={compactInputId} className="op-field-label">
              Custom threshold ({AUTO_COMPACT_MIN}–{AUTO_COMPACT_MAX}%)
            </label>
            <div className="op-number-input-wrap">
              <input
                id={compactInputId}
                type="number"
                className="op-number-input"
                min={AUTO_COMPACT_MIN}
                max={AUTO_COMPACT_MAX}
                step={1}
                disabled={!config.autoCompactEnabled}
                value={config.autoCompactThresholdPct}
                onChange={(e) => dispatch({ type: "set_auto_compact_threshold", pct: e.target.value })}
              />
              <span className="op-unit">%</span>
            </div>
          </div>
        </div>
      </div>

      {/* Auto-Clear */}
      <div className="op-control-card" data-section="auto-clear">
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">Auto-Clear</span>
            <p className="op-control-hint">
              Reset stale thread context on a predictable operator policy.
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={config.autoClearEnabled}
            aria-label="Toggle Auto-Clear"
            className={`op-switch ${config.autoClearEnabled ? "is-on" : ""}`}
            onClick={() => dispatch({ type: "toggle_auto_clear" })}
          >
            <span className="op-switch-thumb" aria-hidden="true" />
            <span className="op-switch-text">{config.autoClearEnabled ? "ON" : "OFF"}</span>
          </button>
        </div>

        <div className="op-control-body">
          <div className="op-policy-list" role="radiogroup" aria-label="Auto-Clear trigger policy">
            {AUTO_CLEAR_POLICIES.map((policy) => {
              const checked = config.autoClearPolicy === policy.id;
              return (
                <button
                  key={policy.id}
                  type="button"
                  role="radio"
                  aria-checked={checked}
                  disabled={!config.autoClearEnabled}
                  className={`op-policy-option ${checked ? "is-active" : ""}`}
                  onClick={() => dispatch({ type: "set_auto_clear_policy", policy: policy.id })}
                >
                  <span className="op-policy-title">{policy.label}</span>
                  <span className="op-policy-desc">{policy.description}</span>
                </button>
              );
            })}
          </div>

          <p className="op-confirm-note" role="note" data-testid="handoff-preservation-note">
            Handoff summaries are preserved before clearing working context so active goals and
            decisions are never lost.
          </p>
        </div>
      </div>

      {/* Context Window Sizing */}
      <div className="op-control-card" data-section="context-window-sizing">
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">Context Window Sizing</span>
            <p className="op-control-hint">
              Cap active prompt context to balance prompt-cache hit rate and response latency.
            </p>
          </div>
          <span
            className={`op-impact-pill op-impact-${impact.tone}`}
            role="status"
            aria-live="polite"
            data-testid="context-impact-pill"
          >
            {impact.summary}
          </span>
        </div>

        <div className="op-control-body">
          <div className="op-preset-group" role="group" aria-label="Context window size presets">
            {CONTEXT_WINDOW_PRESETS.map((preset) => {
              const active =
                preset.id === "auto"
                  ? config.contextWindowMode === "auto"
                  : config.contextWindowMode === "custom" && config.contextWindowK === preset.tokensK;
              return (
                <button
                  key={preset.id}
                  type="button"
                  aria-pressed={active}
                  className={`op-preset-btn ${active ? "is-active" : ""}`}
                  onClick={() => dispatch({ type: "select_window_preset", presetId: preset.id })}
                >
                  {preset.label}
                </button>
              );
            })}
          </div>

          <div className="op-number-field">
            <label htmlFor={windowInputId} className="op-field-label">
              Custom window ({CONTEXT_WINDOW_MIN_K}–{CONTEXT_WINDOW_MAX_K} K tokens)
            </label>
            <div className="op-number-input-wrap">
              <input
                id={windowInputId}
                type="number"
                className="op-number-input"
                min={CONTEXT_WINDOW_MIN_K}
                max={CONTEXT_WINDOW_MAX_K}
                step={1}
                value={config.contextWindowK}
                onChange={(e) => dispatch({ type: "set_window_custom_k", tokensK: e.target.value })}
              />
              <span className="op-unit">K</span>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}

export interface ContextWindowPanelProps {
  initialConfig?: Partial<ContextWindowConfig>;
  storage?: StorageLike | null;
  /** Effective settings read from the host. */
  effectiveConfig?: ContextWindowConfig;
  /** True when the daemon policy can be read but applying edits is not wired yet. */
  readOnly?: boolean;
  /** Reports edits to the local draft. */
  onChange?: (config: ContextWindowConfig) => void;
}

export function ContextWindowPanel({ initialConfig, storage, effectiveConfig, readOnly = false, onChange }: ContextWindowPanelProps) {
  const [config, setConfig] = useState<ContextWindowConfig>(() =>
    initialConfig ? normalizeContextWindowConfig(initialConfig) : loadContextWindowConfig(storage),
  );

  // Holds the newest draft so several edits in one event build on each other.
  const latestConfig = useRef(config);
  const commitConfig = (next: ContextWindowConfig) => {
    if (next === latestConfig.current) return;
    latestConfig.current = next;
    setConfig(next);
    saveContextWindowConfig(next, storage);
    onChange?.(next);
  };

  const hostConfirmed = effectiveConfig !== undefined &&
    (Object.keys(config) as (keyof ContextWindowConfig)[]).every((key) => config[key] === effectiveConfig[key]);

  return (
    <ContextWindowPanelView
      config={config}
      hostConfirmed={hostConfirmed}
      readOnly={readOnly}
      dispatch={(action) => commitConfig(reduceContextWindowConfig(latestConfig.current, action))}
    />
  );
}
