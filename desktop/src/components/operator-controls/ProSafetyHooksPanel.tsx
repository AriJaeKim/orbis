import { useId, useRef, useState } from "react";

import {
  ALL_PRO_SAFETY_ITEMS,
  PRO_SAFETY_HOOKS,
  PRO_SAFETY_RULES,
  formatInvolvesLine,
  loadProSafetyConfig,
  normalizeProSafetyConfig,
  reduceProSafetyConfig,
  saveProSafetyConfig,
  type ProSafetyAction,
  type ProSafetyConfig,
  type ProSafetyItemSpec,
} from "./proSafetyState";
import type { StorageLike } from "./storage";
import "./operator-controls.css";

export interface ProSafetyHooksPanelViewProps {
  config: ProSafetyConfig;
  effectiveConfig?: ProSafetyConfig;
  dispatch: (action: ProSafetyAction) => void;
  onApply?: () => void;
  applying?: boolean;
  applyError?: string;
}

function SafetyItemRow({
  item,
  draftEnabled,
  effectiveEnabled,
  bypassed,
  draftMasterDisabled,
  applying,
  onToggle,
}: {
  item: ProSafetyItemSpec;
  draftEnabled: boolean;
  effectiveEnabled?: boolean;
  bypassed: boolean;
  draftMasterDisabled: boolean;
  applying: boolean;
  onToggle: () => void;
}) {
  return (
    <li className={`op-safety-item ${bypassed ? "is-bypassed" : ""}`} data-safety-id={item.id}>
      <div className="op-control-row">
        <div className="op-control-copy">
          <div className="op-safety-name-row">
            <span className="op-control-label">{item.name}</span>
            {effectiveEnabled === undefined ? (
              <span className="op-pill op-pill-muted">Unconfirmed</span>
            ) : bypassed ? (
              <span className="op-pill op-pill-warn">Master setting off</span>
            ) : effectiveEnabled ? (
              <span className="op-pill op-pill-muted">Selected</span>
            ) : (
              <span className="op-pill op-pill-muted">Unselected</span>
            )}
          </div>
          <p className="op-control-hint">{item.description}</p>
        </div>

        <button
          type="button"
          role="switch"
          aria-checked={draftEnabled}
          aria-label={`Toggle ${item.name}`}
          disabled={draftMasterDisabled || applying}
          className={`op-switch ${draftEnabled && !draftMasterDisabled ? "is-on" : ""}`}
          onClick={onToggle}
        >
          <span className="op-switch-thumb" aria-hidden="true" />
          <span className="op-switch-text">{draftEnabled ? "ON" : "OFF"}</span>
        </button>
      </div>

      <div className="op-involves-chip" data-testid={`involves-${item.id}`}>
        {formatInvolvesLine(item.involves)}
      </div>
    </li>
  );
}

export function ProSafetyHooksPanelView({
  config,
  effectiveConfig,
  dispatch,
  onApply,
  applying = false,
  applyError,
}: ProSafetyHooksPanelViewProps) {
  const baseId = useId();
  const hostDisabled = effectiveConfig?.masterDisableHooks === true;
  const selectedHookCount = PRO_SAFETY_HOOKS.filter((h) => effectiveConfig?.enabledById[h.id]).length;
  const hostConfirmed = effectiveConfig !== undefined &&
    config.masterDisableHooks === effectiveConfig.masterDisableHooks &&
    ALL_PRO_SAFETY_ITEMS.every((item) => config.enabledById[item.id] === effectiveConfig.enabledById[item.id]);

  return (
    <section className="op-panel" aria-labelledby={`${baseId}-heading`}>
      <header className="op-panel-head">
        <div className="op-panel-title-group">
          <h2 id={`${baseId}-heading`} className="op-panel-title">
            Pro Safety &amp; Pre-Tool Hooks
          </h2>
          <p className="op-panel-subtitle">
            Host confirmation covers settings only. Hook registration and enforcement
            are unverified.
          </p>
          <p className="op-control-hint" role="status">
            {hostConfirmed ? "Host confirmed settings" : "Draft · Pending host confirmation"}
          </p>
        </div>
        <span
          className={`op-pill ${!effectiveConfig ? "op-pill-muted" : hostDisabled ? "op-pill-bad" : "op-pill-ok"}`}
          data-testid="pro-safety-status-pill"
        >
          {!effectiveConfig ? "Host status unknown" : hostDisabled
            ? "Master setting off"
            : `${selectedHookCount}/${PRO_SAFETY_HOOKS.length} hooks selected`}
        </span>
      </header>

      {/* Under-the-Hood Master Disable Hooks */}
      <div
        className={`op-control-card op-danger-card ${hostDisabled ? "is-danger-active" : ""}`}
        data-section="master-disable-hooks"
      >
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">Under-the-Hood: Disable All Hooks</span>
            <p className="op-control-hint">
              Request a master disable while preserving individual selections.
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={config.masterDisableHooks}
            aria-label="Master Disable All Hooks"
            disabled={applying}
            className={`op-switch op-switch-danger ${config.masterDisableHooks ? "is-on" : ""}`}
            onClick={() => dispatch({ type: "toggle_master_disable" })}
          >
            <span className="op-switch-thumb" aria-hidden="true" />
            <span className="op-switch-text">{config.masterDisableHooks ? "ON" : "OFF"}</span>
          </button>
        </div>

        {hostDisabled ? (
          <div className="op-alert-banner" role="alert" aria-live="assertive" data-testid="hooks-disabled-warning">
            The host saved the master disable setting. Check the client before relying on it.
          </div>
        ) : null}
      </div>

      {/* Pre-Tool & Safety Hooks */}
      <div className="op-control-card" data-section="pro-hooks-list">
        <h3 className="op-group-heading">Pre-Tool &amp; Safety Hooks</h3>
        <ul className="op-safety-list">
          {PRO_SAFETY_HOOKS.map((hook) => (
            <SafetyItemRow
              key={hook.id}
              item={hook}
              draftEnabled={Boolean(config.enabledById[hook.id])}
              effectiveEnabled={effectiveConfig?.enabledById[hook.id]}
              bypassed={hostDisabled}
              draftMasterDisabled={config.masterDisableHooks}
              applying={applying}
              onToggle={() => dispatch({ type: "toggle_item", id: hook.id })}
            />
          ))}
        </ul>
      </div>

      {/* Safety Rules */}
      <div className="op-control-card" data-section="pro-safety-rules">
        <h3 className="op-group-heading">Safety Rules</h3>
        <ul className="op-safety-list">
          {PRO_SAFETY_RULES.map((rule) => (
            <SafetyItemRow
              key={rule.id}
              item={rule}
              draftEnabled={Boolean(config.enabledById[rule.id])}
              effectiveEnabled={effectiveConfig?.enabledById[rule.id]}
              bypassed={hostDisabled}
              draftMasterDisabled={config.masterDisableHooks}
              applying={applying}
              onToggle={() => dispatch({ type: "toggle_item", id: rule.id })}
            />
          ))}
        </ul>
      </div>
      {onApply && (
        <button type="button" className="op-preset-btn" onClick={onApply} disabled={applying || hostConfirmed}>
          {applying ? "Waiting for host…" : "Request host authorization"}
        </button>
      )}
      {applyError && <p role="alert" className="op-control-hint">{applyError}</p>}
    </section>
  );
}

export interface ProSafetyHooksPanelProps {
  initialConfig?: Partial<ProSafetyConfig>;
  storage?: StorageLike | null;
  /** Reports edits to the local draft. */
  onChange?: (config: ProSafetyConfig) => void;
  /** Authorize the request and return the host's verified effective settings, or null when unconfirmed. */
  onAuthorizeSafetyChange?: (draft: ProSafetyConfig) => ProSafetyConfig | null | Promise<ProSafetyConfig | null>;
}

export function ProSafetyHooksPanel({
  initialConfig, storage, onChange, onAuthorizeSafetyChange,
}: ProSafetyHooksPanelProps) {
  const [config, setConfig] = useState<ProSafetyConfig>(() =>
    initialConfig ? normalizeProSafetyConfig(initialConfig) : loadProSafetyConfig(storage),
  );

  const [effectiveConfig, setEffectiveConfig] = useState<ProSafetyConfig>();
  const [applying, setApplying] = useState(false);
  const [applyError, setApplyError] = useState<string>();
  const applyingRef = useRef(false);
  // Holds the newest draft so several edits in one event build on each other.
  const latestConfig = useRef(config);
  const commitConfig = (next: ProSafetyConfig) => {
    if (next === latestConfig.current) return;
    latestConfig.current = next;
    setConfig(next);
    saveProSafetyConfig(next, storage);
    onChange?.(next);
  };

  const authorize = async () => {
    if (!onAuthorizeSafetyChange || applying || applyingRef.current) return;
    applyingRef.current = true;
    setApplying(true);
    setApplyError(undefined);
    try {
      const confirmed = await onAuthorizeSafetyChange(config);
      if (confirmed && typeof confirmed.masterDisableHooks === "boolean" &&
        ALL_PRO_SAFETY_ITEMS.every((item) => typeof confirmed.enabledById?.[item.id] === "boolean")) {
        setEffectiveConfig(normalizeProSafetyConfig(confirmed));
      } else {
        setApplyError("The host did not confirm this safety change.");
      }
    } catch {
      setApplyError("The host did not confirm this safety change.");
    } finally {
      applyingRef.current = false;
      setApplying(false);
    }
  };

  return (
    <ProSafetyHooksPanelView
      config={config}
      effectiveConfig={effectiveConfig}
      applying={applying}
      applyError={applyError}
      onApply={onAuthorizeSafetyChange ? authorize : undefined}
      dispatch={(action) => {
        setApplyError(undefined);
        commitConfig(reduceProSafetyConfig(latestConfig.current, action));
      }}
    />
  );
}
