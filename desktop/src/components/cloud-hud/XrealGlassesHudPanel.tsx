import { useEffect, useId, useState, type CSSProperties } from "react";

import "./cloud-hud.css";
import {
  XREAL_SAFE_INSET_MAX,
  XREAL_SAFE_INSET_MIN,
  defaultXrealHudTelemetry,
  formatHonestCount,
  formatHonestQuotaPct,
  loadXrealHudState,
  saveXrealHudState,
  setXrealAspectPreset,
  setXrealCenterSafeInset,
  setXrealTransparentLens,
  type StorageLike,
  type XrealAspectPreset,
  type XrealHudState,
  type XrealHudTelemetry,
} from "./cloudHudState";

export interface XrealGlassesHudPanelProps {
  /** Optional initial preset state (defaults to localStorage fw_desktop_xreal_hud_v1). */
  initialState?: XrealHudState;
  /** Optional live telemetry for the HUD preview strip. */
  telemetry?: XrealHudTelemetry;
  /** Optional storage adapter for deterministic tests. */
  storage?: StorageLike | null;
}

export interface XrealGlassesHudPanelViewProps {
  state: XrealHudState;
  telemetry: XrealHudTelemetry;
  onToggleTransparentLens: (enabled: boolean) => void;
  onAspectPresetChange: (preset: XrealAspectPreset) => void;
  onSafeInsetChange: (insetPct: number) => void;
}

/** Rounding must not turn a small or negative reading into "0 GB". */
function formatDiskHeadroomGb(gb: number): string {
  if (gb > 0 && gb < 0.5) return "<0.5 GB";
  if (gb < 0 && gb > -0.5) return "-<0.5 GB";
  return `${gb < 0 ? -Math.round(-gb) : Math.round(gb)} GB`;
}

export function XrealGlassesHudPanelView({
  state,
  telemetry,
  onToggleTransparentLens,
  onAspectPresetChange,
  onSafeInsetChange,
}: XrealGlassesHudPanelViewProps) {
  const baseId = useId();
  const safeInsetStyle = { "--xreal-safe-inset": `${state.centerSafeInsetPct}%` } as CSSProperties;
  const aspectClass = state.aspectPreset === "32:9_ultrawide" ? "preset-32-9" : "preset-16-10";
  const aspectSpecLabel =
    state.aspectPreset === "32:9_ultrawide"
      ? "32:9 Ultrawide Strip (3DoF micro-OLED)"
      : "16:10 Compact (1920×1200 micro-OLED)";

  const streamsLabel = formatHonestCount(telemetry.activeStreams);
  const ramLabel = formatHonestQuotaPct(telemetry.ramHeadroomPct, telemetry.ramVerified);
  const diskLabel =
    telemetry.diskVerified && telemetry.diskHeadroomGb !== null && Number.isFinite(telemetry.diskHeadroomGb)
      ? formatDiskHeadroomGb(telemetry.diskHeadroomGb)
      : "Unknown";
  const nextApprovalLabel =
    telemetry.approvalsVerified !== true
      ? "Unknown"
      : telemetry.nextApprovalAlert !== null && telemetry.nextApprovalAlert.trim().length > 0
        ? telemetry.nextApprovalAlert
        : "None pending";

  return (
    <section
      className="cloud-hud-panel"
      aria-labelledby={`${baseId}-heading`}
      data-component="xreal-glasses-hud-panel"
      data-transparent-lens={state.transparentLensBlack ? "true" : "false"}
      data-aspect-preset={state.aspectPreset}
      data-safe-inset-pct={state.centerSafeInsetPct}
    >
      <header className="cloud-hud-header">
        <div className="cloud-hud-title-row">
          <h2 id={`${baseId}-heading`}>XREAL 1S Smart Glasses HUD Preset</h2>
          <p className="cloud-hud-subtitle">
            Optical micro-OLED HUD tuning for 1920×1200 (16:10) and 32:9 ultrawide 3DoF displays.
          </p>
        </div>
      </header>

      <div className="cloud-hud-card xreal-controls-stack">
        {/* Pure #000000 transparent-lens toggle */}
        <div className="xreal-toggle-row">
          <div>
            <strong>Pure #000000 Transparent-Lens Mode</strong>
            <p className="cloud-hud-subtitle">
              Renders pure black (#000000) pixels as transparent optical pass-through on micro-OLED lenses.
            </p>
          </div>
          <button
            type="button"
            className="xreal-toggle-btn"
            aria-pressed={state.transparentLensBlack}
            onClick={() => onToggleTransparentLens(!state.transparentLensBlack)}
          >
            {state.transparentLensBlack ? "#000000 Transparent ON" : "Standard Dark OFF"}
          </button>
        </div>

        {/* Aspect preset selector */}
        <div
          className="cloud-hud-seg"
          role="radiogroup"
          aria-label="XREAL 1S HUD aspect preset"
        >
          <button
            type="button"
            role="radio"
            aria-checked={state.aspectPreset === "16:10_compact"}
            className={`cloud-hud-seg-btn${state.aspectPreset === "16:10_compact" ? " active" : ""}`}
            onClick={() => onAspectPresetChange("16:10_compact")}
          >
            <span>16:10 Compact</span>
            <span className="cloud-hud-tag">1920×1200</span>
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={state.aspectPreset === "32:9_ultrawide"}
            className={`cloud-hud-seg-btn${state.aspectPreset === "32:9_ultrawide" ? " active" : ""}`}
            onClick={() => onAspectPresetChange("32:9_ultrawide")}
          >
            <span>32:9 Ultrawide Strip</span>
            <span className="cloud-hud-tag">3DoF Wide</span>
          </button>
        </div>

        {/* Center-safe margin guard */}
        <div className="xreal-range-row">
          <div className="xreal-range-head">
            <label htmlFor={`${baseId}-safe-inset`}>
              <strong>Center-Safe Margin Guard</strong> (avoids edge color fringing)
            </label>
            <span className="cloud-hud-tag" data-safe-inset-readout="">
              {state.centerSafeInsetPct}% inset
            </span>
          </div>
          <input
            id={`${baseId}-safe-inset`}
            className="xreal-range-input"
            type="range"
            min={XREAL_SAFE_INSET_MIN}
            max={XREAL_SAFE_INSET_MAX}
            step={1}
            value={state.centerSafeInsetPct}
            aria-label="Center-safe margin inset percentage"
            onChange={(e) => onSafeInsetChange(Number(e.target.value))}
          />
        </div>
      </div>

      {/* High-contrast live HUD preview strip */}
      <article className="cloud-hud-card" aria-labelledby={`${baseId}-preview-h`}>
        <div className="cloud-hud-card-head">
          <h3 id={`${baseId}-preview-h`}>Live HUD Preview Strip</h3>
          <span className="cloud-hud-tag">{aspectSpecLabel}</span>
        </div>

        <div
          className={`xreal-hud-viewport ${aspectClass}${state.transparentLensBlack ? " transparent-lens" : ""}`}
          style={safeInsetStyle}
          data-hud-viewport=""
        >
          <div className="xreal-hud-strip">
            <div className="xreal-hud-row">
              <span className="xreal-hud-pill ok" data-hud-streams="">
                STREAMS: {streamsLabel}
              </span>
              <span className="xreal-hud-pill" data-hud-headroom="">
                RAM FREE: {ramLabel} · DISK FREE: {diskLabel}
              </span>
            </div>

            <div className="xreal-hud-row" aria-label="Provider HUD status">
              {telemetry.providers.map((item) => {
                const pct = formatHonestQuotaPct(item.usedPct, item.verified);
                const known = pct !== "Unknown";
                return (
                  <span
                    key={item.provider}
                    className={`xreal-hud-pill ${known ? "ok" : "unknown"}`}
                    data-hud-provider={item.provider.toLowerCase()}
                  >
                    {item.provider.toUpperCase()}: {pct}
                  </span>
                );
              })}
            </div>

            <div className="xreal-hud-alert" role="status" aria-live="polite" data-hud-alert="">
              NEXT APPROVAL: {nextApprovalLabel}
            </div>
          </div>
        </div>
      </article>
    </section>
  );
}

export function XrealGlassesHudPanel({
  initialState,
  telemetry = defaultXrealHudTelemetry(),
  storage,
}: XrealGlassesHudPanelProps = {}) {
  const [state, setState] = useState<XrealHudState>(() => initialState ?? loadXrealHudState(storage));

  // eslint-disable-next-line no-restricted-syntax -- write committed state to browser storage, including on mount.
  useEffect(() => {
    saveXrealHudState(state, storage);
  }, [state, storage]);

  return (
    <XrealGlassesHudPanelView
      state={state}
      telemetry={telemetry}
      onToggleTransparentLens={(enabled) => setState((prev) => setXrealTransparentLens(prev, enabled))}
      onAspectPresetChange={(preset) => setState((prev) => setXrealAspectPreset(prev, preset))}
      onSafeInsetChange={(insetPct) => setState((prev) => setXrealCenterSafeInset(prev, insetPct))}
    />
  );
}
