// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { loadHardware, loadRefill, loadRouting, mapRagPolicy } from "./panelFeeds";
import {
  ProviderPacingAndInstallPanel,
} from "../components/provider-pacing/ProviderPacingAndInstallPanel";
import { loadPacing } from "./pacingFeed";
import { api } from "../api";
import { App } from "../App";
import type { DataSourceKind } from "../daemonApi";
import { ONBOARDING_STORAGE_KEY } from "../shellState";
import { PanelWorkbench, workbenchConnectionText } from "./PanelWorkbench";
import { ProRoutingPanel } from "../components/pro-routing/ProRoutingPanel";
import { WORKBENCH_CONSOLIDATED, WORKBENCH_GROUPS, WORKBENCH_PANELS } from "./panelRegistry";

const fsMod = "node:fs";
const fs = await import(/* @vite-ignore */ fsMod);

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

/// Gap #5 in the feature audit: the 24 Panel components that had no path from desktop/src/main.tsx.
const AUDIT_UNMOUNTED = [
  "QueueBookmarksPanel", "AgentBrainPanel", "ApprovalInboxPanel", "TeamCloudCollaborationPanel", "XrealGlassesHudPanel",
  "ByokByoSubPanel", "CommercialOpsPanel", "ConnectorsPanel", "LiveChatComposerPanel", "ContextWindowPanel",
  "HardwareResourceGatesPanel", "ProSafetyHooksPanel", "OrbitConstellationPanel", "PreToolSettingsPanel", "ProPowerPanel",
  "ProRoutingPanel", "ProjectVisualizerPanel", "ProviderConnectPanel", "ProviderPacingAndInstallPanel", "RagDirectoryPanel",
  "RagVisualizerPanel", "RefillHookPanel", "RuleBuilderPanel", "VisualizerPanel",
] as const;

beforeEach(() => {
  localStorage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify({ completed: true }));
});

afterEach(() => {
  cleanup();
  localStorage.clear();
});

async function readyStage(): Promise<HTMLElement> {
  const stage = await screen.findByTestId("workbench-stage");
  await waitFor(() => {
    expect(within(stage).queryByText(/^Loading /)).toBeNull();
    expect(within(stage).queryByTestId("workbench-panel-error")).toBeNull();
    expect(stage.querySelectorAll("*").length).toBeGreaterThan(3);
  }, { timeout: 5000 });
  return stage;
}

describe("registry coverage of audit Gap #5", () => {
  it("accounts for every one of the 24 unmounted panels, either as an entry or as a documented consolidation", () => {
    const registrySource = fs.readFileSync("src/panelWorkbench/panelRegistry.tsx", "utf8") as string;
    const consolidated = new Set(WORKBENCH_CONSOLIDATED.map((c) => c.component));
    for (const name of AUDIT_UNMOUNTED) {
      const mounted = registrySource.includes(`<${name} `) || registrySource.includes(`<${name}\n`);
      expect(mounted || consolidated.has(name), name).toBe(true);
    }
    const additions = WORKBENCH_PANELS.filter(p =>
      ["turn-events", "account-watch", "context-lifecycle", "thread-mailbox", "resource-telemetry"].includes(p.id));
    expect(additions).toHaveLength(5);
    expect(WORKBENCH_PANELS.length - additions.length + WORKBENCH_CONSOLIDATED.length).toBe(AUDIT_UNMOUNTED.length);
    for (const c of WORKBENCH_CONSOLIDATED) {
      expect(WORKBENCH_PANELS.some((p) => p.id === c.reachableVia), c.component).toBe(true);
      expect(c.reason.length).toBeGreaterThan(10);
    }
  });

  it("has unique ids and puts every entry in a known group", () => {
    const ids = WORKBENCH_PANELS.map((p) => p.id);
    expect(new Set(ids).size).toBe(ids.length);
    const groups = new Set(WORKBENCH_GROUPS.map((g) => g.id));
    for (const panel of WORKBENCH_PANELS) expect(groups.has(panel.group), panel.id).toBe(true);
  });
});

describe("reachability from the Desktop shell", () => {
  it("opens System and navigates to every registered panel", async () => {
    render(<App />);
    expect(screen.queryByTestId("panel-workbench")).toBeNull();
    fireEvent.click(screen.getByRole("tab", { name: "System" }));
    const nav = await screen.findByRole("navigation", { name: "Panel directory" });

    for (const panel of WORKBENCH_PANELS) {
      fireEvent.click(within(nav).getByRole("button", { name: panel.label }));
      const stage = await readyStage();
      expect(stage.getAttribute("data-panel-id"), panel.id).toBe(panel.id);
      expect(within(nav).getByRole("button", { name: panel.label }).getAttribute("aria-current")).toBe("page");
      if (panel.notice) expect(within(stage).getByTestId("workbench-notice").textContent).toBe(panel.notice);
    }
  }, 60_000);

  it("shows the consolidated BYOK and BYO-Sub controls inside Commercial ops", async () => {
    render(<PanelWorkbench sourceKind="live" initialPanelId="commercial-ops" />);
    const stage = await readyStage();
    expect(stage.querySelector("#co-byok-byosub-heading")).not.toBeNull();
    expect(within(stage).getByRole("region", { name: /Commercial Ops/ })).toBeTruthy();
  });
});

describe("connected, disconnected and loading states", () => {
  const states: (DataSourceKind | null)[] = ["live", "snapshot", "demo", null];

  it.each(states)("renders every panel without crashing when the source is %s", async (sourceKind) => {
    render(<PanelWorkbench sourceKind={sourceKind} />);
    expect(screen.getByTestId("workbench-connection").getAttribute("data-source")).toBe(sourceKind ?? "pending");
    expect(screen.getByTestId("workbench-connection").textContent).toBe(workbenchConnectionText(sourceKind));
    const nav = screen.getByRole("navigation", { name: "Panel directory" });
    for (const panel of WORKBENCH_PANELS) {
      fireEvent.click(within(nav).getByRole("button", { name: panel.label }));
      await readyStage();
    }
  }, 60_000);

  it("never claims a host confirmed anything while disconnected", () => {
    for (const kind of ["snapshot", "demo", null] as const) {
      expect(workbenchConnectionText(kind)).toMatch(/not reachable|No daemon|until a host confirms/);
    }
  });
});

describe("fail-closed behaviour of the mounted panels", () => {
  it("offers no approval actions without a host feed", async () => {
    render(<PanelWorkbench sourceKind="live" initialPanelId="approval-inbox" />);
    const stage = await readyStage();
    expect(within(stage).queryByRole("button", { name: /approve/i })).toBeNull();
    expect(stage.textContent).toMatch(/unavailable/i);
  });

  it.each([
    ["connectors", "connectors-unloaded"],
    ["pretool-settings", "pretool-rules-unloaded"],
  ])("never offers an active Apply over local defaults when %s fails to load", async (panelId, testId) => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockRejectedValue(new Error("daemon offline"));
    try {
      render(<PanelWorkbench sourceKind="live" live initialPanelId={panelId} />);
      const stage = await readyStage();
      const notice = await within(stage).findByTestId(testId);
      expect(notice.textContent).toMatch(/not loaded from the daemon/);
      const fieldset = notice.nextElementSibling as HTMLFieldSetElement;
      expect(fieldset.tagName).toBe("FIELDSET");
      expect(fieldset.disabled).toBe(true);
      const apply = within(fieldset).getByRole("button", { name: /apply/i });
      expect(apply.matches(":disabled")).toBe(true);
      fireEvent.click(apply);
      const writes = fetchSpy.mock.calls.filter(([, init]) => init?.method && init.method !== "GET");
      expect(writes).toEqual([]);
    } finally {
      fetchSpy.mockRestore();
    }
  });

  it("routes chat sending through the daemon harness instead of reporting it unavailable", async () => {
    render(<PanelWorkbench sourceKind="live" initialPanelId="live-chat" />);
    const stage = await readyStage();
    expect(stage.textContent).not.toContain("Live sending is unavailable");
  });

  it("does not leak secrets or credential-shaped values in any panel", async () => {
    render(<PanelWorkbench sourceKind="live" />);
    const nav = screen.getByRole("navigation", { name: "Panel directory" });
    for (const panel of WORKBENCH_PANELS) {
      fireEvent.click(within(nav).getByRole("button", { name: panel.label }));
      const stage = await readyStage();
      expect(stage.textContent, panel.id).not.toMatch(/sk-[A-Za-z0-9_-]{8,}|Bearer\s+\S{8,}|ghp_[A-Za-z0-9]{8,}/);
      for (const input of stage.querySelectorAll("input")) {
        expect((input as HTMLInputElement).value, panel.id).not.toMatch(/sk-[A-Za-z0-9_-]{8,}|ghp_[A-Za-z0-9]{8,}/);
      }
    }
  }, 60_000);
});

describe("review fixes: stale live source, local-only routing, mobile nav columns", () => {
  it("never says the daemon is connected when the source is a retained live source but the connection is not live", () => {
    expect(workbenchConnectionText("live", false)).not.toMatch(/Daemon connected/);
    expect(workbenchConnectionText("live", false)).toMatch(/not live/);
    expect(workbenchConnectionText("live", true)).toMatch(/^Daemon connected/);
    render(<PanelWorkbench sourceKind="live" live={false} />);
    const banner = screen.getByTestId("workbench-connection");
    expect(banner.textContent).not.toContain("Daemon connected");
    expect(banner.getAttribute("data-source")).toBe("stale");
  });

  it("does not claim changes were applied for Routing and limits without a host apply callback", async () => {
    render(<PanelWorkbench sourceKind="live" live initialPanelId="pro-routing" />);
    const stage = await readyStage();
    expect(stage.textContent).not.toContain("All changes applied");
    expect(stage.textContent).toContain("local draft only — not sent to daemon");
    const apply = within(stage).getByTestId("pro-routing-apply-btn") as HTMLButtonElement;
    expect(apply.disabled).toBe(true);
    expect(apply.textContent).toMatch(/unavailable/i);
  });

  it("keeps the 'All changes applied' confirmation when a host apply callback is mounted", () => {
    render(<ProRoutingPanel onApply={vi.fn()} />);
    expect(screen.getByTestId("pro-routing-dirty-banner").textContent).toContain("All changes applied");
  });

  it("defines one single-row mobile bottom-nav column per shell view", () => {
    const { container } = render(<App />);
    const tabs = container.querySelectorAll(".bottom-nav button.bottom-tab").length;
    expect(tabs).toBe(4);
    const css = fs.readFileSync("src/styles.css", "utf8") as string;
    const declarations = css.split("\n").filter((line) => /\.bottom-nav\s*\{[^}]*grid-template-columns/.test(line));
    expect(declarations.length).toBeGreaterThanOrEqual(1);
    for (const line of declarations) expect(line).toMatch(new RegExp(`repeat\\(${tabs},`));
  });

  it("shows an unavailable state instead of zero counts when the work queue feed fails or is loading", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockRejectedValueOnce(new Error("daemon offline"));
    try {
      render(<PanelWorkbench sourceKind="live" live initialPanelId="queue-bookmarks" />);
      const stage = await readyStage();
      await waitFor(() => expect(within(stage).getByTestId("live-feed-error")).toBeTruthy());
      expect(within(stage).getByTestId("queue-feed-unavailable")).toBeTruthy();
      expect(stage.textContent).not.toContain("Queue (0)");
      expect(stage.querySelector("[data-summary-status]")).toBeNull();
    } finally {
      fetchSpy.mockRestore();
    }
  });

  it("writes edited context policy and keeps daemon-only fields", async () => {
    const payload = {
      schema_version: 1,
      context_policy: {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 68,
        auto_clear_enabled: false,
        auto_clear_trigger: "manual_only",
        context_window_k_tokens: 512,
        compact_rearm_pct: 55,
      },
    };
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      new Response(JSON.stringify(payload), { status: 200, headers: { "Content-Type": "application/json" } }),
    );
    try {
      render(<PanelWorkbench sourceKind="live" live initialPanelId="context-window" />);
      const stage = await readyStage();
      await waitFor(() => expect(within(stage).getByTestId("context-window-summary").textContent).toContain("512K window"));
      expect(stage.textContent).toContain("Host confirmed");
      expect(fetchSpy).toHaveBeenCalledTimes(1);
      const edited = { ...payload.context_policy, auto_compact_enabled: false };
      fetchSpy.mockResolvedValueOnce(Response.json({ ...payload, context_policy: edited }));
      fireEvent.click(within(stage).getByLabelText("Toggle Auto-Compact"));
      await waitFor(() => expect(fetchSpy).toHaveBeenCalledTimes(2));
      const [, options] = fetchSpy.mock.calls[1];
      expect(options?.method).toBe("PUT");
      expect(JSON.parse(String(options?.body))).toEqual(edited);
      await waitFor(() => expect(within(stage).getByLabelText("Toggle Auto-Compact")
        .getAttribute("aria-checked")).toBe("false"));
    } finally {
      fetchSpy.mockRestore();
    }
  });
});

describe("live workbench writes", () => {
  afterEach(() => { vi.restoreAllMocks(); });

  const engine = {
    disk_free_gb: 50, parallel_streams: 3, phone_https_bridge: true, tailscale_enabled: true,
    tailscale_hosts: "example.ts.net", slot_refill: { enabled: true, min_active_streams: 2 },
    limits: { max_open_prs: 12, max_concurrent_agents: null, max_backlog_items: 42 },
  };

  function daemon(toggles: Record<string, unknown>) {
    const patches: Record<string, unknown>[] = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (path, init) => {
      if (String(path).endsWith("/tailscale/status")) {
        return Response.json({ schema_version: 1, available: true, connected: true, online_peers: 4 });
      }
      if (init?.method === "PATCH") {
        const patch = JSON.parse(String(init.body));
        patches.push(patch);
        toggles = { ...toggles, ...patch };
      }
      return Response.json({ schema_version: 1, toggles, ok: true });
    });
    return patches;
  }

  it("round trips engine replacements without losing other panels' fields", async () => {
    const patches = daemon({ engine_settings: engine });
    const gates = await loadHardware();
    expect(gates.note).toContain("Online peers: 4");
    expect(gates.value.tailscaleHosts[0].hostname).toBe("example.ts.net");
    const updated = await gates.save({ ...gates.value, storageGateFreeGb: 75 });
    expect(updated.value.storageGateFreeGb).toBe(75);
    const refill = await loadRefill();
    expect(refill.value).toEqual({
      enabled: true, minActiveStreams: 2, maxActiveStreams: null, burnMinStreams: null, ramCeilingPct: 90,
    });
    const next = { enabled: false, minActiveStreams: 3, maxActiveStreams: 6, burnMinStreams: null, ramCeilingPct: 72 };
    expect((await refill.save(next)).value).toEqual(next);
    expect(patches[1]).toEqual({ engine_settings: {
      ...engine, disk_free_gb: 75, slot_refill: { enabled: false, min_active_streams: 3, max_active_streams: 6, max_ram_pct: 72 },
    } });
    await expect(gates.save({ ...gates.value, storageGateFreeGb: 100 })).rejects.toThrow();
    expect(patches).toHaveLength(2);
  });

  it("keeps refill limits on hardware edits and clears only the stream cap on Unlimited", async () => {
    const slot = { ...engine.slot_refill, max_active_streams: 7, max_ram_pct: 81 };
    const patches = daemon({ engine_settings: { ...engine, slot_refill: slot } });
    const gates = await loadHardware();
    await gates.save({ ...gates.value, storageGateFreeGb: 75 });
    expect(patches[0]).toMatchObject({ engine_settings: { slot_refill: slot } });
    const refill = await loadRefill();
    expect(refill.value).toMatchObject({ maxActiveStreams: 7, ramCeilingPct: 81 });
    const cleared = await refill.save({ ...refill.value, maxActiveStreams: null });
    expect(cleared.value.maxActiveStreams).toBeNull();
    expect(patches[1]).toMatchObject({ engine_settings: { slot_refill: { ...slot, max_active_streams: null } } });
  });

  it("preserves burn_min_streams (including explicit 1) when saving the Refill panel", async () => {
    for (const burnMin of [1, 3]) {
      const slot = { ...engine.slot_refill, max_active_streams: 6, max_ram_pct: 88, burn_min_streams: burnMin };
      const patches = daemon({ engine_settings: { ...engine, slot_refill: slot } });
      const refill = await loadRefill();
      const saved = await refill.save({ ...refill.value, minActiveStreams: 3, ramCeilingPct: 82 });
      expect(saved.value).toEqual({
        enabled: true, minActiveStreams: 3, maxActiveStreams: 6, burnMinStreams: burnMin, ramCeilingPct: 82,
      });
      expect(patches[0]).toEqual({
        engine_settings: {
          ...engine,
          slot_refill: {
            enabled: true,
            min_active_streams: 3,
            max_active_streams: 6,
            max_ram_pct: 82,
            burn_min_streams: burnMin,
          },
        },
      });
    }
  });

  it("sets and clears the burn-mode minimum through the daemon toggles", async () => {
    const patches = daemon({ engine_settings: engine });
    const refill = await loadRefill();
    const set = await refill.save({ ...refill.value, burnMinStreams: 5 });
    expect(set.value.burnMinStreams).toBe(5);
    expect(patches[0]).toMatchObject({ engine_settings: { slot_refill: { burn_min_streams: 5 } } });
    const cleared = await set.save({ ...set.value, burnMinStreams: null });
    expect(cleared.value.burnMinStreams).toBeNull();
    expect((patches[1].engine_settings as typeof engine).slot_refill).not.toHaveProperty("burn_min_streams");
  });

  it("rejects lowering maxActiveStreams below the burn-mode minimum with a clear error", async () => {
    const slot = { ...engine.slot_refill, max_active_streams: 6, max_ram_pct: 88, burn_min_streams: 4 };
    const patches = daemon({ engine_settings: { ...engine, slot_refill: slot } });
    const refill = await loadRefill();
    await expect(refill.save({ ...refill.value, maxActiveStreams: 3 }))
      .rejects.toThrow("Burn-mode minimum streams cannot exceed Max Active Streams (3).");
    expect(patches).toHaveLength(0);
    const atFloor = await refill.save({ ...refill.value, maxActiveStreams: 4 });
    expect(atFloor.value.maxActiveStreams).toBe(4);
    expect(patches[0]).toMatchObject({
      engine_settings: { slot_refill: { max_active_streams: 4, burn_min_streams: 4 } },
    });
  });

  it("rejects malformed refill limits before they can be replaced by defaults", async () => {
    const slot = { ...engine.slot_refill, max_active_streams: 1, max_ram_pct: 80 };
    const patches = daemon({ engine_settings: { ...engine, slot_refill: slot } });
    await expect(loadRefill()).rejects.toThrow("Invalid engine settings");
    slot.max_active_streams = 3;
    slot.max_ram_pct = 96;
    await expect(loadHardware()).rejects.toThrow("Invalid engine settings");
    expect(patches).toHaveLength(0);
  });

  it("preserves task tier, effort and keywords on rule edits", async () => {
    const rule = { id: "standard", label: "Review", tier: "standard", effort: "medium",
      match_keywords: ["review", "review changes"], model: "auto", enabled: true };
    const pro = { id: "custom-1", task_match: "docs", primary: "codex", fallbacks: ["gemini"] };
    const patches = daemon({ auto_routing_rules: [pro, rule] });
    const setting = await loadRouting();
    expect(setting.value.rules.map(row => row.id)).toEqual(["standard"]);
    await setting.save({ ...setting.value, rules: [{ ...setting.value.rules[0], enabled: false }] });
    expect(patches).toEqual([{ auto_routing_rules: [{ ...rule, enabled: false }, pro] }]);
  });

  it("applies an unrelated hold without rewriting a legacy alias stream cap", async () => {
    const patches = daemon({ provider_pacing: { openai: { max_streams: 65 } } });
    vi.spyOn(api, "providersPacing").mockResolvedValue({
      pacing: [{ provider_id: "codex", mode: "normal" }], effective_verified: true,
    } as Awaited<ReturnType<typeof api.providersPacing>>);
    const setting = await loadPacing();
    expect(setting.value.codex.maxParallelStreams).toBe(65);
    const draft = structuredClone(setting.value);
    draft.claude.mode = "hold";
    const apply = vi.fn(setting.save);
    render(<ProviderPacingAndInstallPanel value={setting.value} draft={draft} onApply={apply} />);
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    expect(apply).toHaveBeenCalledOnce();
    await apply.mock.results[0].value;
    expect(patches).toEqual([{ provider_pacing: { claude: { mode: "hold" } } }]);
  });

  it("keeps registered Burn authoritative over an alias with normal pacing", async () => {
    const patches = daemon({ provider_pacing: { openai: { mode: "normal" } } });
    vi.spyOn(api, "providersPacing").mockResolvedValue({
      pacing: [{ provider_id: "codex", mode: "burn" }], effective_verified: true,
    } as Awaited<ReturnType<typeof api.providersPacing>>);
    const setting = await loadPacing();
    expect(setting.value.codex.mode).toBe("burn");
    const result = await setting.save({ ...setting.value, codex: { ...setting.value.codex, mode: "auto" } });
    expect(patches).toEqual([{ provider_pacing: { codex: { mode: "auto" } } }]);
    expect(result.value.codex.mode).toBe("auto");
    expect(result.note).toBeUndefined();
  });

  it("edits the effective cap and reserve under their existing aliases in one patch", async () => {
    const patches = daemon({ provider_pacing: {
      codex: { hard_cap_pct: 80, reserve_5h_pct: 5 }, openai: { hard_cap_pct: 90, reserve_5h_pct: 12 },
    } });
    vi.spyOn(api, "providersPacing").mockResolvedValue({
      pacing: [{ provider_id: "openai", mode: "normal" }], effective_verified: true,
    } as Awaited<ReturnType<typeof api.providersPacing>>);
    const setting = await loadPacing();
    expect(setting.value.codex).toMatchObject({ hardCapPct: 80, reserve5hPct: 12 });
    const result = await setting.save({ ...setting.value,
      codex: { ...setting.value.codex, hardCapPct: 85, reserve5hPct: 10 } });
    expect(patches).toEqual([{ provider_pacing: {
      codex: { hard_cap_pct: 85 }, openai: { reserve_5h_pct: 10 },
    } }]);
    expect(result.value.codex).toMatchObject({ hardCapPct: 85, reserve5hPct: 10 });
  });

  it("only patches edited provider fields and persists the pacing mode", async () => {
    const patches = daemon({ provider_pacing: { codex: { reserve_5h_pct: 73, mode: "burn" } } });
    vi.spyOn(api, "providersPacing").mockRejectedValue(new Error("No registry"));
    const setMode = vi.spyOn(api, "setPacingMode").mockResolvedValue({} as Awaited<ReturnType<typeof api.setPacingMode>>);
    const setting = await loadPacing();
    expect(setting.value.codex.reserve5hPct).toBe(73);
    await setting.save({ ...setting.value, codex: { ...setting.value.codex, mode: "auto", hardCapPct: 90 } });
    expect(setMode).not.toHaveBeenCalled();
    expect(patches).toEqual([{ provider_pacing: { codex: { mode: "auto", hard_cap_pct: 90 } } }]);
  });

  it("keeps a hold and a tighter cap together when the daemon rejects the second provider", async () => {
    vi.spyOn(api, "providersPacing").mockRejectedValue(Error("offline"));
    const setMode = vi.spyOn(api, "setPacingMode");
    const patches: unknown[] = [];
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async (_, init) => {
      if (init?.method === "PATCH") {
        patches.push(JSON.parse(String(init.body)));
        throw Error("gemini rejected");
      }
      return Response.json({ schema_version: 1, toggles: { provider_pacing: {
        codex: { mode: "hold", hard_cap_pct: 95 }, gemini: { mode: "slow" },
      } } });
    });
    const setting = await loadPacing();
    await expect(setting.save({ ...setting.value,
      codex: { ...setting.value.codex, mode: "auto", hardCapPct: 85 },
      gemini: { ...setting.value.gemini, mode: "burn" },
    })).rejects.toThrow();
    expect(patches).toEqual([{ provider_pacing: {
      codex: { mode: "auto", hard_cap_pct: 85 }, gemini: { mode: "burn" },
    } }]);
    expect(setMode).not.toHaveBeenCalled();
    expect(fetchSpy.mock.calls.map(([, init]) => init?.method)).toEqual(["GET", "PATCH", "GET"]);
  });

  it.each([["codex", "openai"], ["gemini", "antigravity"], ["gemini", "agy"], ["claude", "anthropic"]] as const)(
    "keeps %s held when %s has an independent hold", async (id, alias) => {
      daemon({ provider_pacing: { [id]: { mode: "normal" } } });
      vi.spyOn(api, "providersPacing").mockResolvedValue({
        pacing: [{ provider_id: id, mode: "normal" }, { provider_id: alias, mode: "hold" }],
        effective_verified: true,
      } as Awaited<ReturnType<typeof api.providersPacing>>);
      const setting = await loadPacing();
      expect(setting.value[id].mode).toBe("hold");
      const result = await setting.save({ ...setting.value, [id]: { ...setting.value[id], mode: "auto" } });
      expect(result.value[id].mode).toBe("hold");
      expect(result.note).toContain("still in Hold");
    },
  );

  it.each([true, false])("retains a separate hold after saving when registry refresh succeeds=%s", async refresh => {
    daemon({ provider_pacing: { codex: { mode: "hold", hard_cap_pct: 95 } } });
    const registry = vi.spyOn(api, "providersPacing").mockResolvedValue({
      pacing: [{ provider_id: "codex", mode: "hold" }], effective_verified: true,
    } as Awaited<ReturnType<typeof api.providersPacing>>);
    const setting = await loadPacing();
    if (!refresh) registry.mockRejectedValue(Error("offline"));
    const result = await setting.save({ ...setting.value,
      codex: { ...setting.value.codex, mode: "auto", hardCapPct: 85 },
    });
    expect(result.value.codex).toMatchObject({ mode: "hold", hardCapPct: 85 });
    expect(result.note).toContain(refresh ? "codex is still in Hold" : "codex was last seen in Hold");
    if (!refresh) expect(result.note).toContain("could not be verified");
  });

  it.each(["write response", "refresh"])("reconciles a lost %s without replaying the patch", async failure => {
    vi.spyOn(api, "providersPacing").mockRejectedValue(Error("offline"));
    let writes = 0;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (_, init) => {
      if (init?.method === "PATCH") {
        writes++;
        if (failure === "write response") throw Error("connection lost");
      } else if (writes && failure === "refresh") throw Error("refresh failed");
      return Response.json({ schema_version: 1, ok: true, toggles: { provider_pacing: {
        codex: { mode: "hold", hard_cap_pct: writes ? 85 : 95 },
      } } });
    });
    const setting = await loadPacing();
    const result = await setting.save({ ...setting.value, codex: { ...setting.value.codex, hardCapPct: 85 } });
    expect(result.value.codex).toMatchObject({ mode: "hold", hardCapPct: 85 });
    expect(result.note).toContain(failure === "refresh" ? "saved. Refresh failed" : "Save unconfirmed");
    expect(writes).toBe(1);
  });

  it("includes registered and saved custom provider pacing keys alongside defaults and persists edits", async () => {
    const patches = daemon({
      provider_pacing: {
        codex: { reserve_5h_pct: 75, max_streams: 65 },
        openrouter: { mode: "slow", reserve_5h_pct: 68, hard_cap_pct: 88, max_streams: 3 },
      },
    });
    vi.spyOn(api, "providersPacing").mockResolvedValue({
      pacing: [
        { provider_id: "local_vllm", mode: "normal" } as Awaited<ReturnType<typeof api.providersPacing>>["pacing"][number],
      ],
    } as Awaited<ReturnType<typeof api.providersPacing>>);
    const setMode = vi.spyOn(api, "setPacingMode").mockResolvedValue({} as Awaited<ReturnType<typeof api.setPacingMode>>);
    const setting = await loadPacing();
    expect(setting.value.openrouter).toMatchObject({ mode: "slow", reserve5hPct: 68, hardCapPct: 88, maxParallelStreams: 3 });
    expect(setting.value.local_vllm).toMatchObject({ mode: "normal", reserve5hPct: 80, hardCapPct: 95, maxParallelStreams: null });
    expect(setting.value.codex.maxParallelStreams).toBe(65);
    await setting.save({
      ...setting.value,
      codex: { ...setting.value.codex, hardCapPct: 92 },
      openrouter: { ...setting.value.openrouter, mode: "burn", hardCapPct: 91 },
    });
    expect(setMode).not.toHaveBeenCalled();
    expect(patches).toEqual([{
      provider_pacing: {
        codex: { hard_cap_pct: 92 },
        openrouter: { mode: "burn", hard_cap_pct: 91 },
      },
    }]);
  });

  it("aliases antigravity to gemini so Desktop does not render a duplicate antigravity card", async () => {
    daemon({
      provider_pacing: {
        gemini: { reserve_5h_pct: 72 },
        antigravity: { reserve_5h_pct: 60 },
      },
    });
    vi.spyOn(api, "providersPacing").mockResolvedValue({
      pacing: [
        { provider_id: "antigravity", mode: "slow" } as Awaited<ReturnType<typeof api.providersPacing>>["pacing"][number],
      ],
    } as Awaited<ReturnType<typeof api.providersPacing>>);
    const setting = await loadPacing();
    expect(setting.value.gemini).toBeDefined();
    expect(setting.value.antigravity).toBeUndefined();
    expect(setting.value.gemini.mode).toBe("slow");
  });

  it("writes RAG policy without replaying personal paths or overwriting other profiles", async () => {
    const profile = { default_engine: "hybrid", auto_select: true, allow_custom_sources: false,
      max_tokens: 1500, max_inject_bytes: 6144 };
    const policy = { rag_auto_inject: true, max_inject_bytes: 6144, stage_timeout_ms: 1500,
      mode_defaults: { default: profile, engineer: profile }, custom_sources: [],
      project_overrides: { work: { enabled: false, max_tokens: 1024 } },
      pc_roots: ["private"], withdrawn_roots: [], updated_at_ms: 12 };
    const setting = mapRagPolicy({ policy });
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      Response.json({ schema_version: 1, policy: { ...policy, rag_auto_inject: false } }));
    const saved = await setting.save({ ...setting.value, mode: "off" });
    expect(saved.value.mode).toBe("off");
    const [, request] = fetchSpy.mock.calls[0];
    expect(request?.method).toBe("PUT");
    const body = JSON.parse(String(request?.body));
    expect(body).toMatchObject({ rag_auto_inject: false, mode_defaults: policy.mode_defaults,
      project_overrides: policy.project_overrides });
    for (const key of ["pc_roots", "withdrawn_roots", "updated_at_ms"]) expect(body).not.toHaveProperty(key);
  });
});
