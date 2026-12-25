// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ProjectPoolsResponse } from "../../generated/v1-contract";
import { loadPoolSettings } from "../../panelWorkbench/poolFeeds";
import { ProjectPoolsSection } from "./ProjectPoolsSection";
import { fromDraft, newGuard, newPool, projectSlug, toDraft, type PoolSettings } from "./projectPoolsModel";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const pool = {
  project_id: "orbis", label: "Orbis", enabled: true, min_workers: 1, max_workers: null,
  priority_weight: 100, stretch_enabled: true, preferred_hosts: [], refill_mode: "always" as const,
};
const live = {
  schema_version: 1,
  refill_enabled: true, pools_configured: true, max_active_streams: 8, active_workers: 3, global_available_slots: 5,
  projects: ["orbis", "elnath"].map((project_id) => ({
    settings: { ...pool, project_id }, active_workers: 3, queued_demand: 2, allocated_budget: 5, stretched_slots: 4,
    runs_locally: true, placements: [{ host_id: "local", workers: 2 }], reason: "demand_met",
  })),
  hosts: [{ host_id: "local", label: "tower", online: true, cpu_pct: 90, max_cpu_pct: 90, cpu_gated: true, ram_pct: 40, max_ram_pct: 85, ram_gated: false, available_slots: 0 }],
} as unknown as ProjectPoolsResponse;

describe("project pool drafts", () => {
  it("round trips saved settings, with an empty maximum for unlimited", () => {
    const saved: PoolSettings = { pools: [pool], guards: [{ host: "tower", max_cpu_pct: 90, max_ram_pct: null }] };
    expect(toDraft(saved).pools[0].max).toBe("");
    expect(fromDraft(toDraft(saved))).toEqual(saved);
    expect(projectSlug(" PMH Sidekick ")).toBe("pmh-sidekick");
    expect(projectSlug("/Owner//Repo/")).toBe("owner/repo");
    expect(projectSlug("//")).toBe("");
  });

  it("rejects values the daemon would refuse", () => {
    const base = newPool("orbis");
    const pools = (change: object) => () => fromDraft({ pools: [{ ...base, ...change }], guards: [] });
    expect(pools({ min: "5", max: "4" })).toThrow("at least the minimum");
    expect(pools({ weight: "0" })).toThrow("from 1 to 10000");
    expect(pools({ projectId: "a".repeat(129) })).toThrow("Shorten the repository name to 128");
    expect(pools({ projectId: "a".repeat(128) })).not.toThrow();
    expect(pools({ label: "é".repeat(65) })).toThrow("shorten the label to 128 bytes");
    expect(pools({ label: "é".repeat(64) })).not.toThrow();
    expect(pools({ hosts: "tower, bad name" })).toThrow("bad name is not a computer name");
    const guards = (...list: ReturnType<typeof newGuard>[]) => () => fromDraft({ pools: [], guards: list });
    expect(guards(newGuard("tower"))).toThrow("set a CPU or RAM limit");
    expect(guards(newGuard("tower", "101"))).toThrow("from 10 to 100");
    expect(guards(newGuard("tower", "90"), newGuard("TOWER", "95"))).toThrow("two limits");
  });
});

describe("project pools section", () => {
  it("shows live workers and saves added, edited and removed pools", async () => {
    const onSave = vi.fn(async (next: PoolSettings) => next);
    render(<ProjectPoolsSection settings={{ pools: [pool], guards: [] }} live={live} onSave={onSave} />);
    expect(screen.getByTestId("project-pools-live-orbis").textContent)
      .toContain("3 active / 5 allocated / 4 stretched, 2 queued. All queued work has a slot. Next: 2 on local");
    expect(screen.getByTestId("project-pools-hosts").textContent).toContain("CPU 90% of 90% (holding new work)");
    fireEvent.click(screen.getByText("Set limits for elnath"));
    fireEvent.click(screen.getByText("Remove orbis"));
    fireEvent.click(screen.getByText("Save pools"));
    await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1));
    expect(onSave.mock.calls[0][0].pools.map((item) => item.project_id)).toEqual(["elnath"]);
  });

  it("keeps the draft and shows the reason when a save fails", async () => {
    render(<ProjectPoolsSection settings={{ pools: [pool], guards: [] }} live={null}
      onSave={async () => { throw new Error("Pools changed elsewhere."); }} />);
    fireEvent.click(screen.getByText("Remove orbis"));
    fireEvent.click(screen.getByText("Save pools"));
    expect((await screen.findByRole("alert")).textContent).toContain("Pools changed elsewhere.");
    expect(screen.queryByTestId("project-pools-item-orbis")).toBeNull();
  });

  it("edits refill_mode and displays empty_backlog_paused status", async () => {
    const onSave = vi.fn(async (next: PoolSettings) => next);
    const pausedLive = {
      ...live,
      empty_backlog_paused: true,
      projects: [{
        settings: { ...pool, refill_mode: "burn_until_on_pace" },
        active_workers: 0, queued_demand: 0, allocated_budget: 0, stretched_slots: 0,
        runs_locally: true, placements: [], reason: "empty_backlog_paused",
      }],
    } as unknown as ProjectPoolsResponse;
    render(<ProjectPoolsSection settings={{ pools: [pool], guards: [] }} live={pausedLive} onSave={onSave} />);
    expect(screen.getByTestId("project-pools-empty-backlog").textContent).toContain("Empty backlog");
    expect(screen.getByTestId("project-pools-live-orbis").textContent).toContain("Paused (empty backlog)");
    fireEvent.change(screen.getByLabelText("Refill mode"), { target: { value: "burn_until_on_pace" } });
    fireEvent.click(screen.getByText("Save pools"));
    await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1));
    expect(onSave.mock.calls[0][0].pools[0].refill_mode).toBe("burn_until_on_pace");
  });
});

describe("project pool saves", () => {
  const engine = {
    disk_free_gb: 50, parallel_streams: 3, phone_https_bridge: true, tailscale_enabled: false, tailscale_hosts: "",
    slot_refill: { enabled: true, min_active_streams: 2, project_pools: [pool] },
    limits: { max_open_prs: 12, max_concurrent_agents: null, max_backlog_items: 42 },
  };
  function daemon(state: Record<string, unknown>) {
    const patches: Record<string, unknown>[] = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (path, init) => {
      if (String(path).endsWith("/slot-refill/pools")) return Response.json(live);
      if (init?.method === "PATCH") {
        const patch = JSON.parse(String(init.body));
        patches.push(patch);
        state = { ...state, ...patch };
      }
      return Response.json({ schema_version: 1, toggles: state, ok: true });
    });
    return { patches, change: (next: Record<string, unknown>) => { state = next; } };
  }

  it("sends current engine settings with the new lists", async () => {
    const host = daemon({ engine_settings: engine });
    const setting = await loadPoolSettings();
    host.change({ engine_settings: { ...engine, disk_free_gb: 75 } });
    const guards = [{ host: "tower", max_cpu_pct: 90, max_ram_pct: null }];
    expect((await setting.save({ pools: [], guards })).value).toEqual({ pools: [], guards });
    expect(host.patches[0]).toEqual({ engine_settings: {
      ...engine, disk_free_gb: 75, slot_refill: { ...engine.slot_refill, project_pools: [], host_guards: guards },
    } });
  });

  it("refuses to overwrite pools changed elsewhere", async () => {
    const host = daemon({ engine_settings: engine });
    const setting = await loadPoolSettings();
    host.change({ engine_settings: { ...engine, slot_refill: { ...engine.slot_refill, project_pools: [] } } });
    await expect(setting.save(setting.value)).rejects.toThrow("changed elsewhere");
    expect(host.patches).toHaveLength(0);
  });

  it("keeps refill on when no engine settings are saved", async () => {
    const host = daemon({ auto_mode: false });
    const setting = await loadPoolSettings();
    await setting.save({ pools: [pool], guards: [] });
    expect(host.patches[0]).toMatchObject({ engine_settings: { slot_refill: { enabled: true, project_pools: [pool] } } });
  });
});
