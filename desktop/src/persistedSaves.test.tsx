// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({ isTauri: tauriMocks.isTauri, invoke: tauriMocks.invoke }));

import { useState } from "react";
import { AddProviderModal, type SavedProviderPayload } from "./components/add-provider";
import { NewProjectModal, type CreatedProjectPayload } from "./components/project-create";
import { loadProSafetyConfig, saveProSafetyConfig } from "./components/operator-controls/proSafetyState";
import { OnboardingModal } from "./OnboardingModal";
import {
  MAX_TAILSCALE_HOSTS_LEN,
  PRO_HOOK_TO_SAFETY_ID,
  hydrateEnvelopeFromDaemon,
  persistEnvelopeToDaemon,
  useOnboardingDaemonSync,
} from "./onboardingSync";
import {
  createDefaultOnboardingState,
  createDefaultProEnvelope,
  loadOnboardingState,
  type OnboardingState,
  type ProOperatorEnvelope,
} from "./shellState";
import { usePersistedDaemonLists } from "./usePersistedDaemonLists";

const project: CreatedProjectPayload = { id: "proj-1", name: "Launch", goal: "", priority: "p2", orchestrator: "auto" };
const provider: SavedProviderPayload = {
  providerId: "my-lm", name: "My LM", category: "custom", hosts: ["https://lm.example.test/v1"], apiKeyEnvRef: "MY_LM_KEY",
  hasMaskedApiKey: false, defaultModel: "m-1", maxConcurrentSlots: 4, healthEndpoint: null, capabilityReport: null,
};
const describeProject = (p: CreatedProjectPayload) => `Created project "${p.name}".`;

beforeEach(() => {
  tauriMocks.isTauri.mockReturnValue(true);
  tauriMocks.invoke.mockReset();
});
afterEach(() => {
  cleanup();
  localStorage.clear();
});

describe("dialogs wait for the daemon before closing", () => {
  it("keeps New Project open and shows the real error when the save is rejected", async () => {
    const onClose = vi.fn();
    const onCreate = vi.fn(() => Promise.resolve<string | null>("Project was not saved: A project with that id already exists."));
    render(<NewProjectModal open mode="new" onClose={onClose} onCreate={onCreate} />);
    fireEvent.change(screen.getByLabelText(/Project Name/i), { target: { value: "Launch" } });
    fireEvent.click(screen.getByTestId("create-project-submit"));
    expect((await screen.findByRole("alert")).textContent).toContain("A project with that id already exists.");
    expect(onClose).not.toHaveBeenCalled();
    expect((screen.getByTestId("create-project-submit") as HTMLButtonElement).disabled).toBe(false);
  });

  it("closes New Project once the daemon confirms, and still closes at once for a synchronous handler", async () => {
    const onClose = vi.fn();
    const { rerender } = render(<NewProjectModal open mode="new" onClose={onClose} onCreate={() => Promise.resolve(null)} />);
    fireEvent.change(screen.getByLabelText(/Project Name/i), { target: { value: "Launch" } });
    fireEvent.click(screen.getByTestId("create-project-submit"));
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));

    onClose.mockClear();
    rerender(<NewProjectModal open mode="new" onClose={onClose} onCreate={() => undefined} />);
    fireEvent.change(screen.getByLabelText(/Project Name/i), { target: { value: "Again" } });
    fireEvent.click(screen.getByTestId("create-project-submit"));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("keeps Add Provider open and shows the daemon rejection", async () => {
    const onClose = vi.fn();
    const onSave = vi.fn(() => Promise.resolve<string | null>("Provider was not saved: raw secrets are not accepted. (raw_secret_forbidden)"));
    render(<AddProviderModal open onClose={onClose} onSave={onSave} />);
    fireEvent.change(screen.getByLabelText("Provider Name"), { target: { value: "My LM" } });
    fireEvent.click(screen.getByRole("button", { name: "Save Provider" }));
    expect((await screen.findByTestId("add-provider-save-error")).textContent).toContain("raw_secret_forbidden");
    expect(onSave).toHaveBeenCalledTimes(1);
    expect(onClose).not.toHaveBeenCalled();
  });
});

describe("usePersistedDaemonLists", () => {
  it.each(["success", "error"])("preserves confirmed saves and notices across late rehydration (%s)", async (status) => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    tauriMocks.invoke.mockImplementation(async (command: string) => {
      if (command === "daemon_save_project") return { project: { ...project, priority: 2 } };
      if (command === "daemon_save_custom_provider") {
        return { provider: { id: provider.providerId, display_name: provider.name, base_url: provider.hosts[0] } };
      }
      await gate;
      if (status === "error") throw { code: "unreachable", message: "stale error" };
      if (command === "daemon_list_projects") return {
        projects: [{ id: project.id, name: "Old" }, { id: "another", name: "Other" }],
      };
      return { providers: [{ id: "another", display_name: "Other", base_url: "https://other.example.test" }] };
    });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    const loading = result.current.rehydrate();
    await act(async () => {
      expect(await result.current.createProject(project)).toBeNull();
      expect(await result.current.saveProvider(provider)).toBeNull();
    });
    await act(async () => { release(); await loading; });
    const others = status === "success" ? ["Other"] : [];
    expect(result.current.createdProjects.map((p) => p.name)).toEqual([project.name, ...others]);
    expect(result.current.savedProviders.map((p) => p.name)).toEqual([...others, provider.name]);
    expect(result.current.projectNotice).toBe(describeProject(project));
    expect(result.current.savedProviderNotice).toContain('Saved provider "My LM"');
  });

  it("lets a newer reload replace the list and ignores an older reload's errors", async () => {
    let reject!: (reason: Error) => void;
    const stale = new Promise<never>((_, fail) => { reject = fail; });
    tauriMocks.invoke.mockReturnValueOnce(stale).mockReturnValueOnce(stale)
      .mockResolvedValueOnce({ projects: [project] }).mockResolvedValueOnce({ providers: [] });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    const first = result.current.rehydrate();
    await act(async () => { await result.current.rehydrate(); });
    await act(async () => { reject(new Error("stale")); await first; });
    expect(result.current.createdProjects.map((p) => p.id)).toEqual([project.id]);
    expect(result.current.projectNotice).toBeNull();
    expect(result.current.savedProviderNotice).toBeNull();
  });

  it("adds a project to the list only after the daemon saved it", async () => {
    tauriMocks.invoke.mockResolvedValueOnce({ project: { id: "proj-1", name: "Launch", priority: 2 } });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    let outcome: string | null | undefined;
    await act(async () => { outcome = await result.current.createProject(project); });
    expect(outcome).toBeNull();
    expect(result.current.createdProjects.map((p) => p.id)).toEqual(["proj-1"]);
    expect(result.current.projectNotice).toBe('Created project "Launch".');
  });

  it("reports a rejected project save and leaves the list and notice untouched", async () => {
    tauriMocks.invoke.mockRejectedValueOnce({ code: "daemon_rejected", daemon_code: "workspace_denied", message: "That workspace is not allowed." });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    let outcome: string | null | undefined;
    await act(async () => { outcome = await result.current.createProject(project); });
    expect(outcome).toBe("Project was not saved: That workspace is not allowed. (workspace_denied)");
    expect(result.current.createdProjects).toEqual([]);
    expect(result.current.projectNotice).toBeNull();
  });

  it("reports a rejected provider save without recording a saved provider", async () => {
    tauriMocks.invoke.mockRejectedValueOnce({ code: "daemon_rejected", daemon_code: "custom_provider_limit_reached", message: "Too many custom providers." });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    let outcome: string | null | undefined;
    await act(async () => { outcome = await result.current.saveProvider(provider); });
    expect(outcome).toBe("Provider was not saved: Too many custom providers. (custom_provider_limit_reached)");
    expect(result.current.savedProviders).toEqual([]);
    expect(result.current.savedProviderNotice).toBeNull();
  });

  it("rehydrates both lists from the daemon (a restart)", async () => {
    tauriMocks.invoke.mockImplementation((command: string) => {
      if (command === "daemon_list_projects") return Promise.resolve({ projects: [{ id: "proj-9", name: "Kept", priority: 4 }], roots: [] });
      if (command === "daemon_list_custom_providers") {
        return Promise.resolve({ providers: [{ id: "my-lm", display_name: "My LM", base_url: "https://lm.example.test/v1" }] });
      }
      return Promise.reject(new Error(`unexpected ${command}`));
    });
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    await act(async () => { await result.current.rehydrate(); });
    expect(result.current.createdProjects).toEqual([{ id: "proj-9", name: "Kept", goal: "", priority: "p4", orchestrator: "auto" }]);
    expect(result.current.savedProviders.map((p) => p.providerId)).toEqual(["my-lm"]);
  });

  it("shows a real load failure but stays quiet when there is no daemon at all", async () => {
    tauriMocks.invoke.mockRejectedValue({ code: "unreachable", message: "The Fleet Watch daemon did not answer." });
    const failing = renderHook(() => usePersistedDaemonLists(describeProject));
    await act(async () => { await failing.result.current.rehydrate(); });
    expect(failing.result.current.projectNotice).toBe("Could not load saved projects: The Fleet Watch daemon did not answer.");
    expect(failing.result.current.savedProviderNotice).toContain("Could not load saved providers");

    tauriMocks.isTauri.mockReturnValue(false);
    tauriMocks.invoke.mockClear();
    const offline = renderHook(() => usePersistedDaemonLists(describeProject));
    await act(async () => { await offline.result.current.rehydrate(); });
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
    expect(offline.result.current.projectNotice).toBeNull();
  });

  it("keeps the offline demo session-local and labels it as not saved", () => {
    tauriMocks.isTauri.mockReturnValue(false);
    const { result } = renderHook(() => usePersistedDaemonLists(describeProject));
    let outcome: unknown;
    act(() => { outcome = result.current.createProject(project); });
    expect(outcome).toBeUndefined();
    expect(result.current.createdProjects).toHaveLength(1);
    expect(result.current.projectNotice).toContain("Demo only — not saved to the daemon.");
    act(() => { void result.current.saveProvider(provider); });
    expect(result.current.savedProviderNotice).toContain("demo only, not saved to the daemon");
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });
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
  it("hydrates supported engine_settings fields from daemon toggles while keeping local RAM/CPU/hooks", async () => {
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

  it("persists engine_settings to daemon toggles (preserving sibling fields) and hooks to daemon safety hooks", async () => {
    const patches: Record<string, unknown>[] = [];
    const readToggles = vi.fn(async (payload?: Record<string, unknown>) => {
      if (payload) {
        patches.push(payload);
        return payload;
      }
      return { engine_settings: liveEngine };
    });
    const saveSafety = vi.fn(async (draft: { masterDisableHooks: boolean; enabledById: Record<string, boolean> }) => draft);

    // Pre-set masterDisableHooks: true and ensure persistEnvelopeToDaemon preserves it.
    const existingSafety = loadProSafetyConfig();
    saveProSafetyConfig({ ...existingSafety, masterDisableHooks: true });

    const longHosts = ` ${"h".repeat(300)} `;
    const edited: ProOperatorEnvelope = {
      ...createDefaultProEnvelope(),
      diskFreeGb: "auto",
      maxParallelRuns: 3,
      openPrQueueCap: 20,
      tailscaleEnabled: true,
      tailscaleHosts: longHosts,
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
    expect(result.togglesSynced).toBe(true);
    expect(result.safetySynced).toBe(true);
    expect(patches).toHaveLength(1);
    expect(patches[0]).toEqual({
      engine_settings: {
        disk_free_gb: null,
        parallel_streams: 3,
        tailscale_enabled: true,
        tailscale_hosts: "h".repeat(MAX_TAILSCALE_HOSTS_LEN),
        phone_https_bridge: false,
        slot_refill: { enabled: true, min_active_streams: 3 },
        limits: { max_open_prs: 20, max_concurrent_agents: 6, max_backlog_items: 40 },
      },
    });
    expect(saveSafety).toHaveBeenCalledTimes(1);
    const safetyArg = saveSafety.mock.calls[0][0];
    expect(safetyArg.masterDisableHooks).toBe(true);
    expect(safetyArg.enabledById[PRO_HOOK_TO_SAFETY_ID.preToolSafety]).toBe(true);
    expect(safetyArg.enabledById[PRO_HOOK_TO_SAFETY_ID.secretRedaction]).toBe(false);
    expect(safetyArg.enabledById[PRO_HOOK_TO_SAFETY_ID.resourceMeter]).toBe(false);
    expect(safetyArg.enabledById.rule_block_prod_force_push).toBe(true);
    expect(loadProSafetyConfig().masterDisableHooks).toBe(true);
    expect(loadProSafetyConfig().enabledById[PRO_HOOK_TO_SAFETY_ID.secretRedaction]).toBe(false);
  });

  it("does not re-hydrate when onboardingOpen closes while live, discards stale pre-write GET, and commits PATCH reply", async () => {
    let resolveInitialGet!: (value: Record<string, unknown>) => void;
    const syncReadToggles = vi.fn(
      () => new Promise<Record<string, unknown>>((resolve) => { resolveInitialGet = resolve; }),
    );
    const persistReadToggles = vi.fn(async (payload?: Record<string, unknown>) => {
      if (payload) {
        return {
          engine_settings: {
            ...liveEngine,
            disk_free_gb: 120,
            tailscale_hosts: "confirmed.ts.net",
          },
        };
      }
      return { engine_settings: liveEngine };
    });
    const saveSafety = vi.fn(async (draft: { masterDisableHooks: boolean; enabledById: Record<string, boolean> }) => draft);

    const { result, rerender } = renderHook(
      ({ live, open }: { live: boolean; open: boolean | null }) => {
        const [onboarding, setOnboarding] = useState<OnboardingState>(() => createDefaultOnboardingState());
        useOnboardingDaemonSync(live, open, setOnboarding, syncReadToggles);
        return { onboarding, setOnboarding };
      },
      { initialProps: { live: true, open: true as boolean | null } },
    );

    // Initial open while live starts exactly one hydration GET.
    expect(syncReadToggles).toHaveBeenCalledTimes(1);

    const edited: ProOperatorEnvelope = {
      ...createDefaultProEnvelope(),
      diskFreeGb: 120,
      tailscaleHosts: "  confirmed.ts.net  ",
    };

    // Closing the modal (true -> false) while live and starting persistEnvelopeToDaemon must NOT start another GET.
    let persistPromise!: ReturnType<typeof persistEnvelopeToDaemon>;
    await act(async () => {
      result.current.setOnboarding({ completed: true, skipped: false, mode: "pro", proEnvelope: edited });
      persistPromise = persistEnvelopeToDaemon(edited, {
        readToggles: persistReadToggles,
        saveSafety,
        setOnboarding: result.current.setOnboarding,
      });
      rerender({ live: true, open: false });
    });
    expect(syncReadToggles).toHaveBeenCalledTimes(1);

    // Late resolution of the pre-write hydration GET with stale daemon data must be discarded.
    await act(async () => {
      resolveInitialGet({ engine_settings: { ...liveEngine, disk_free_gb: 10, tailscale_hosts: "stale.ts.net" } });
      await persistPromise;
    });

    expect(result.current.onboarding.proEnvelope.diskFreeGb).toBe(120);
    expect(result.current.onboarding.proEnvelope.tailscaleHosts).toBe("confirmed.ts.net");
    expect(loadOnboardingState().proEnvelope.tailscaleHosts).toBe("confirmed.ts.net");
    expect(loadOnboardingState().proEnvelope.diskFreeGb).toBe(120);
  });

  it("updates untouched Step 2 fields when async daemon hydration arrives while OnboardingModal is open and bounds tailscaleHosts", () => {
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
    const hostsInput = screen.getByLabelText("Tailnet Hosts / MagicDNS") as HTMLInputElement;
    expect(hostsInput.value).toBe("");
    expect(hostsInput.maxLength).toBe(MAX_TAILSCALE_HOSTS_LEN);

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
