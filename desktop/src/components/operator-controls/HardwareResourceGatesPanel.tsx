import { useId, useRef, useState } from "react";

import {
  CPU_GATE_MAX,
  CPU_GATE_MIN,
  CPU_GATE_PRESETS,
  PARALLEL_RUNS_MAX,
  PARALLEL_RUNS_MIN,
  PARALLEL_RUNS_PRESETS,
  PARALLEL_RUNS_SUBTITLE,
  PR_QUEUE_CAP_MAX,
  PR_QUEUE_CAP_MIN,
  PR_QUEUE_CAP_PRESETS,
  RAM_GATE_MAX,
  RAM_GATE_MIN,
  RAM_GATE_PRESETS,
  STORAGE_GATE_MAX_GB,
  STORAGE_GATE_MIN_GB,
  STORAGE_GATE_PRESETS,
  isValidMagicDnsHost,
  loadHardwareGatesConfig,
  normalizeHardwareGatesConfig,
  reduceHardwareGatesConfig,
  saveHardwareGatesConfig,
  type HardwareGatesAction,
  type HardwareGatesConfig,
  type TailscaleHost,
} from "./hardwareGatesState";
import type { StorageLike } from "./storage";
import "./operator-controls.css";

export interface HardwareResourceGatesPanelViewProps {
  config: HardwareGatesConfig;
  hostConfirmed?: boolean;
  effectiveHosts?: readonly TailscaleHost[];
  dispatch: (action: HardwareGatesAction) => void;
  hostDraft?: string;
  onHostDraftChange?: (value: string) => void;
  hostError?: string | null;
  onAddHostSubmit?: () => void;
}

export function HardwareResourceGatesPanelView({
  config,
  hostConfirmed = false,
  effectiveHosts,
  dispatch,
  hostDraft = "",
  onHostDraftChange,
  hostError = null,
  onAddHostSubmit,
}: HardwareResourceGatesPanelViewProps) {
  const baseId = useId();
  const ramInputId = `${baseId}-ram-gate`;
  const cpuInputId = `${baseId}-cpu-gate`;
  const storageInputId = `${baseId}-storage-gate`;
  const parallelInputId = `${baseId}-parallel-runs`;
  const prCapInputId = `${baseId}-pr-queue-cap`;
  const customCoreInputId = `${baseId}-custom-core`;
  const magicDnsInputId = `${baseId}-magicdns-host`;

  return (
    <section className="op-panel" aria-labelledby={`${baseId}-heading`}>
      <header className="op-panel-head">
        <div className="op-panel-title-group">
          <h2 id={`${baseId}-heading`} className="op-panel-title">
            Hardware, Storage &amp; Core Gates
          </h2>
          <p className="op-panel-subtitle">
            Guard local RAM, CPU, disk headroom, parallel test throughput, core runtime, and
            Tailscale MagicDNS hosts.
          </p>
          <p className="op-control-hint" role="status">
            {hostConfirmed ? "Host confirmed" : "Draft · Pending host confirmation"}
          </p>
        </div>
      </header>

      {/* RAM Gate % */}
      <div className="op-control-card" data-section="ram-gate">
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">RAM Gate %</span>
            <p className="op-control-hint">
              Pause new heavy tasks when committed memory exceeds this threshold.
            </p>
          </div>
          <span className="op-pill op-pill-info">{config.ramGatePct}%</span>
        </div>

        <div className="op-control-body">
          <div className="op-preset-group" role="group" aria-label="RAM Gate presets">
            {RAM_GATE_PRESETS.map((pct) => (
              <button
                key={pct}
                type="button"
                aria-pressed={config.ramGatePct === pct}
                className={`op-preset-btn ${config.ramGatePct === pct ? "is-active" : ""}`}
                onClick={() => dispatch({ type: "set_ram_gate", pct })}
              >
                {pct}%
              </button>
            ))}
          </div>
          <div className="op-number-field">
            <label htmlFor={ramInputId} className="op-field-label">
              Custom RAM Gate ({RAM_GATE_MIN}–{RAM_GATE_MAX}%)
            </label>
            <div className="op-number-input-wrap">
              <input
                id={ramInputId}
                type="number"
                className="op-number-input"
                min={RAM_GATE_MIN}
                max={RAM_GATE_MAX}
                step={1}
                value={config.ramGatePct}
                onChange={(e) => dispatch({ type: "set_ram_gate", pct: e.target.value })}
              />
              <span className="op-unit">%</span>
            </div>
          </div>
        </div>
      </div>

      {/* CPU Gate % */}
      <div className="op-control-card" data-section="cpu-gate">
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">CPU Gate %</span>
            <p className="op-control-hint">
              Defer background jobs when host CPU utilization crosses this cap.
            </p>
          </div>
          <span className="op-pill op-pill-info">
            {config.cpuGateMode === "off" ? "Off" : `${config.cpuGatePct}%`}
          </span>
        </div>

        <div className="op-control-body">
          <div className="op-preset-group" role="group" aria-label="CPU Gate presets">
            {CPU_GATE_PRESETS.map((preset) => {
              const active =
                preset === "off"
                  ? config.cpuGateMode === "off"
                  : config.cpuGateMode === "limit" && config.cpuGatePct === preset;
              return (
                <button
                  key={String(preset)}
                  type="button"
                  aria-pressed={active}
                  className={`op-preset-btn ${active ? "is-active" : ""}`}
                  onClick={() =>
                    preset === "off"
                      ? dispatch({ type: "set_cpu_gate_off" })
                      : dispatch({ type: "set_cpu_gate", pct: preset })
                  }
                >
                  {preset === "off" ? "Off" : `${preset}%`}
                </button>
              );
            })}
          </div>
          <div className="op-number-field">
            <label htmlFor={cpuInputId} className="op-field-label">
              Custom CPU Gate ({CPU_GATE_MIN}–{CPU_GATE_MAX}%)
            </label>
            <div className="op-number-input-wrap">
              <input
                id={cpuInputId}
                type="number"
                className="op-number-input"
                min={CPU_GATE_MIN}
                max={CPU_GATE_MAX}
                step={1}
                value={config.cpuGatePct}
                onChange={(e) => dispatch({ type: "set_cpu_gate", pct: e.target.value })}
              />
              <span className="op-unit">%</span>
            </div>
          </div>
        </div>
      </div>

      {/* Storage / Disk Free Gate */}
      <div className="op-control-card" data-section="storage-gate">
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">Storage / Disk Free Gate</span>
            <p className="op-control-hint">
              Require minimum free disk space before creating worktrees, build artifacts, or logs.
            </p>
          </div>
          <span className="op-pill op-pill-info" data-testid="storage-gate-badge">
            {config.storageGateMode === "auto" ? "Auto" : `${config.storageGateFreeGb} GB`}
          </span>
        </div>

        <div className="op-control-body">
          <div className="op-preset-group" role="group" aria-label="Storage Gate presets">
            {STORAGE_GATE_PRESETS.map((preset) => {
              const active =
                preset === "auto"
                  ? config.storageGateMode === "auto"
                  : config.storageGateMode === "limit" && config.storageGateFreeGb === preset;
              return (
                <button
                  key={String(preset)}
                  type="button"
                  aria-pressed={active}
                  className={`op-preset-btn ${active ? "is-active" : ""}`}
                  onClick={() =>
                    preset === "auto"
                      ? dispatch({ type: "set_storage_gate_auto" })
                      : dispatch({ type: "set_storage_gate", gb: preset })
                  }
                >
                  {preset === "auto" ? "Auto" : `${preset} GB`}
                </button>
              );
            })}
          </div>
          <div className="op-number-field">
            <label htmlFor={storageInputId} className="op-field-label">
              Custom free disk minimum ({STORAGE_GATE_MIN_GB}–{STORAGE_GATE_MAX_GB} GB)
            </label>
            <div className="op-number-input-wrap">
              <input
                id={storageInputId}
                type="number"
                className="op-number-input"
                min={STORAGE_GATE_MIN_GB}
                max={STORAGE_GATE_MAX_GB}
                step={1}
                value={config.storageGateFreeGb}
                onChange={(e) => dispatch({ type: "set_storage_gate", gb: e.target.value })}
              />
              <span className="op-unit">GB</span>
            </div>
          </div>
        </div>
      </div>

      {/* Max Parallel Test & Build Runs */}
      <div className="op-control-card" data-section="parallel-runs">
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">Max Parallel Test &amp; Build Runs</span>
            <p className="op-control-hint">{PARALLEL_RUNS_SUBTITLE}</p>
          </div>
          <span className="op-pill op-pill-info">
            {config.parallelRunsMode === "auto" ? "Auto" : `${config.parallelRunsMax} runs`}
          </span>
        </div>

        <div className="op-control-body">
          <div className="op-preset-group" role="group" aria-label="Max Parallel Test & Build Runs presets">
            {PARALLEL_RUNS_PRESETS.map((preset) => {
              const active =
                preset === "auto"
                  ? config.parallelRunsMode === "auto"
                  : config.parallelRunsMode === "limit" && config.parallelRunsMax === preset;
              return (
                <button
                  key={String(preset)}
                  type="button"
                  aria-pressed={active}
                  className={`op-preset-btn ${active ? "is-active" : ""}`}
                  onClick={() =>
                    preset === "auto"
                      ? dispatch({ type: "set_parallel_runs_auto" })
                      : dispatch({ type: "set_parallel_runs", count: preset })
                  }
                >
                  {preset === "auto" ? "Auto" : String(preset)}
                </button>
              );
            })}
          </div>
          <div className="op-number-field">
            <label htmlFor={parallelInputId} className="op-field-label">
              Custom parallel runs ({PARALLEL_RUNS_MIN}–{PARALLEL_RUNS_MAX})
            </label>
            <div className="op-number-input-wrap">
              <input
                id={parallelInputId}
                type="number"
                className="op-number-input"
                min={PARALLEL_RUNS_MIN}
                max={PARALLEL_RUNS_MAX}
                step={1}
                value={config.parallelRunsMax}
                onChange={(e) => dispatch({ type: "set_parallel_runs", count: e.target.value })}
              />
              <span className="op-unit">runs</span>
            </div>
          </div>
        </div>
      </div>

      {/* Open PR / Queue Cap */}
      <div className="op-control-card" data-section="pr-queue-cap">
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">Open PR / Queue Cap</span>
            <p className="op-control-hint">
              Cap concurrent open pull requests and queued gate runs before pausing new dispatches.
            </p>
          </div>
          <span className="op-pill op-pill-info">
            {config.prQueueCapMode === "unlimited" ? "Unlimited" : `${config.prQueueCapMax} PRs`}
          </span>
        </div>

        <div className="op-control-body">
          <div className="op-preset-group" role="group" aria-label="Open PR / Queue Cap presets">
            {PR_QUEUE_CAP_PRESETS.map((preset) => {
              const active =
                preset === "unlimited"
                  ? config.prQueueCapMode === "unlimited"
                  : config.prQueueCapMode === "limit" && config.prQueueCapMax === preset;
              return (
                <button
                  key={String(preset)}
                  type="button"
                  aria-pressed={active}
                  className={`op-preset-btn ${active ? "is-active" : ""}`}
                  onClick={() =>
                    preset === "unlimited"
                      ? dispatch({ type: "set_pr_queue_cap_unlimited" })
                      : dispatch({ type: "set_pr_queue_cap", count: preset })
                  }
                >
                  {preset === "unlimited" ? "Unlimited" : String(preset)}
                </button>
              );
            })}
          </div>
          <div className="op-number-field">
            <label htmlFor={prCapInputId} className="op-field-label">
              Custom PR / queue cap ({PR_QUEUE_CAP_MIN}–{PR_QUEUE_CAP_MAX})
            </label>
            <div className="op-number-input-wrap">
              <input
                id={prCapInputId}
                type="number"
                className="op-number-input"
                min={PR_QUEUE_CAP_MIN}
                max={PR_QUEUE_CAP_MAX}
                step={1}
                value={config.prQueueCapMax}
                onChange={(e) => dispatch({ type: "set_pr_queue_cap", count: e.target.value })}
              />
              <span className="op-unit">PRs</span>
            </div>
          </div>
        </div>
      </div>

      {/* Install / Connect Your Own Core */}
      <div className="op-control-card" data-section="core-connection">
        <div className="op-control-copy">
          <span className="op-control-label">Install / Connect Your Own Core</span>
          <p className="op-control-hint">
            Choose the signed bundled Rust core or connect to a self-hosted Fleet Watch daemon.
          </p>
        </div>

        <div className="op-core-grid" role="radiogroup" aria-label="Install or Connect Core runtime">
          <button
            type="button"
            role="radio"
            aria-checked={config.coreMode === "bundled"}
            className={`op-core-option ${config.coreMode === "bundled" ? "is-active" : ""}`}
            onClick={() => dispatch({ type: "set_core_mode", mode: "bundled" })}
          >
            <span className="op-core-option-title">Bundled Rust Core (fw-core)</span>
            <span className="op-core-option-desc">Managed local binary with automatic updates.</span>
          </button>

          <button
            type="button"
            role="radio"
            aria-checked={config.coreMode === "custom"}
            className={`op-core-option ${config.coreMode === "custom" ? "is-active" : ""}`}
            onClick={() => dispatch({ type: "set_core_mode", mode: "custom" })}
          >
            <span className="op-core-option-title">Custom Core</span>
            <span className="op-core-option-desc">Connect your own binary path or local socket.</span>
          </button>
        </div>

        {config.coreMode === "custom" ? (
          <div className="op-text-field">
            <label htmlFor={customCoreInputId} className="op-field-label">
              Custom Core path or daemon URL
            </label>
            <input
              id={customCoreInputId}
              type="text"
              className="op-text-input"
              placeholder="e.g. /usr/local/bin/fw-core or unix:///tmp/fw-core.sock"
              value={config.customCoreEndpoint}
              onChange={(e) => dispatch({ type: "set_custom_core_endpoint", endpoint: e.target.value })}
            />
          </div>
        ) : null}
      </div>

      {/* Tailscale Envs */}
      <div className="op-control-card" data-section="tailscale-envs">
        <div className="op-control-row">
          <div className="op-control-copy">
            <span className="op-control-label">Tailscale Envs</span>
            <p className="op-control-hint">
              Route fleet status and remote runners over private MagicDNS hostnames.
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={config.tailscaleEnabled}
            aria-label="Toggle Tailscale Envs"
            className={`op-switch ${config.tailscaleEnabled ? "is-on" : ""}`}
            onClick={() => dispatch({ type: "toggle_tailscale" })}
          >
            <span className="op-switch-thumb" aria-hidden="true" />
            <span className="op-switch-text">{config.tailscaleEnabled ? "ON" : "OFF"}</span>
          </button>
        </div>

        <div className="op-control-body">
          <ul className="op-host-list" aria-label="MagicDNS hosts">
            {config.tailscaleHosts.map((host) => {
              const online = effectiveHosts?.find((effective) => effective.hostname === host.hostname)?.online;
              return (
                <li key={host.hostname} className="op-host-item">
                  <div className="op-host-copy">
                    <span className="op-host-label">{host.label}</span>
                    <span className="op-host-dns">{host.hostname}</span>
                  </div>
                  <div className="op-host-actions">
                    <span className={`op-pill ${online ? "op-pill-ok" : "op-pill-muted"}`}>
                      {online === undefined ? "Unknown" : online ? "Online" : "Offline"}
                    </span>
                    <button
                      type="button"
                      className="op-icon-btn"
                      aria-label={`Remove ${host.hostname}`}
                      onClick={() => dispatch({ type: "remove_tailscale_host", hostname: host.hostname })}
                    >
                      Remove
                    </button>
                  </div>
                </li>
              );
            })}
          </ul>

          <div className="op-add-host-row">
            <label htmlFor={magicDnsInputId} className="op-field-label">
              Add MagicDNS host
            </label>
            <div className="op-add-host-controls">
              <input
                id={magicDnsInputId}
                type="text"
                className="op-text-input"
                placeholder="node.tailnet.example"
                value={hostDraft}
                aria-invalid={hostError ? "true" : undefined}
                onChange={(e) => onHostDraftChange?.(e.target.value)}
              />
              <button
                type="button"
                className="op-preset-btn"
                onClick={() => onAddHostSubmit?.()}
              >
                Add Host
              </button>
            </div>
            {hostError ? (
              <p className="op-field-error" role="alert">
                {hostError}
              </p>
            ) : null}
          </div>
        </div>
      </div>
    </section>
  );
}

export interface HardwareResourceGatesPanelProps {
  initialConfig?: Partial<HardwareGatesConfig>;
  storage?: StorageLike | null;
  /** Effective settings read from the host. */
  effectiveConfig?: HardwareGatesConfig;
  /** Reports edits to the local draft. */
  onChange?: (config: HardwareGatesConfig) => void;
}

export function HardwareResourceGatesPanel({
  initialConfig,
  storage,
  effectiveConfig,
  onChange,
}: HardwareResourceGatesPanelProps) {
  const [config, setConfig] = useState<HardwareGatesConfig>(() =>
    initialConfig ? normalizeHardwareGatesConfig(initialConfig) : loadHardwareGatesConfig(storage),
  );
  const [hostDraft, setHostDraft] = useState("");
  const [hostError, setHostError] = useState<string | null>(null);

  // Holds the newest draft so several edits in one event build on each other.
  const latestConfig = useRef(config);
  const commitConfig = (next: HardwareGatesConfig) => {
    if (next === latestConfig.current) return;
    latestConfig.current = next;
    setConfig(next);
    saveHardwareGatesConfig(next, storage);
    onChange?.(next);
  };

  const dispatch = (action: HardwareGatesAction) => {
    commitConfig(reduceHardwareGatesConfig(latestConfig.current, action));
  };
  const handleAddHostSubmit = () => {
    const trimmed = hostDraft.trim();
    if (!isValidMagicDnsHost(trimmed)) {
      setHostError("Enter a valid MagicDNS hostname (for example, build-box.tailnet.example).");
      return;
    }
    setHostError(null);
    dispatch({ type: "add_tailscale_host", hostname: trimmed });
    setHostDraft("");
  };

  const { tailscaleHosts, ...settings } = config;
  const effectiveHosts = effectiveConfig?.tailscaleHosts;
  const hostConfirmed = effectiveConfig !== undefined &&
    (Object.keys(settings) as (keyof typeof settings)[]).every((key) => settings[key] === effectiveConfig[key]) &&
    effectiveHosts?.length === tailscaleHosts.length &&
    tailscaleHosts.every(({ hostname, label }) =>
      effectiveHosts.some((host) => host.hostname === hostname && host.label === label),
    );

  return (
    <HardwareResourceGatesPanelView
      config={config}
      hostConfirmed={hostConfirmed}
      effectiveHosts={effectiveHosts}
      dispatch={dispatch}
      hostDraft={hostDraft}
      onHostDraftChange={(v) => {
        setHostDraft(v);
        if (hostError) setHostError(null);
      }}
      hostError={hostError}
      onAddHostSubmit={handleAddHostSubmit}
    />
  );
}
