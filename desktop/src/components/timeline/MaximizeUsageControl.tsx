import { useEffect, useMemo, useState } from "react";
import type {
  MaximizeUsageControlProps,
  MaximizeUsageLeverDef,
  MaximizeUsageLeverKey,
  MaximizeUsageModules,
  MaximizeUsageProjection,
  MaximizeUsageState,
  ProviderQuotaPill,
  StorageLike,
} from "./types";

export const MAX_USAGE_STORAGE_KEY = "fw_desktop_maximize_usage_v1";
export const MAX_USAGE_BASELINE_PCT = 40;
export const MAX_USAGE_MAX_PCT = 98;

export const MAX_USAGE_LEVERS: readonly MaximizeUsageLeverDef[] = [
  {
    key: "kickoff",
    index: 1,
    label: "5h Window Kickoff",
    description: "Start rolling 5h clock early for 3 windows/day",
    gain: 16,
  },
  {
    key: "glidePath",
    index: 2,
    label: "Weekly Glide Path",
    description: "Auto-escalate tier/effort when under pace, step down when ahead",
    gain: 14,
  },
  {
    key: "endBurn",
    index: 3,
    label: "End-of-Window Burn",
    description: "Drain queued tests/docs/audits before reset",
    gain: 11,
  },
  {
    key: "cacheBatch",
    index: 4,
    label: "Cache-Warmth Batching",
    description: "Group same-repo work inside 5-min prompt-cache TTL",
    gain: 8,
  },
  {
    key: "spillover",
    index: 5,
    label: "Cross-Provider Spillover",
    description: "Route overflow to secondary provider or local compute at 85% of 5h window",
    gain: 7,
  },
] as const;

export function createDefaultMaximizeUsageState(
  overrides?: Partial<MaximizeUsageState>,
): MaximizeUsageState {
  const defaultModules: MaximizeUsageModules = {
    kickoff: true,
    glidePath: true,
    endBurn: true,
    cacheBatch: true,
    spillover: true,
  };
  return {
    enabled: overrides?.enabled ?? true,
    telemetryUnknown: overrides?.telemetryUnknown ?? false,
    modules: {
      ...defaultModules,
      ...(overrides?.modules ?? {}),
    },
  };
}

function getDefaultStorage(): StorageLike | null {
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      return window.localStorage;
    }
  } catch {
    // Ignore restricted storage access
  }
  return null;
}

export function loadMaximizeUsageState(
  storageKey: string = MAX_USAGE_STORAGE_KEY,
  storage?: StorageLike | null,
  fallback?: Partial<MaximizeUsageState>,
): MaximizeUsageState {
  const base = createDefaultMaximizeUsageState(fallback);
  const store = storage === undefined ? getDefaultStorage() : storage;
  if (!store) return base;
  try {
    const raw = store.getItem(storageKey);
    if (!raw) return base;
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object") return base;
    const rec = parsed as Record<string, unknown>;
    if (typeof rec.enabled === "boolean") base.enabled = rec.enabled;
    if (typeof rec.telemetryUnknown === "boolean") base.telemetryUnknown = rec.telemetryUnknown;
    if (rec.modules && typeof rec.modules === "object") {
      const modRec = rec.modules as Record<string, unknown>;
      for (const lv of MAX_USAGE_LEVERS) {
        if (typeof modRec[lv.key] === "boolean") {
          base.modules[lv.key] = modRec[lv.key] as boolean;
        }
      }
    }
  } catch {
    // Ignore corrupt JSON in storage
  }
  return base;
}

export function saveMaximizeUsageState(
  state: MaximizeUsageState,
  storageKey: string = MAX_USAGE_STORAGE_KEY,
  storage?: StorageLike | null,
): void {
  const store = storage === undefined ? getDefaultStorage() : storage;
  if (!store) return;
  try {
    store.setItem(
      storageKey,
      JSON.stringify({
        enabled: Boolean(state.enabled),
        telemetryUnknown: Boolean(state.telemetryUnknown),
        modules: { ...state.modules },
      }),
    );
  } catch {
    // Ignore quota / unavailable storage
  }
}

/** Fail closed when provider readings are absent or metered readings are unavailable. */
export function deriveTelemetryUnknownFromProviders(
  providers?: ProviderQuotaPill[],
): boolean {
  if (!providers || providers.length === 0) return true;
  return providers.some((p) => {
    if (p.metered === false) return false;
    return p.live === false || !Number.isFinite(p.usedPct);
  });
}

/** True when providers are present but none is metered, so there is no pacing window to fill. */
export function hasOnlyUnmeteredProviders(providers?: ProviderQuotaPill[]): boolean {
  return Boolean(providers?.length) && providers!.every((p) => p.metered === false);
}

export function computeMaximizeUsageProjection(
  state: MaximizeUsageState,
  externalTelemetryUnknown = false,
  unmeteredOnly = false,
): MaximizeUsageProjection {
  const telemetryUnknown = Boolean(externalTelemetryUnknown || state.telemetryUnknown);
  let activeCount = 0;
  let gain = 0;
  for (const lv of MAX_USAGE_LEVERS) {
    if (state.modules[lv.key]) {
      activeCount += 1;
      if (state.enabled) gain += lv.gain;
    }
  }

  if (telemetryUnknown || unmeteredOnly) {
    return {
      mode: "HOLD",
      holdReason: telemetryUnknown ? "telemetry_unknown" : "unmetered_only",
      telemetryUnknown,
      enabled: state.enabled,
      activeCount,
      total: MAX_USAGE_LEVERS.length,
      baseline: MAX_USAGE_BASELINE_PCT,
      gain: 0,
      projected: null,
    };
  }

  if (!state.enabled || activeCount === 0) {
    return {
      mode: "OFF",
      holdReason: null,
      telemetryUnknown: false,
      enabled: state.enabled,
      activeCount,
      total: MAX_USAGE_LEVERS.length,
      baseline: MAX_USAGE_BASELINE_PCT,
      gain: 0,
      projected: MAX_USAGE_BASELINE_PCT,
    };
  }

  const projected = Math.min(MAX_USAGE_MAX_PCT, MAX_USAGE_BASELINE_PCT + gain);
  return {
    mode: "ON",
    holdReason: null,
    telemetryUnknown: false,
    enabled: true,
    activeCount,
    total: MAX_USAGE_LEVERS.length,
    baseline: MAX_USAGE_BASELINE_PCT,
    gain,
    projected,
  };
}

export interface MaximizeUsageLiveCopy {
  badgeText: string;
  badgeTone: "ok" | "accent" | "amber" | "neutral";
  pillClass: string;
  ledTone: "ok" | "accent" | "amber" | "idle";
  liveText: string;
}

export function getMaximizeUsageLiveCopy(
  state: MaximizeUsageState,
  projection: MaximizeUsageProjection,
  spilloverRouteLabel = "Primary → Secondary / Local Compute",
): MaximizeUsageLiveCopy {
  if (projection.mode === "HOLD") {
    return {
      badgeText: "Maximize Usage: HOLD",
      badgeTone: "amber",
      pillClass: "maxu-live-pill is-unknown",
      ledTone: "amber",
      liveText:
        projection.holdReason === "unmetered_only"
          ? "Maximize Usage: HOLD · Only unmetered providers, no pacing window to fill"
          : "Maximize Usage: HOLD · Local readings unknown (≠ 0%)",
    };
  }

  if (projection.mode === "OFF") {
    return {
      badgeText: "Maximize Usage: OFF",
      badgeTone: "neutral",
      pillClass: "maxu-live-pill is-off",
      ledTone: "idle",
      liveText: `Maximize Usage: OFF · Illustrative baseline (~${projection.baseline}%)`,
    };
  }

  const projected = projection.projected ?? projection.baseline;
  const isPeak = projected >= 90;
  const warmAndSpill = state.modules.cacheBatch && state.modules.spillover;
  const detail = warmAndSpill
    ? `Warm-cache batching + spillover (${spilloverRouteLabel})`
    : `${projection.activeCount}/${projection.total} levers selected`;

  return {
    badgeText: "Maximize Usage: ON",
    badgeTone: isPeak ? "ok" : "accent",
    pillClass: `maxu-live-pill ${isPeak ? "is-on" : "is-partial"}`,
    ledTone: isPeak ? "ok" : "accent",
    liveText: `Maximize Usage: ON · Illustrative preview: ${detail}`,
  };
}

export function formatProviderQuotaSummary(
  providers: ProviderQuotaPill[] | undefined,
  projection: MaximizeUsageProjection,
): string {
  const parts: string[] = [];
  if (providers && providers.length > 0) {
    for (const p of providers.slice(0, 2)) {
      if (p.metered === false) {
        parts.push(`${p.name} Unmetered`);
      } else if (p.live === false || p.usedPct === null || !Number.isFinite(p.usedPct)) {
        parts.push(`${p.name} Unknown`);
      } else {
        const window = p.windowLabel ? ` ${p.windowLabel}` : "";
        parts.push(`${p.name}${window} ${Math.round(p.usedPct)}%`);
      }
    }
  }
  const tail =
    projection.mode === "HOLD"
      ? projection.holdReason === "unmetered_only" ? "No pacing window" : "Unknown ≠ 0%"
      : projection.mode === "ON" && projection.projected !== null
        ? `Preview ~${projection.projected}%`
        : `Baseline preview ~${projection.baseline}%`;
  parts.push(tail);
  return parts.join(" · ");
}

function tagClass(tone: "ok" | "accent" | "amber" | "neutral"): string {
  return tone === "neutral" ? "fw-tl-tag" : `fw-tl-tag ${tone}`;
}

function ledClass(tone: "ok" | "accent" | "amber" | "idle"): string {
  return tone === "idle" ? "fw-tl-led" : `fw-tl-led ${tone}`;
}

export interface MaximizeUsageControlViewProps {
  state: MaximizeUsageState;
  projection: MaximizeUsageProjection;
  providers?: ProviderQuotaPill[];
  defaultOpen?: boolean;
  spilloverRouteLabel?: string;
  allowTelemetryUnknownToggle?: boolean;
  externalTelemetryUnknown?: boolean;
  onToggleEnabled: () => void;
  onToggleLever: (key: MaximizeUsageLeverKey) => void;
  onToggleTelemetryUnknown: () => void;
  children?: MaximizeUsageControlProps["children"];
}

/** Hook-free presentation component for direct rendering and deterministic unit testing. */
export function MaximizeUsageControlView({
  state,
  projection,
  providers,
  defaultOpen = false,
  spilloverRouteLabel = "Primary → Secondary / Local Compute",
  allowTelemetryUnknownToggle = true,
  externalTelemetryUnknown = false,
  onToggleEnabled,
  onToggleLever,
  onToggleTelemetryUnknown,
  children,
}: MaximizeUsageControlViewProps) {
  const liveCopy = getMaximizeUsageLiveCopy(state, projection, spilloverRouteLabel);
  const quotaPillText = formatProviderQuotaSummary(providers, projection);

  const unmeteredHold = projection.holdReason === "unmetered_only";
  const isPeak = projection.mode === "ON" && (projection.projected ?? 0) >= 90;
  const masterTagTone: "ok" | "accent" | "amber" | "neutral" =
    projection.mode === "HOLD"
      ? "amber"
      : projection.mode === "OFF"
        ? "neutral"
        : isPeak
          ? "ok"
          : "accent";

  const masterTagText =
    projection.mode === "HOLD"
      ? unmeteredHold ? "HOLD · Unmetered" : "UNKNOWN ≠ 0%"
      : projection.mode === "OFF"
        ? `OFF · ~${projection.baseline}% avg`
        : `Preview ~${projection.baseline}% → ~${projection.projected}%`;

  const bigValText =
    projection.mode === "HOLD"
      ? unmeteredHold ? "UNMETERED" : "UNKNOWN (≠ 0%)"
      : `~${projection.projected ?? projection.baseline}%`;

  const bigValClass =
    projection.mode === "HOLD"
      ? "maxu-big-val is-unknown"
      : projection.mode === "OFF"
        ? "maxu-big-val is-baseline"
        : isPeak
          ? "maxu-big-val"
          : "maxu-big-val is-partial";

  const deltaText =
    projection.mode === "HOLD"
      ? unmeteredHold ? "No quota to pace" : "Stale probe · not 0%"
      : `+${projection.gain}% vs ~${projection.baseline}% avg`;

  const statusBadgeText =
    projection.mode === "HOLD"
      ? unmeteredHold ? "HOLD · No Metered Provider" : "HOLD · Quota Readings Unavailable"
      : projection.mode === "OFF"
        ? "Baseline · Unoptimized"
        : isPeak
          ? "Preview Within Target Range"
          : `Optimized · ${projection.activeCount}/${projection.total} levers`;

  const fillClass =
    projection.mode === "HOLD"
      ? "maxu-fill is-unknown"
      : projection.mode === "OFF"
        ? "maxu-fill is-baseline"
        : "maxu-fill";

  const fillWidth =
    projection.mode === "HOLD"
      ? "100%"
      : `${projection.projected ?? projection.baseline}%`;

  const readoutSummaryText =
    unmeteredHold
      ? `Only unmetered providers are present, so there is no usage window to maximize. ${projection.activeCount} / ${projection.total} levers armed once a metered provider reports.`
      : projection.mode === "HOLD"
      ? `Local readings unknown — never coerced to 0%. ${projection.activeCount} / ${projection.total} levers armed once verified.`
      : projection.mode === "OFF"
        ? `${projection.enabled ? "0" : `Paused · ${projection.activeCount}`} / ${projection.total} levers active · Unoptimized subscription pace`
        : `${projection.activeCount} / ${projection.total} levers ON · ${
            isPeak ? "inside 90–98% target" : "toggle remaining levers to reach 90–98%"
          } · Unknown ≠ 0% enforced`;

  return (
    <details
      className="timeline-quota-details"
      open={defaultOpen || undefined}
      data-testid="timeline-quota-details"
    >
      <summary className="timeline-quota-summary">
        <div className="timeline-quota-summary-left">
          <div className="timeline-quota-summary-title">
            <span>Quota &amp; Maximize Usage Details</span>
            <span
              className={tagClass(liveCopy.badgeTone)}
              data-testid="timeline-max-usage-badge"
            >
              {liveCopy.badgeText}
            </span>
            <span
              className={tagClass(masterTagTone)}
              data-testid="timeline-quota-summary-pill"
            >
              {quotaPillText}
            </span>
          </div>
          <div
            className="timeline-quota-summary-sub"
            data-testid="timeline-quota-summary-sub"
          >
            {liveCopy.liveText}
          </div>
        </div>
        <span className="timeline-quota-chevron" aria-hidden="true">
          ▾
        </span>
      </summary>

      <div className="timeline-quota-body">
        {children}

        <div
          className={`maxu-card${projection.mode === "OFF" ? " is-paused" : ""}`}
          data-testid="maximize-usage-card"
        >
          <div className="maxu-head">
            <div className="maxu-head-copy">
              <div className="maxu-title-row">
                <span className={ledClass(liveCopy.ledTone)} aria-hidden="true" />
                <h2 className="maxu-title">Maximize Usage Mode</h2>
                <span className={tagClass(masterTagTone)} data-testid="maxu-master-tag">
                  {masterTagText}
                </span>
              </div>
              <p className="maxu-desc">
                Turns ~40% average subscription use into ~90–98% value without mid-day walls.
                Toggle any of the 5 modular levers independently.
              </p>
            </div>
            <button
              className="fw-hw-toggle"
              type="button"
              role="switch"
              data-maxu-master="true"
              aria-checked={state.enabled}
              aria-label="Toggle Maximize Usage Mode"
              onClick={onToggleEnabled}
            />
          </div>

          <div className={liveCopy.pillClass} role="status" aria-live="polite" data-testid="maxu-live-pill">
            <span className={ledClass(liveCopy.ledTone)} aria-hidden="true" />
            <span>{liveCopy.liveText}</span>
          </div>

          <div
            className={`maxu-readout${projection.mode === "HOLD" ? " is-unknown" : ""}`}
            data-testid="maxu-readout"
          >
            <div className="maxu-readout-top">
              <span className="maxu-readout-kicker">Illustrative Subscription Utilization</span>
              <span className={tagClass(masterTagTone)} data-testid="maxu-status-badge">
                {statusBadgeText}
              </span>
            </div>
            <div className="maxu-readout-val-row">
              <span className={bigValClass} data-testid="maxu-projected-val">
                {bigValText}
              </span>
              <span className={tagClass(masterTagTone)} data-testid="maxu-delta-badge">
                {deltaText}
              </span>
            </div>
            <div className="maxu-track" aria-label="Projected subscription utilization meter">
              <div className="maxu-target-zone" title="Target 90–98% value zone" />
              <div className="maxu-baseline-tick" title="Typical ~40% unoptimized baseline" />
              <div className={fillClass} style={{ width: fillWidth }} />
            </div>
            <div className="maxu-readout-foot">
              <span data-testid="maxu-readout-summary">{readoutSummaryText}</span>
              {allowTelemetryUnknownToggle && (
                <button
                  className={`fw-tl-mini-btn${projection.telemetryUnknown ? " is-active" : ""}`}
                  type="button"
                  data-maxu-telemetry-toggle="true"
                  aria-pressed={projection.telemetryUnknown}
                  disabled={externalTelemetryUnknown}
                  title="Simulate stale/unknown local readings to verify Unknown ≠ 0% discipline"
                  onClick={onToggleTelemetryUnknown}
                >
                  {projection.telemetryUnknown
                    ? "Local Readings: Unknown ≠ 0%"
                    : "Local Readings: Live"}
                </button>
              )}
            </div>
          </div>

          <div
            className={`maxu-modules${state.enabled ? "" : " is-muted"}`}
            role="group"
            aria-label="Maximize Usage modular levers"
          >
            {MAX_USAGE_LEVERS.map((lv) => {
              const isOn = Boolean(state.modules[lv.key]);
              const activeGain = isOn && state.enabled;
              return (
                <div className="maxu-mod-row" key={lv.key}>
                  <div className="maxu-mod-copy">
                    <div className="maxu-mod-head">
                      <span className="maxu-mod-name">
                        {lv.index}. {lv.label}
                      </span>
                      <span className={`maxu-mod-gain${activeGain ? "" : " is-off"}`}>
                        {activeGain ? `+${lv.gain}%` : `+${lv.gain}% off`}
                      </span>
                    </div>
                    <div className="maxu-mod-desc">{lv.description}</div>
                  </div>
                  <button
                    className="fw-hw-toggle"
                    type="button"
                    role="switch"
                    data-maxu-mod={lv.key}
                    aria-checked={isOn}
                    aria-label={`Toggle ${lv.label}`}
                    onClick={() => onToggleLever(lv.key)}
                  />
                </div>
              );
            })}
          </div>
        </div>
      </div>
    </details>
  );
}

export function MaximizeUsageControl({
  providers,
  telemetryUnknown: externalUnknownProp = false,
  defaultOpen = false,
  storageKey = MAX_USAGE_STORAGE_KEY,
  storage,
  initialState,
  spilloverRouteLabel,
  allowTelemetryUnknownToggle = true,
  onStateChange,
  children,
}: MaximizeUsageControlProps) {
  const [state, setState] = useState<MaximizeUsageState>(() =>
    loadMaximizeUsageState(storageKey, storage, initialState),
  );

  const providerUnknown = useMemo(
    () => deriveTelemetryUnknownFromProviders(providers),
    [providers],
  );
  const externalUnknown = Boolean(externalUnknownProp || providerUnknown);
  const unmeteredOnly = hasOnlyUnmeteredProviders(providers);

  const projection = useMemo(
    () => computeMaximizeUsageProjection(state, externalUnknown, unmeteredOnly),
    [state, externalUnknown, unmeteredOnly],
  );

  useEffect(() => {
    saveMaximizeUsageState(state, storageKey, storage);
  }, [state, storageKey, storage]);

  const updateState = (next: MaximizeUsageState) => {
    setState(next);
    saveMaximizeUsageState(next, storageKey, storage);
    onStateChange?.(next, computeMaximizeUsageProjection(next, externalUnknown, unmeteredOnly));
  };

  const handleToggleEnabled = () => {
    updateState({
      ...state,
      enabled: !state.enabled,
    });
  };

  const handleToggleLever = (key: MaximizeUsageLeverKey) => {
    const nextVal = !state.modules[key];
    updateState({
      ...state,
      enabled: nextVal ? true : state.enabled,
      modules: {
        ...state.modules,
        [key]: nextVal,
      },
    });
  };

  const handleToggleTelemetryUnknown = () => {
    if (externalUnknown) return;
    updateState({
      ...state,
      telemetryUnknown: !state.telemetryUnknown,
    });
  };

  return (
    <MaximizeUsageControlView
      state={state}
      projection={projection}
      providers={providers}
      defaultOpen={defaultOpen}
      spilloverRouteLabel={spilloverRouteLabel}
      allowTelemetryUnknownToggle={allowTelemetryUnknownToggle}
      externalTelemetryUnknown={externalUnknown}
      onToggleEnabled={handleToggleEnabled}
      onToggleLever={handleToggleLever}
      onToggleTelemetryUnknown={handleToggleTelemetryUnknown}
    >
      {children}
    </MaximizeUsageControlView>
  );
}
