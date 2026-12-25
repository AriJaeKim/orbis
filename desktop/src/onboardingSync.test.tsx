// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { OnboardingModal } from "./OnboardingModal";
import {
  PRO_HOOK_TO_SAFETY_ID,
  hydrateEnvelopeFromDaemon,
  persistEnvelopeToDaemon,
} from "./onboardingSync";
import { createDefaultProEnvelope, type ProOperatorEnvelope } from "./shellState";
import { loadProSafetyConfig } from "./components/operator-controls/proSafetyState";

afterEach(() => {
  cleanup();
  localStorage.clear();
});

const liveEngine = {
  disk_free_gb: 80,
  parallel_streams: 4,
  phone_https_bridge: true,
  tailscale_enabled: true,
  tailscale_hosts: "workstation.ts.net, ci.ts.net",
  slot_refill: {
    enabled: true,
    min_active_streams: 3,
    project_pools: [{ id: "keep-me" }],
    host_guards: [{ host: "pc-1" }],
  },
  limits: { max_open_prs: 15, max_concurrent_agents: 6, max_backlog_items: 40 },
};

describe("P1-6: Onboarding Pro envelope daemon hydration and persistence", () => {
  it("hydrates supported engine_settings fields from /v1/toggles while keeping local RAM/CPU/hooks", async () => {
    const base: ProOperatorEnvelope = {
      ...createDefaultProEnvelope(),
      ramGatePct: 88,
      cpuGatePct: 75,
      hooks: { ...createDefaultProEnvelope().hooks, autoCompact: false },
    };

    const hydrated = await hydrateEnvelopeFromDaemon(base, async () => ({ engine_settings: liveEngine }));
    expect(hydrated).toEqual({
      ...base,
      diskFreeGb: 80,
      maxParallelRuns: 4,
      openPrQueueCap: 15,
      tailscaleEnabled: true,
      tailscaleHosts: "workstation.ts.net, ci.ts.net",
      tailscalePhoneBridge: true,
    });
  });

  it("persists engine_settings to /v1/toggles (preserving sibling fields) and hooks to /v1/hooks/safety", async () => {
    const patches: Record<string, unknown>[] = [];
    const readToggles = vi.fn(async (payload?: Record<string, unknown>) => {
      if (payload) patches.push(payload);
      return { engine_settings: liveEngine };
    });
    const saveSafety = vi.fn(async (draft: { masterDisableHooks: boolean; enabledById: Record<string, boolean> }) => draft);

    const edited: ProOperatorEnvelope = {
      ...createDefaultProEnvelope(),
      diskFreeGb: "auto",
      maxParallelRuns: 3,
      openPrQueueCap: 20,
      tailscaleEnabled: true,
      tailscaleHosts: " desk.ts.net ",
      tailscalePhoneBridge: false,
      hooks: {
        preToolSafety: true,
        secretRedaction: false,
        quotaPacing: true,
        resourceMeter: false,
        autoCompact: true,
      },
    };

    const result = await persistEnvelopeToDaemon(edited, { readToggles, saveSafety });
    expect(result).toEqual({ togglesSynced: true, safetySynced: true });
    expect(patches).toHaveLength(1);
    expect(patches[0]).toEqual({
      engine_settings: {
        disk_free_gb: null,
        parallel_streams: 3,
        tailscale_enabled: true,
        tailscale_hosts: "desk.ts.net",
        phone_https_bridge: false,
        slot_refill: { enabled: true, min_active_streams: 3 },
        limits: { max_open_prs: 20, max_concurrent_agents: 6, max_backlog_items: 40 },
      },
    });
    expect(saveSafety).toHaveBeenCalledTimes(1);
    const safetyArg = saveSafety.mock.calls[0][0];
    expect(safetyArg.masterDisableHooks).toBe(false);
    expect(safetyArg.enabledById[PRO_HOOK_TO_SAFETY_ID.preToolSafety]).toBe(true);
    expect(safetyArg.enabledById[PRO_HOOK_TO_SAFETY_ID.secretRedaction]).toBe(false);
    expect(safetyArg.enabledById[PRO_HOOK_TO_SAFETY_ID.resourceMeter]).toBe(false);
    expect(safetyArg.enabledById.rule_block_prod_force_push).toBe(true);
    expect(loadProSafetyConfig().enabledById[PRO_HOOK_TO_SAFETY_ID.secretRedaction]).toBe(false);
  });

  it("updates untouched Step 2 fields when async daemon hydration arrives while OnboardingModal is open", () => {
    const initial = createDefaultProEnvelope();
    const hydrated: ProOperatorEnvelope = { ...initial, diskFreeGb: 100, tailscaleHosts: "hydrated.ts.net" };
    const onComplete = vi.fn();

    const { rerender } = render(
      <OnboardingModal
        open
        isReopen
        initialMode="pro"
        initialStep={2}
        initialEnvelope={initial}
        onComplete={onComplete}
        onSkip={vi.fn()}
      />,
    );
    expect((screen.getByLabelText("Tailnet Hosts / MagicDNS") as HTMLInputElement).value).toBe("");

    rerender(
      <OnboardingModal
        open
        isReopen
        initialMode="pro"
        initialStep={2}
        initialEnvelope={hydrated}
        onComplete={onComplete}
        onSkip={vi.fn()}
      />,
    );
    expect((screen.getByLabelText("Tailnet Hosts / MagicDNS") as HTMLInputElement).value).toBe("hydrated.ts.net");

    // Once the user edits a field, a later prop update does not overwrite their in-progress edit.
    fireEvent.change(screen.getByLabelText("Tailnet Hosts / MagicDNS"), { target: { value: "user-edited.ts.net" } });
    rerender(
      <OnboardingModal
        open
        isReopen
        initialMode="pro"
        initialStep={2}
        initialEnvelope={{ ...hydrated, tailscaleHosts: "stale-later.ts.net" }}
        onComplete={onComplete}
        onSkip={vi.fn()}
      />,
    );
    expect((screen.getByLabelText("Tailnet Hosts / MagicDNS") as HTMLInputElement).value).toBe("user-edited.ts.net");
  });
});
