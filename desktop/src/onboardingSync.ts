import { useEffect, type Dispatch, type SetStateAction } from "react";
import { isLiveTauri } from "./api";
import { isBrowserDaemonActive } from "./browserDaemonTransport";
import {
  loadProSafetyConfig,
  saveProSafetyConfig,
  type ProSafetyConfig,
} from "./components/operator-controls/proSafetyState";
import { engineSettings, toggles } from "./panelWorkbench/panelFeeds";
import { authorizeSafetyChange } from "./panelWiringActions";
import {
  clampInt,
  saveOnboardingState,
  type OnboardingState,
  type ProHookKey,
  type ProOperatorEnvelope,
  type StorageLike,
} from "./shellState";

export const PRO_HOOK_TO_SAFETY_ID: Readonly<Record<ProHookKey, string>> = {
  preToolSafety: "pre_tool_safety_guard",
  secretRedaction: "secret_pii_redaction_hook",
  quotaPacing: "quota_pacing_gate_hook",
  resourceMeter: "turn_tail_resource_meter_hook",
  autoCompact: "context_auto_compact_guard",
};

type EngineState = ReturnType<typeof engineSettings>;

export interface OnboardingSyncDeps {
  readToggles?: typeof toggles;
  saveSafety?: (draft: ProSafetyConfig) => Promise<ProSafetyConfig | null>;
  storage?: StorageLike | null;
}

export function envelopeFromEngine(base: ProOperatorEnvelope, engine: EngineState): ProOperatorEnvelope {
  return {
    ...base,
    diskFreeGb: engine.disk_free_gb === null ? "auto" : clampInt(engine.disk_free_gb, 5, 500, 25),
    maxParallelRuns: engine.parallel_streams === null ? "auto" : clampInt(engine.parallel_streams, 1, 16, 2),
    openPrQueueCap: engine.limits.max_open_prs === null ? "unlimited" : clampInt(engine.limits.max_open_prs, 1, 50, 10),
    tailscaleEnabled: engine.tailscale_enabled,
    tailscaleHosts: engine.tailscale_hosts.slice(0, 500),
    tailscalePhoneBridge: engine.phone_https_bridge,
  };
}

function sameDaemonFields(a: ProOperatorEnvelope, b: ProOperatorEnvelope): boolean {
  return (
    a.diskFreeGb === b.diskFreeGb
    && a.maxParallelRuns === b.maxParallelRuns
    && a.openPrQueueCap === b.openPrQueueCap
    && a.tailscaleEnabled === b.tailscaleEnabled
    && a.tailscaleHosts === b.tailscaleHosts
    && a.tailscalePhoneBridge === b.tailscalePhoneBridge
  );
}

export async function hydrateEnvelopeFromDaemon(
  base: ProOperatorEnvelope,
  readToggles?: typeof toggles,
): Promise<ProOperatorEnvelope> {
  if (!readToggles && !isLiveTauri() && !isBrowserDaemonActive()) return base;
  try {
    const state = await (readToggles ?? toggles)();
    return envelopeFromEngine(base, engineSettings(state));
  } catch {
    return base;
  }
}

export async function persistEnvelopeToDaemon(
  envelope: ProOperatorEnvelope,
  deps: OnboardingSyncDeps = {},
): Promise<{ togglesSynced: boolean; safetySynced: boolean }> {
  const hasInjectedDeps = Boolean(deps.readToggles || deps.saveSafety);
  if (!hasInjectedDeps && !isLiveTauri() && !isBrowserDaemonActive()) {
    return { togglesSynced: false, safetySynced: false };
  }
  const readToggles = deps.readToggles ?? toggles;
  const saveSafety = deps.saveSafety ?? authorizeSafetyChange;

  let togglesSynced = false;
  try {
    const state = await readToggles();
    const current = engineSettings(state);
    const { project_pools: _pools, host_guards: _guards, ...slotRefill } = current.slot_refill;
    await readToggles({
      engine_settings: {
        ...current,
        disk_free_gb: envelope.diskFreeGb === "auto" ? null : envelope.diskFreeGb,
        parallel_streams: envelope.maxParallelRuns === "auto" ? null : envelope.maxParallelRuns,
        tailscale_enabled: envelope.tailscaleEnabled,
        tailscale_hosts: envelope.tailscaleHosts.trim(),
        phone_https_bridge: envelope.tailscalePhoneBridge,
        slot_refill: slotRefill,
        limits: {
          ...current.limits,
          max_open_prs: envelope.openPrQueueCap === "unlimited" ? null : envelope.openPrQueueCap,
        },
      },
    });
    togglesSynced = true;
  } catch {
    togglesSynced = false;
  }

  let safetySynced = false;
  try {
    const currentSafety = loadProSafetyConfig(deps.storage);
    const enabledById: Record<string, boolean> = { ...currentSafety.enabledById };
    for (const [hookKey, safetyId] of Object.entries(PRO_HOOK_TO_SAFETY_ID) as [ProHookKey, string][]) {
      enabledById[safetyId] = envelope.hooks[hookKey];
    }
    const confirmed = await saveSafety({ masterDisableHooks: false, enabledById });
    if (confirmed) {
      saveProSafetyConfig(confirmed, deps.storage);
      safetySynced = true;
    }
  } catch {
    safetySynced = false;
  }

  return { togglesSynced, safetySynced };
}

export function useOnboardingDaemonSync(
  live: boolean,
  onboardingOpen: boolean | null,
  setOnboarding: Dispatch<SetStateAction<OnboardingState>>,
): void {
  // eslint-disable-next-line no-restricted-syntax -- external sync: hydrate Pro envelope from daemon /v1/toggles.
  useEffect(() => {
    if (!live && !(onboardingOpen && (isLiveTauri() || isBrowserDaemonActive()))) return;
    let alive = true;
    void toggles().then(
      (state) => {
        if (!alive) return;
        const engine = engineSettings(state);
        setOnboarding((prev) => {
          const proEnvelope = envelopeFromEngine(prev.proEnvelope, engine);
          if (sameDaemonFields(prev.proEnvelope, proEnvelope)) return prev;
          const next = { ...prev, proEnvelope };
          saveOnboardingState(next);
          return next;
        });
      },
      () => undefined,
    );
    return () => { alive = false; };
  }, [live, onboardingOpen, setOnboarding]);
}
