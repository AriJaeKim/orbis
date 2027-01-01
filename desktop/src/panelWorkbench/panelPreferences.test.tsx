// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../generated/v1-client";
import { writeView } from "../viewCache";
import { LiveFeed } from "./LiveFeed";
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

const memoryFilePrefix = `${V1_ROUTES.getMemoryFiles}/`;
const skill = { id: "skill-a", trustTier: "untrusted_external", name: "a", path: ".agents/skills/a/SKILL.md", triggerDescription: "Analyze", enabled: false };
const skillsReply = { schema_version: 1, ok: true, configured: true, skills: [skill] };
const airGap = { name: "Offline Air-Gap Mode" };

async function openSkills() {
  render(<PanelWorkbench sourceKind="live" initialPanelId="agent-brain" />);
  fireEvent.click(await screen.findByRole("tab", { name: "Skills & Memory" }));
  return screen.getByRole("button", { name: "Apply skills" }) as HTMLButtonElement;
}

/// The panel also reads agent files when it opens; these tests only answer the skill requests.
function skillFetch() {
  const skills = vi.fn<typeof fetch>();
  vi.spyOn(globalThis, "fetch").mockImplementation((path, init) =>
    String(path).startsWith(memoryFilePrefix) ? Promise.reject(new Error("unrelated feed")) : skills(path, init));
  return skills;
}

describe("Agent brain agent files", () => {
  it("shows live daemon memory and does not write it back unedited", async () => {
    const methods: (string | undefined)[] = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (path, init) => {
      const [, slot_key] = String(path).split(memoryFilePrefix);
      if (!slot_key) throw new Error("unrelated feed");
      methods.push(init?.method);
      return Response.json({ schema_version: 1, memory_file: { slot_key, exists: true, content: "Live host memory", sha256: "a".repeat(64) } });
    });
    render(<PanelWorkbench sourceKind="live" initialPanelId="agent-brain" />);
    fireEvent.click(await screen.findByRole("tab", { name: "Agent Files" }, { timeout: 3000 }));
    expect((await screen.findAllByText(/Live host memory/)).length).toBeGreaterThan(0);
    fireEvent.click(screen.getByRole("button", { name: "Apply agent files" }));
    await screen.findByText("Host applied");
    expect(new Set(methods)).toEqual(new Set(["GET"]));
  });
});

describe("Agent brain skill settings", () => {
  it("loads daemon skills, applies the changed list and keeps Coach decisions local", async () => {
    const fetch = skillFetch().mockResolvedValueOnce(Response.json(skillsReply))
      .mockResolvedValueOnce(Response.json({ ...skillsReply, skills: [{ ...skill, enabled: true }] }));
    const apply = await openSkills();
    const toggle = await screen.findByRole("switch", { name: "Toggle skill a" });
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    expect(apply.disabled).toBe(true);
    fireEvent.click(toggle);
    expect(apply.disabled).toBe(false);
    fireEvent.click(apply);
    await screen.findByText("Skills saved");
    expect(apply.disabled).toBe(true);
    expect(fetch.mock.calls.map(([path, init]) => [path, init?.method])).toEqual([
      [V1_ROUTES.getSkills, "GET"], [V1_ROUTES.putSkills, "PUT"],
    ]);
    expect(JSON.parse(String(fetch.mock.calls[1][1]?.body))).toEqual({ skills: [{ ...skill, enabled: true }] });
    fireEvent.click(screen.getAllByRole("button", { name: "Approve" })[0]);
    expect(screen.getByText(/Draft .*Approved/)).toBeTruthy();
    expect(apply.disabled).toBe(true);
  });

  it("only seeds drafts when no saved list exists, and rejects a mismatched save echo", async () => {
    skillFetch().mockResolvedValueOnce(Response.json({ ...skillsReply, configured: false, skills: [] }))
      .mockResolvedValueOnce(Response.json(skillsReply));
    const apply = await openSkills();
    await screen.findByRole("switch", { name: "Toggle skill deploy" });
    fireEvent.click(apply);
    await screen.findByText("The host did not apply this draft.");
    expect(apply.disabled).toBe(false);
  });

  it("preserves an explicitly empty collection", async () => {
    skillFetch().mockResolvedValueOnce(Response.json({ ...skillsReply, skills: [] }));
    const apply = await openSkills();
    await screen.findByText("Skills saved");
    expect(screen.queryByRole("switch", { name: /Toggle skill/ })).toBeNull();
    expect(apply.disabled).toBe(true);
  });

  it.each([
    null,
    { ...skillsReply, skills: [{ ...skill, trustTier: "other" }] },
    { ...skillsReply, skills: [{ ...skill, path: "../SKILL.md" }] },
  ])("blocks apply after an unavailable or unsafe read", async (reply) => {
    const fetch = skillFetch();
    if (reply) fetch.mockResolvedValueOnce(Response.json(reply));
    else fetch.mockRejectedValueOnce(new Error("offline"));
    const apply = await openSkills();
    await screen.findByText(/Skills unavailable/);
    expect(apply.disabled).toBe(true);
    fireEvent.click(apply);
    expect(fetch).toHaveBeenCalledTimes(1);
  });
});

describe("Pro power air-gap preference", () => {
  function daemon(initial: unknown, confirm: boolean) {
    const patches: unknown[] = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (path, init) => {
      if (path !== V1_ROUTES.getToggles) throw new Error("unrelated feed");
      if (init?.method === "PATCH") {
        const patch = JSON.parse(String(init.body));
        patches.push(patch);
        if (confirm) initial = patch.air_gap_mode;
      }
      return Response.json({ schema_version: 1, toggles: { air_gap_mode: initial }, ok: true });
    });
    render(<PanelWorkbench sourceKind="live" initialPanelId="pro-power" />);
    return patches;
  }

  it("reads and patches only the preference without asserting dispatcher enforcement", async () => {
    const patches = daemon(true, true);
    // First mount includes the real lazy chunk, which competes with parallel test workers on cold starts.
    const getToggle = async () => await screen.findByRole("checkbox", airGap, { timeout: 3000 }) as HTMLInputElement;
    expect((await getToggle()).checked).toBe(true);
    fireEvent.click(await getToggle());
    expect((await getToggle()).checked).toBe(false);
    fireEvent.click(await getToggle());
    expect((await getToggle()).checked).toBe(true);
    expect(patches).toEqual([{ air_gap_mode: false }, { air_gap_mode: true }]);
    expect(screen.queryByText(/AIR-GAPPED/)).toBeNull();
    expect(screen.queryByText(/Cloud \+ Local Routing/)).toBeNull();
  });

  it("refuses an unconfirmed disable until the preference is reloaded", async () => {
    const patches = daemon(true, false);
    fireEvent.click(await screen.findByRole("checkbox", airGap, { timeout: 3000 }));
    await screen.findByText(/Could not confirm all changes/);
    expect(patches).toEqual([{ air_gap_mode: false }]);
    expect(screen.queryByRole("checkbox", airGap)).toBeNull();
  });

  it("offers no local fallback when the setting is missing or the daemon is down", async () => {
    const patches = daemon(undefined, false);
    await screen.findByText(/Air-gap preference could not be read/);
    expect(screen.queryByRole("checkbox", airGap)).toBeNull();
    vi.mocked(globalThis.fetch).mockRejectedValue(new Error("offline"));
    const failed = screen.getByText(/Air-gap preference could not be read/);
    fireEvent.click(failed.querySelector("button")!);
    await waitFor(() => expect(screen.getByText(/Air-gap preference could not be read/)).toBeTruthy());
    expect(screen.queryByRole("checkbox", airGap)).toBeNull();
    expect(patches).toEqual([]);
  });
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
  it.each(["success", "failure"])("keeps the newer cached reading after an unmounted request's late %s", async (outcome) => {
    let finishOld!: () => void;
    const load = vi.fn<() => Promise<string>>()
      .mockImplementationOnce(() => new Promise((resolve, reject) => {
        finishOld = () => outcome === "success" ? resolve("old reading") : reject(new Error("offline"));
      }))
      .mockResolvedValueOnce("new reading")
      .mockImplementation(() => new Promise(() => {}));
    const feed = <LiveFeed source="Test" load={load} render={(data) => <p>{data}</p>} />;

    render(feed).unmount();
    const current = render(feed);
    await screen.findByText("new reading");
    await act(async () => finishOld());
    current.unmount();

    render(feed);
    expect(screen.getByTestId("live-feed").dataset.feedState).toBe("cached");
    expect(screen.getByText("new reading")).toBeTruthy();
  });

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

    const staleSetting = await loadHardware();
    writeView(loadHardware, staleSetting);
    serverEngine = { ...baseEngine, disk_free_gb: 80 };

    render(<PanelWorkbench sourceKind="live" live initialPanelId="hardware-gates" />);
    const stage = await screen.findByTestId("workbench-stage");

    await waitFor(() => expect(within(stage).getByText(/Live from the daemon/)).toBeTruthy());
    expect((await within(stage).findByTestId("storage-gate-badge")).textContent).toBe("80 GB");

    fireEvent.click(within(stage).getByRole("button", { name: "100 GB" }));
    await waitFor(() => expect(patches).toHaveLength(1));
    expect(patches[0]).toMatchObject({ engine_settings: { disk_free_gb: 100 } });
    expect(within(stage).queryByRole("alert")).toBeNull();
  });

  it("resets Editor error state cleanly when LiveFeed Refresh succeeds", async () => {
    let airGapState = true;
    let confirmWrites = false;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      if (String(input) !== V1_ROUTES.getToggles) throw new Error("unrelated");
      if (init?.method === "PATCH") {
        const patch = JSON.parse(String(init.body));
        if (confirmWrites) airGapState = patch.air_gap_mode;
      }
      return Response.json({ schema_version: 1, ok: true, toggles: { air_gap_mode: airGapState } });
    });

    render(<PanelWorkbench sourceKind="live" live initialPanelId="pro-power" />);
    const toggle = await screen.findByRole("checkbox", { name: "Offline Air-Gap Mode" }, { timeout: 3000 }) as HTMLInputElement;
    expect(toggle.checked).toBe(true);

    fireEvent.click(toggle);
    const alert = await screen.findByText(/Could not confirm all changes/);
    expect(screen.queryByRole("checkbox", { name: "Offline Air-Gap Mode" })).toBeNull();

    airGapState = false;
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

  it("keeps revision stable when warm viewCache revalidation returns identical data and increments when changed", async () => {
    let payload = { count: 1, label: "same" };
    const load = vi.fn(async () => ({ ...payload }));
    writeView(load, { count: 1, label: "same" });

    const seenRevisions: number[] = [];
    try {
      render(
        <LiveFeed
          source="Cache check"
          load={load}
          render={(data, _reload, revision) => {
            if (data) seenRevisions.push(revision);
            return <span data-testid="rev">{`${revision}:${data?.label ?? "none"}`}</span>;
          }}
        />,
      );
      await screen.findByText(/Live from the daemon/);
      expect(screen.getByTestId("rev").textContent).toBe("0:same");
      expect(seenRevisions.every((r) => r === 0)).toBe(true);

      payload = { count: 2, label: "changed" };
      fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
      await waitFor(() => expect(screen.getByTestId("rev").textContent).toBe("1:changed"));
    } finally {
      writeView(load, null);
    }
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
