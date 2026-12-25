// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../generated/v1-client";
import { writeView } from "../viewCache";
import { PanelWorkbench } from "./PanelWorkbench";
import { loadAirGap, loadHardware, loadQueue } from "./panelFeeds";
import { loadDaemonConnectors, loadPreToolRules, SETTINGS_ROUTES } from "../panelSettingsActions";
import { createDefaultRules } from "../components/pretool-settings/preToolSettingsModel";
import { SafetyGuardrailsCard } from "../components/safety-guardrails/SafetyGuardrailsCard";
import { loadGuardrails } from "../components/safety-guardrails/safetyGuardrails";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  localStorage.clear();
  writeView(loadAirGap, null);
  writeView(loadHardware, null);
  writeView(loadQueue, null);
  writeView(loadDaemonConnectors, null);
  writeView(loadPreToolRules, null);
  writeView(loadGuardrails, null);
});

const baseEngine = {
  disk_free_gb: 25,
  parallel_streams: 2,
  phone_https_bridge: false,
  tailscale_enabled: false,
  tailscale_hosts: "",
  slot_refill: { enabled: true, min_active_streams: 2 },
  limits: { max_open_prs: 10, max_concurrent_agents: null, max_backlog_items: null },
};

describe("P1-1: LiveFeed cached-to-live hydration and Refresh reset", () => {
  it("hydrates Editor from cached Setting to fresh live Setting so saving avoids CAS conflicts", async () => {
    let serverEngine = { ...baseEngine, disk_free_gb: 25 };
    const patches: Record<string, unknown>[] = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const path = String(input);
      if (path.endsWith("/tailscale/status")) {
        return Response.json({ schema_version: 1, available: true, connected: true, online_peers: 1 });
      }
      if (init?.method === "PATCH") {
        const patch = JSON.parse(String(init.body));
        patches.push(patch);
        if (patch.engine_settings) serverEngine = patch.engine_settings;
      }
      return Response.json({ schema_version: 1, ok: true, toggles: { engine_settings: serverEngine } });
    });

    // Seed viewCache with the older engine_settings (25 GB), then advance daemon state to 80 GB.
    const staleSetting = await loadHardware();
    writeView(loadHardware, staleSetting);
    serverEngine = { ...baseEngine, disk_free_gb: 80 };

    render(<PanelWorkbench sourceKind="live" live initialPanelId="hardware-gates" />);
    const stage = await screen.findByTestId("workbench-stage");

    // LiveFeed must hydrate from cached 25 GB to live 80 GB once the daemon read settles.
    await waitFor(() => expect(within(stage).getByText(/Live from the daemon/)).toBeTruthy());
    expect((await within(stage).findByTestId("storage-gate-badge")).textContent).toBe("80 GB");

    // Editing now uses the fresh Setting closure, so patchEngine CAS succeeds without "Settings changed".
    fireEvent.click(within(stage).getByRole("button", { name: "100 GB" }));
    await waitFor(() => expect(patches).toHaveLength(1));
    expect(patches[0]).toMatchObject({ engine_settings: { disk_free_gb: 100 } });
    expect(within(stage).queryByRole("alert")).toBeNull();
  });

  it("resets Editor error state cleanly when LiveFeed Refresh succeeds", async () => {
    let airGap = true;
    let confirmWrites = false;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      if (String(input) !== V1_ROUTES.getToggles) throw new Error("unrelated");
      if (init?.method === "PATCH") {
        const patch = JSON.parse(String(init.body));
        if (confirmWrites) airGap = patch.air_gap_mode;
      }
      return Response.json({ schema_version: 1, ok: true, toggles: { air_gap_mode: airGap } });
    });

    render(<PanelWorkbench sourceKind="live" live initialPanelId="pro-power" />);
    const toggle = await screen.findByRole("checkbox", { name: "Offline Air-Gap Mode" }, { timeout: 3000 }) as HTMLInputElement;
    expect(toggle.checked).toBe(true);

    // Unconfirmed write traps Editor in state === "error".
    fireEvent.click(toggle);
    const alert = await screen.findByText(/Could not confirm all changes/);
    expect(screen.queryByRole("checkbox", { name: "Offline Air-Gap Mode" })).toBeNull();

    // Clicking Refresh on the Air-gap LiveFeed remounts Editor in ready state with fresh daemon data.
    airGap = false;
    confirmWrites = true;
    const airGapFeed = alert.closest('[data-testid="live-feed"]')!;
    fireEvent.click(within(airGapFeed as HTMLElement).getByRole("button", { name: "Refresh" }));

    const refreshedToggle = await screen.findByRole("checkbox", { name: "Offline Air-Gap Mode" }) as HTMLInputElement;
    expect(refreshedToggle.checked).toBe(false);
    expect(screen.queryByText(/Could not confirm all changes/)).toBeNull();
  });

  it("resets BookmarkEditor failed state and refreshes bookmarks on LiveFeed Refresh", async () => {
    const initialBookmarks = [{
      id: "b1", title: "Initial", track: "Docs", verdict: "bookmark",
      url: "https://example.org/1", tags: [], summary: "",
    }];
    let currentBookmarks = [...initialBookmarks];
    let failPut = true;

    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const path = new URL(String(input), location.origin).pathname;
      if (path === V1_ROUTES.getBacklog) return Response.json({ items: [] });
      if (path === V1_ROUTES.getBacklogBookmarks && init?.method !== "PUT") {
        return Response.json({ schema_version: 1, ok: true, bookmarks: currentBookmarks });
      }
      if (path === V1_ROUTES.putBacklogBookmarks && init?.method === "PUT") {
        if (failPut) throw new Error("write failed");
        return Response.json({ schema_version: 1, ok: true, bookmarks: currentBookmarks });
      }
      throw new Error(`unexpected ${path}`);
    });

    render(<PanelWorkbench sourceKind="live" live initialPanelId="queue-bookmarks" />);
    const form = await screen.findByRole("form", { name: "Add bookmark" });
    fireEvent.change(screen.getByLabelText("Title"), { target: { value: "Failed Save" } });
    fireEvent.change(screen.getByLabelText("Track"), { target: { value: "Docs" } });
    fireEvent.change(screen.getByLabelText("URL"), { target: { value: "https://example.org/2" } });
    fireEvent.submit(form);

    await screen.findByText(/Save unconfirmed/);
    currentBookmarks = [
      ...initialBookmarks,
      { id: "b2", title: "Synced Elsewhere", track: "Docs", verdict: "bookmark", url: "https://example.org/synced", tags: [], summary: "" },
    ];
    failPut = false;

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(screen.queryByText(/Save unconfirmed/)).toBeNull());
    fireEvent.click(screen.getByRole("tab", { name: /Bookmarks/i }));
    await screen.findByText("Synced Elsewhere");
  });

  it("remounts PreToolSettingsPanel when cached rules hydrate to newer daemon rules", async () => {
    const baseRule = createDefaultRules()[0];
    const cachedRule = { ...baseRule, id: "rule-cached", label: "Cached Rule", builtin: false };
    const liveRule = { ...baseRule, id: "rule-live", label: "Live Daemon Rule", builtin: false };
    writeView(loadPreToolRules, [cachedRule]);

    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const path = String(input);
      if (path === V1_ROUTES.getFilePolicy) {
        return Response.json({ mode: "specific", allowed_roots: [], blocked_paths: [], blocked_globs: [] });
      }
      if (path === SETTINGS_ROUTES.pretoolRules) {
        return Response.json({ schema_version: 1, ok: true, rules: [liveRule] });
      }
      throw new Error(`unexpected ${path}`);
    });

    render(<PanelWorkbench sourceKind="live" live initialPanelId="pretool-settings" />);
    await screen.findByText("Live Daemon Rule");
    expect(screen.queryByText("Cached Rule")).toBeNull();
  });

  it("resets SafetyGuardrailsCard error state on LiveFeed Refresh", async () => {
    let guardrailsState = {
      protected_path_overlay_and_diff_gate: true,
      signed_junit_merge_receipts: true,
      claude_ml_context_isolation: true,
      commit_reveal_blind_review_receipts: true,
      mutation_and_drift_canaries: true,
    };
    vi.spyOn(globalThis, "fetch").mockImplementation(async (_input, init) => {
      if (init?.method === "PATCH") throw new Error("patch failed");
      return Response.json({ schema_version: 1, ok: true, toggles: { safety_guardrails: guardrailsState } });
    });

    render(<SafetyGuardrailsCard />);
    const firstSwitch = (await screen.findAllByRole("switch"))[0] as HTMLInputElement;
    expect(firstSwitch.checked).toBe(true);
    fireEvent.click(firstSwitch);
    await screen.findByText(/Could not confirm the change/);

    guardrailsState = { ...guardrailsState, protected_path_overlay_and_diff_gate: false };
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(screen.queryByText(/Could not confirm the change/)).toBeNull());
    expect(((await screen.findAllByRole("switch"))[0] as HTMLInputElement).checked).toBe(false);
  });
});
