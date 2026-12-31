import { useEffect, useRef, useState } from "react";
import { useOnReshow } from "../../KeepAlive";
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../../api";
import { browserDaemonFetchJson } from "../../browserDaemonTransport";
import { isObj } from "../../daemonValues";
import { V1_ROUTES } from "../../generated/v1-client";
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
export const MAX_USAGE_LEVERS: readonly MaximizeUsageLeverDef[] = [
  {
    key: "kickoff",
    index: 1,
    label: "5h Window Kickoff",
    description: "Start rolling 5h clock early for 3 windows/day",
  },
  {
    key: "glidePath",
    index: 2,
    label: "Weekly Glide Path",
    description: "Auto-escalate tier/effort when under pace, step down when ahead",
  },
  {
    key: "endBurn",
    index: 3,
    label: "End-of-Window Burn",
    description: "Drain queued tests/docs/audits before reset",
  },
  {
    key: "cacheBatch",
    index: 4,
    label: "Cache-Warmth Batching",
    description: "Group same-repo work inside 5-min prompt-cache TTL",
  },
  {
    key: "spillover",
    index: 5,
    label: "Cross-Provider Spillover",
    description: "Route overflow to secondary provider or local compute at 85% of 5h window",
  },
] as const;

const DEFAULT_MODULES: MaximizeUsageModules = {
  kickoff: true, glidePath: true, endBurn: true, cacheBatch: true, spillover: true,
};
const keys = Object.keys(DEFAULT_MODULES) as (keyof MaximizeUsageModules)[];

type Usage = Omit<MaximizeUsageState, "telemetryUnknown">;

async function toggles(update?: Usage, expected?: Usage): Promise<Usage | undefined> {
  const payload = update && { maximize_usage: update, expected_maximize_usage: expected ?? null };
  const reply: unknown = isLiveTauri()
    ? await (payload ? invoke("daemon_patch_toggles", { payload }) : invoke("daemon_get_toggles"))
    : await browserDaemonFetchJson({
      method: payload ? "PATCH" : "GET",
      path: payload ? V1_ROUTES.patchToggles : V1_ROUTES.getToggles,
      body: payload,
    });
  if (!isObj(reply) || !isObj(reply.toggles) || reply.ok === false) throw Error();
  const saved = reply.toggles.maximize_usage;
  if (saved === undefined && !update) return undefined;
  if (!isObj(saved) || typeof saved.enabled !== "boolean") throw Error();
  const modules = saved.modules;
  if (!isObj(modules) || keys.some(key => typeof modules[key] !== "boolean")) throw Error();
  return { ...saved, enabled: saved.enabled, modules: modules as MaximizeUsageModules };
}

async function requestUsage(change?: { previous: Usage; next: Usage }): Promise<MaximizeUsageState | undefined> {
  // The daemon replaces this whole object. Retain fields such as cache_quote.
  const current = await toggles();
  if (!change) return current && { ...current, telemetryUnknown: false };
  const { previous, next } = change;
  const latest = current ?? { enabled: false, modules: DEFAULT_MODULES };
  if (previous.enabled !== latest.enabled || keys.some(key => previous.modules[key] !== latest.modules[key])) {
    throw Error("Usage changed elsewhere. Reload before editing.");
  }
  const saved = await toggles({
    ...current, enabled: next.enabled, modules: { ...current?.modules, ...next.modules },
  }, current);
  if (!saved || saved.enabled !== next.enabled ||
      keys.some(key => saved.modules[key] !== next.modules[key])) {
    throw Error("Daemon did not confirm Maximize Usage");
  }
  return { ...saved, telemetryUnknown: false };
}

export function createDefaultMaximizeUsageState(
  overrides?: Partial<MaximizeUsageState>,
): MaximizeUsageState {
  return {
    enabled: overrides?.enabled ?? true,
    telemetryUnknown: overrides?.telemetryUnknown ?? false,
    modules: {
      ...DEFAULT_MODULES,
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
  const activeCount = MAX_USAGE_LEVERS.filter(lv => state.modules[lv.key]).length;
  const holdReason = telemetryUnknown ? "telemetry_unknown" : unmeteredOnly ? "unmetered_only" : null;
  return {
    mode: holdReason ? "HOLD" : state.enabled && activeCount ? "ON" : "OFF",
    holdReason, telemetryUnknown, enabled: state.enabled, activeCount, total: MAX_USAGE_LEVERS.length,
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
          : "Maximize Usage: HOLD · Local readings UNKNOWN (≠ 0%)",
    };
  }

  if (projection.mode === "OFF") {
    return {
      badgeText: "Maximize Usage: OFF",
      badgeTone: "neutral",
      pillClass: "maxu-live-pill is-off",
      ledTone: "idle",
      liveText: "Maximize Usage: OFF · Standard pacing",
    };
  }

  const warmAndSpill = state.modules.cacheBatch && state.modules.spillover;
  const detail = warmAndSpill
    ? `Warm-cache batching + spillover (${spilloverRouteLabel})`
    : `${projection.activeCount}/${projection.total} levers selected`;

  return {
    badgeText: "Maximize Usage: ON",
    badgeTone: "accent",
    pillClass: "maxu-live-pill is-partial",
    ledTone: "accent",
    liveText: `Maximize Usage: ON · ${detail}`,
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
      ? projection.holdReason === "unmetered_only" ? "No pacing window" :
        parts.length ? "Unknown ≠ 0%" : "UNKNOWN (≠ 0%)"
      : "";
  if (tail) parts.push(tail);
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
  disabled?: boolean;
  scope?: string;
  onRetry?: () => void;
  onToggleEnabled: () => void;
  onToggleLever: (key: MaximizeUsageLeverKey) => void;
  children?: MaximizeUsageControlProps["children"];
}

/** Hook-free presentation component for direct rendering and deterministic unit testing. */
export function MaximizeUsageControlView({
  state,
  projection,
  providers,
  defaultOpen = false,
  spilloverRouteLabel = "Primary → Secondary / Local Compute",
  disabled = false,
  scope,
  onRetry,
  onToggleEnabled,
  onToggleLever,
  children,
}: MaximizeUsageControlViewProps) {
  const liveCopy = getMaximizeUsageLiveCopy(state, projection, spilloverRouteLabel);
  const status = disabled && scope ? scope : liveCopy.liveText;
  const quotaPillText = formatProviderQuotaSummary(providers, projection);

  const unmeteredHold = projection.holdReason === "unmetered_only";
  const masterTagTone = liveCopy.badgeTone;
  const masterTagText = projection.mode === "HOLD"
    ? unmeteredHold ? "HOLD · No Metered Provider" : "HOLD · Quota Readings Unavailable"
    : projection.mode;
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
            {status}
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
                {!disabled && scope} {projection.activeCount} of {projection.total} levers selected.
              </p>
              {onRetry && <button type="button" className="btn" onClick={onRetry}>Retry daemon</button>}
            </div>
            <button
              className="fw-hw-toggle"
              type="button"
              role="switch"
              data-maxu-master="true"
              aria-checked={state.enabled}
              aria-label="Toggle Maximize Usage Mode"
              disabled={disabled}
              onClick={onToggleEnabled}
            />
          </div>

          <div className={liveCopy.pillClass} role="status" aria-live="polite" data-testid="maxu-live-pill">
            <span className={ledClass(liveCopy.ledTone)} aria-hidden="true" />
            <span>{status}</span>
          </div>

          <div
            className={`maxu-modules${state.enabled ? "" : " is-muted"}`}
            role="group"
            aria-label="Maximize Usage modular levers"
          >
            {MAX_USAGE_LEVERS.map((lv) => {
              const isOn = Boolean(state.modules[lv.key]);
              return (
                <div className="maxu-mod-row" key={lv.key}>
                  <div className="maxu-mod-copy">
                    <div className="maxu-mod-head">
                      <span className="maxu-mod-name">
                        {lv.index}. {lv.label}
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
                    disabled={disabled}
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
  demo = false,
  connected = true,
  onStateChange,
  children,
}: MaximizeUsageControlProps) {
  const [state, setState] = useState<MaximizeUsageState>(() => ({
    ...(demo
      ? loadMaximizeUsageState(storageKey, storage, initialState)
      : createDefaultMaximizeUsageState({ enabled: false })),
    // Ignore the retired simulated telemetry flag in old device preferences.
    telemetryUnknown: false,
  }));
  const [phase, setPhase] = useState<"loading" | "ready" | "saving" | "error">("loading");
  const [attempt, setAttempt] = useState(0);
  const pending = useRef<ReturnType<typeof requestUsage> | null>(null);
  const generation = useRef(0);
  useOnReshow(() => setAttempt(n => n + 1));
  // eslint-disable-next-line no-restricted-syntax -- Revalidate after a reconnect, reshow or explicit retry.
  useEffect(() => {
    const id = ++generation.current;
    if (demo || !connected) return;
    setPhase("loading");
    // A reshow during a save waits for that write before refreshing.
    const read = pending.current ? pending.current.catch(() => undefined).then(() => requestUsage()) : requestUsage();
    void read.then(saved => {
      if (generation.current !== id) return;
      // An absent setting means the daemon hasn't enabled this feature yet.
      setState(saved ?? createDefaultMaximizeUsageState({ enabled: false }));
      setPhase("ready");
    }).catch(() => { if (generation.current === id) setPhase("error"); });
    return () => { generation.current++; };
  }, [attempt, demo, connected]);

  const externalUnknown = Boolean(externalUnknownProp || deriveTelemetryUnknownFromProviders(providers));
  const unmeteredOnly = hasOnlyUnmeteredProviders(providers);
  const projection = computeMaximizeUsageProjection(state, externalUnknown || (!demo && (!connected || phase !== "ready")), unmeteredOnly);
  const scope = demo ? "Demo · saved on this device only." :
    !connected ? "Disconnected. Changes disabled." :
    phase === "loading" ? "Reading local daemon…" :
    phase === "saving" ? "Saving to local daemon…" :
    phase === "error" ? "Daemon setting unconfirmed. Changes disabled." :
    "Changes apply to the connected daemon and Web.";

  const updateState = async (next: MaximizeUsageState) => {
    if (!demo && (!connected || phase !== "ready")) return;
    if (demo) {
      saveMaximizeUsageState(next, storageKey, storage);
    } else {
      if (pending.current) return;
      setPhase("saving");
      const id = generation.current;
      try {
        pending.current = requestUsage({ previous: state, next });
        const saved = await pending.current;
        if (generation.current !== id) return;
        if (!saved) throw Error();
        next = saved;
        setPhase("ready");
      } catch {
        if (generation.current === id) setPhase("error");
        return;
      } finally {
        pending.current = null;
      }
    }
    setState(next);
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

  return (
    <MaximizeUsageControlView
      state={state}
      projection={projection}
      providers={providers}
      defaultOpen={defaultOpen}
      spilloverRouteLabel={spilloverRouteLabel}
      disabled={!demo && (!connected || phase !== "ready")}
      scope={scope}
      onRetry={!demo && connected && phase === "error" ? () => setAttempt(n => n + 1) : undefined}
      onToggleEnabled={handleToggleEnabled}
      onToggleLever={handleToggleLever}
    >
      {children}
    </MaximizeUsageControlView>
  );
}
