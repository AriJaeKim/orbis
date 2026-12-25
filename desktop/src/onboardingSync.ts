import { useEffect, useState, type Dispatch, type SetStateAction } from "react";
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

export const MAX_TAILSCALE_HOSTS_LEN = 240;

export const PRO_HOOK_TO_SAFETY_ID: Readonly<Record<ProHookKey, string>> = {
  preToolSafety: "pre_tool_safety_guard",
  secretRedaction: "secret_pii_redaction_hook",
  quotaPacing: "quota_pacing_gate_hook",
  resourceMeter: "turn_tail_resource_meter_hook",
  autoCompact: "context_auto_compact_guard",
};

type EngineState = ReturnType<typeof engineSettings>;

let writeGeneration = 0;
let activeWrites = 0;

export interface OnboardingSyncDeps {
  readToggles?: typeof toggles;
  saveSafety?: (draft: ProSafetyConfig) => Promise<ProSafetyConfig | null>;
  storage?: StorageLike | null;
  setOnboarding?: Dispatch<SetStateAction<OnboardingState>>;
}

export function envelopeFromEngine(base: ProOperatorEnvelope, engine: EngineState): ProOperatorEnvelope {
  return {
    ...base,
    diskFreeGb: engine.disk_free_gb === null ? "auto" : clampInt(engine.disk_free_gb, 5, 500, 25),
    maxParallelRuns: engine.parallel_streams === null ? "auto" : clampInt(engine.parallel_streams, 1, 16, 2),
    openPrQueueCap: engine.limits.max_open_prs === null ? "unlimited" : clampInt(engine.limits.max_open_prs, 1, 50, 10),
    tailscaleEnabled: engine.tailscale_enabled,
    tailscaleHosts: engine.tailscale_hosts.slice(0, MAX_TAILSCALE_HOSTS_LEN),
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

function applyEngineToOnboarding(
  setOnboarding: Dispatch<SetStateAction<OnboardingState>>,
  engine: EngineState,
  storage?: StorageLike | null,
): void {
  setOnboarding((prev) => {
    const proEnvelope = envelopeFromEngine(prev.proEnvelope, engine);
    if (sameDaemonFields(prev.proEnvelope, proEnvelope)) return prev;
    const next = { ...prev, proEnvelope };
    saveOnboardingState(next, storage);
    return next;
  });
}

export async function hydrateEnvelopeFromDaemon(
  base: ProOperatorEnvelope,
  readToggles?: typeof toggles,
): Promise<ProOperatorEnvelope> {
  if (!readToggles && !isLiveTauri() && !isBrowserDaemonActive()) return base;
  const startGen = writeGeneration;
  const startedDuringWrite = activeWrites > 0;
  try {
    const state = await (readToggles ?? toggles)();
    if (startedDuringWrite || activeWrites > 0 || writeGeneration !== startGen) return base;
    return envelopeFromEngine(base, engineSettings(state));
  } catch {
    return base;
  }
}

export async function persistEnvelopeToDaemon(
  envelope: ProOperatorEnvelope,
  deps: OnboardingSyncDeps = {},
): Promise<{ togglesSynced: boolean; safetySynced: boolean; confirmedEnvelope: ProOperatorEnvelope | null }> {
  const hasInjectedDeps = Boolean(deps.readToggles || deps.saveSafety);
  if (!hasInjectedDeps && !isLiveTauri() && !isBrowserDaemonActive()) {
    return { togglesSynced: false, safetySynced: false, confirmedEnvelope: null };
  }
  const readToggles = deps.readToggles ?? toggles;
  const saveSafety = deps.saveSafety ?? authorizeSafetyChange;

  const myGen = ++writeGeneration;
  activeWrites += 1;

  let togglesSynced = false;
  let confirmedEnvelope: ProOperatorEnvelope | null = null;
  try {
    const state = await readToggles();
    const current = engineSettings(state);
    const { project_pools: _pools, host_guards: _guards, ...slotRefill } = current.slot_refill;
    const patched = await readToggles({
      engine_settings: {
        ...current,
        disk_free_gb: envelope.diskFreeGb === "auto" ? null : envelope.diskFreeGb,
        parallel_streams: envelope.maxParallelRuns === "auto" ? null : envelope.maxParallelRuns,
        tailscale_enabled: envelope.tailscaleEnabled,
        tailscale_hosts: envelope.tailscaleHosts.trim().slice(0, MAX_TAILSCALE_HOSTS_LEN),
        phone_https_bridge: envelope.tailscalePhoneBridge,
        slot_refill: slotRefill,
        limits: {
          ...current.limits,
          max_open_prs: envelope.openPrQueueCap === "unlimited" ? null : envelope.openPrQueueCap,
        },
      },
    });
    const confirmedEngine = engineSettings(patched);
    confirmedEnvelope = envelopeFromEngine(envelope, confirmedEngine);
    togglesSynced = true;
    if (myGen === writeGeneration && deps.setOnboarding) {
      applyEngineToOnboarding(deps.setOnboarding, confirmedEngine, deps.storage);
    }
  } catch {
    togglesSynced = false;
  } finally {
    activeWrites -= 1;
  }

  let safetySynced = false;
  try {
    const currentSafety = loadProSafetyConfig(deps.storage);
    const enabledById: Record<string, boolean> = { ...currentSafety.enabledById };
    for (const [hookKey, safetyId] of Object.entries(PRO_HOOK_TO_SAFETY_ID) as [ProHookKey, string][]) {
      enabledById[safetyId] = envelope.hooks[hookKey];
    }
    const confirmed = await saveSafety({
      masterDisableHooks: currentSafety.masterDisableHooks,
      enabledById,
    });
    if (confirmed) {
      saveProSafetyConfig(confirmed, deps.storage);
      safetySynced = true;
    }
  } catch {
    safetySynced = false;
  }

  return { togglesSynced, safetySynced, confirmedEnvelope };
}

export function useOnboardingDaemonSync(
  live: boolean,
  onboardingOpen: boolean | null,
  setOnboarding: Dispatch<SetStateAction<OnboardingState>>,
  readToggles: typeof toggles = toggles,
): void {
  const isOpen = onboardingOpen === true;
  const [sync, setSync] = useState({ live: false, open: false, seq: 0 });
  if (sync.live !== live || sync.open !== isOpen) {
    const becameLive = live && !sync.live;
    const opened = isOpen && !sync.open;
    const canFetch = becameLive || (opened && (live || isLiveTauri() || isBrowserDaemonActive()));
    setSync({ live, open: isOpen, seq: sync.seq + (canFetch ? 1 : 0) });
  }

  // eslint-disable-next-line no-restricted-syntax -- external sync: hydrate Pro envelope from daemon toggles.
  useEffect(() => {
    if (sync.seq === 0 || activeWrites > 0) return;
    let alive = true;
    const startGen = writeGeneration;
    void readToggles().then(
      (state) => {
        if (!alive || activeWrites > 0 || writeGeneration !== startGen) return;
        applyEngineToOnboarding(setOnboarding, engineSettings(state));
      },
      () => undefined,
    );
    return () => { alive = false; };
  }, [sync.seq, setOnboarding, readToggles]);
}
