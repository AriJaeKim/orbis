// @vitest-environment jsdom
import { cleanup, fireEvent, render } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../../generated/v1-client";
import { apiJson } from "../../panelWorkbench/panelFeeds";
import { readCss } from "../../__tests__/readCss";
import { DEMO_PROVIDERS, DEMO_SNAPSHOT } from "../../demo";
import type { DashboardSnapshot } from "../../types";
import { HomeCockpit } from "./HomeCockpit";
import {
  HOME_QUICK_LINKS,
  formatColabReadiness,
  formatLocalLlmReadiness,
  loadHomeCockpitSignals,
  mergePrGateSummary,
  parseDoctorLoad,
  parseFleetPeersSummary,
  parseLiveSupplement,
  parseLocalLlmStatus,
  parseOrbisPrGate,
  type HomeCardActionTarget,
  type HomeCockpitSignals,
} from "./homeCockpitModel";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn(),
}));

vi.mock("../../panelWorkbench/panelFeeds", () => ({
  apiJson: vi.fn(async (_method: string, route: string) => {
    if (route === V1_ROUTES.getDoctor) return { memory: { used_percent: 62 } };
    if (route === V1_ROUTES.getLive) return { hardware: { cpu_pct: 37 } };
    if (route === V1_ROUTES.getColabStatus) return { status: "running", gpu_tier: "a100" };
    if (route === V1_ROUTES.getLocalLlmStatus) return { status: "healthy", model_name: "bonsai-8b" };
    return null;
  }),
  loadApprovals: async () => [{ state: "waiting_for_input" }, { state: "approved" }],
}));
vi.mock("../../daemonApi", () => ({ fetchFleetPeers: async () => null }));

const ZERO_METRIC = /(>|\s)0(\.0)?(%|M| GB)?</;

const LIVE_SIGNALS: HomeCockpitSignals = {
  doctor: {
    ramPct: 68.4,
    memoryLevel: "ok",
    diskFreeGb: 142.3,
    diskUsedPct: 48.2,
    diskLevel: "ok",
    daemonVersion: "0.8.2",
    daemonSnapshot: "ready",
  },
  liveSupplement: {
    cpuPct: 37.5,
    cpuCores: 16,
    ramPct: 69.0,
    openPrCount: 9,
    gateRunning: 1,
    gateQueued: 3,
    gateFailed: 0,
    gateAvailable: true,
  },
  peers: {
    online: 2,
    total: 2,
    peerLlmsReady: 1,
  },
  pendingApprovals: 4,
  colab: {
    status: "running",
    gpu_tier: "l4",
    model: "qwen4-27b",
    settled_cu: 12.5,
    daily_settled_cu: 3.0,
    cap_cu: 100.0,
    daily_cu_cap: 20.0,
    idle_timeout_s: 600,
    always_active: false,
  },
  localLlm: {
    state: "ready",
    modelName: "qwen3-coder",
    port: 8080,
  },
  fetchedAtMs: Date.parse("2026-12-30T08:00:00Z"),
};

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  vi.restoreAllMocks();
});

describe("HomeCockpit pure parsers (fail-closed, never fake 0)", () => {
  it("parses valid doctor payload and keeps missing fields null", () => {
    expect(parseDoctorLoad({
      memory: { used_percent: 72.4, level: "ok" },
      disk: { available_bytes: 50 * 1024 ** 3, used_percent: 61.1, level: "ok" },
      daemon: { version: "0.8.2", snapshot: "ready" },
    })).toEqual({
      ramPct: 72.4,
      memoryLevel: "ok",
      diskFreeGb: 50,
      diskUsedPct: 61.1,
      diskLevel: "ok",
      daemonVersion: "0.8.2",
      daemonSnapshot: "ready",
    });

    expect(parseDoctorLoad({
      memory: { used_percent: null, level: "unknown" },
      disk: { available_bytes: -1, used_percent: 150 },
    })).toEqual({
      ramPct: null,
      memoryLevel: "unknown",
      diskFreeGb: null,
      diskUsedPct: null,
      diskLevel: null,
      daemonVersion: null,
      daemonSnapshot: null,
    });
    expect(parseDoctorLoad(null)).toBeNull();
  });

  it("parses live supplement, PRs, and gate queue honestly", () => {
    expect(parseLiveSupplement({
      hardware: { cpu: { used_pct: 41.2, cores: 8 }, ram: { used_pct: 55.1 } },
      open_prs: { ok: true, count: 7, items: [] },
      gate_queue: { available: true, counts: { running: 1, queued: 2, failed: 0 } },
    })).toEqual({
      cpuPct: 41.2,
      cpuCores: 8,
      ramPct: 55.1,
      openPrCount: 7,
      gateRunning: 1,
      gateQueued: 2,
      gateFailed: 0,
      gateAvailable: true,
    });

    expect(parseOrbisPrGate({
      open_prs: { ok: false, items: [] },
      gate_queue: { available: false },
    })).toEqual({
      openPrCount: null,
      gateRunning: null,
      gateQueued: null,
      gateFailed: null,
      gateAvailable: false,
    });
  });

  it("parses local LLM, Colab, and peer sync readiness honestly", () => {
    expect(parseLocalLlmStatus({ status: "healthy", model_name: "bonsai-8b", port: 8081 })).toEqual({
      state: "ready",
      modelName: "bonsai-8b",
      port: 8081,
    });
    expect(parseLocalLlmStatus({ status: "loading" })?.state).toBe("loading");
    expect(parseLocalLlmStatus({ status: "stopped" })?.state).toBe("stopped");
    expect(parseLocalLlmStatus({ status: "mystery" })?.state).toBe("unknown");

    expect(formatColabReadiness(null).label).toBe("Unavailable");
    expect(formatColabReadiness({
      status: "stopped",
      gpu_tier: "l4",
      model: null,
      settled_cu: 10,
      daily_settled_cu: null,
      cap_cu: 50,
      daily_cu_cap: null,
      idle_timeout_s: null,
      always_active: null,
    })).toMatchObject({ label: "Off", detail: "L4 · 10.0/50.0 CU" });

    expect(formatLocalLlmReadiness(null, null).label).toBe("Unavailable");
    expect(formatLocalLlmReadiness(null, { online: 1, total: 1, peerLlmsReady: 2 })).toEqual({
      label: "Peer ready",
      detail: "2 reachable via mesh",
      tone: "ok",
    });
    expect(parseFleetPeersSummary({
      ok: false,
      share_tailscale_local_llms: false,
      fleet_sharing: { local_llms: false, rag: false, skills: false, services: false, schedules: false, updates: false, peers: {} },
      peers: [],
      legacy: false,
    })).toBeNull();
  });

  it("preserves a failed-only gate summary without inventing queue counts", () => {
    expect(mergePrGateSummary(null, {
      cpuPct: null, cpuCores: null, ramPct: null, openPrCount: null,
      gateAvailable: null, gateRunning: null, gateQueued: null, gateFailed: 2,
    })).toEqual({
      openPrCount: null, gateAvailable: null, gateRunning: null, gateQueued: null, gateFailed: 2,
    });
  });

  it("loads live Tauri signals including supplemental live, Colab, and local LLM routes via apiJson", async () => {
    const result = await loadHomeCockpitSignals({ live: true, isTauri: true, isBrowserDaemon: false });
    expect(vi.mocked(apiJson).mock.calls.map(([, route]) => route)).toEqual([
      V1_ROUTES.getDoctor,
      V1_ROUTES.getLive,
      V1_ROUTES.getColabStatus,
      V1_ROUTES.getLocalLlmStatus,
    ]);
    expect(result).toMatchObject({
      doctor: { ramPct: 62 },
      pendingApprovals: 1,
      liveSupplement: { cpuPct: 37 },
      colab: { status: "running", gpu_tier: "a100" },
      localLlm: { state: "ready", modelName: "bonsai-8b" },
    });
  });

  it("loads live browser signals from the supplemental daemon routes via apiJson", async () => {
    const result = await loadHomeCockpitSignals({ live: true, isTauri: false, isBrowserDaemon: true });
    expect(vi.mocked(apiJson).mock.calls.map(([, route]) => route)).toEqual([
      V1_ROUTES.getDoctor,
      V1_ROUTES.getLive,
      V1_ROUTES.getColabStatus,
      V1_ROUTES.getLocalLlmStatus,
    ]);
    expect(result).toMatchObject({
      doctor: { ramPct: 62 },
      pendingApprovals: 1,
      liveSupplement: { cpuPct: 37 },
      colab: { status: "running", gpu_tier: "a100" },
      localLlm: { state: "ready", modelName: "bonsai-8b" },
    });
  });

  it("returns empty signals immediately when not live", async () => {
    const result = await loadHomeCockpitSignals({ live: false, isTauri: false, isBrowserDaemon: false });
    expect(result.doctor).toBeNull();
    expect(result.peers).toBeNull();
    expect(result.pendingApprovals).toBeNull();
    expect(result.colab).toBeNull();
    expect(result.localLlm).toBeNull();
  });
});

describe("HomeCockpit rendering and interactions", () => {
  it("renders all live operational pulse signals cleanly", () => {
    const nowMs = Date.parse("2026-12-30T08:00:00Z");
    const snap: DashboardSnapshot = {
      ...DEMO_SNAPSHOT,
      demo: false,
      weekly_elapsed_pct: 50,
      meters: [
        { name: "Claude", source: "claude", five_hour: 22, week: 48, resets_at: "2026-12-30T11:00:00Z", as_of: null, live: true, note: null },
        { name: "Codex", source: "codex", five_hour: 15, week: 72, resets_at: "2026-12-30T10:00:00Z", as_of: null, live: true, note: null },
        { name: "Gemini", source: "gemini", five_hour: 9, week: 31, resets_at: "2026-12-30T12:00:00Z", as_of: null, live: true, note: null },
      ],
    };
    const html = renderToStaticMarkup(
      <HomeCockpit
        snapshot={snap}
        providers={DEMO_PROVIDERS}
        nowMs={nowMs}
        live
        signals={LIVE_SIGNALS}
        runningWorkers={3}
        totalDelegates={8}
        onNavigate={() => undefined}
      />,
    );

    expect(html).toContain("Claude");
    expect(html).toContain("Codex");
    expect(html).toContain("Gemini");
    expect(html).toContain("RAM 68%");
    expect(html).toContain("38%");
    expect(html).toContain("142 GB");
    expect(html).toContain("2/2 online");
    expect(html).toContain("3 active");
    expect(html).toContain("Pending approvals");
    expect(html).toContain("9 open PRs");
    expect(html).toContain("L4 · qwen4-27b · 12.5/100.0 CU");
    expect(html).toContain("qwen3-coder");
  });

  it("renders honest Unavailable / Unknown fallbacks with zero fake 0 metrics", () => {
    const html = renderToStaticMarkup(
      <HomeCockpit
        snapshot={null}
        providers={null}
        nowMs={0}
        live={false}
        signals={null}
        runningWorkers={null}
        totalDelegates={null}
        orbisSnapshot={null}
      />,
    );

    expect(html).toContain("Unavailable");
    expect(html).toContain("?");
    expect(html).not.toMatch(ZERO_METRIC);

    const { container } = render(
      <HomeCockpit
        snapshot={null}
        providers={null}
        nowMs={0}
        live={false}
        signals={null}
        runningWorkers={null}
        totalDelegates={null}
        orbisSnapshot={null}
      />,
    );
    const workersPrimary = container.querySelector('[data-testid="home-pulse-workers"] .home-pulse__primary');
    expect(workersPrimary?.textContent).toBe("Unavailable");
    expect(workersPrimary?.getAttribute("data-state")).toBe("unknown");
  });

  it("wires every 1-click quick-access launcher button and card jump button", () => {
    const navigated: HomeCardActionTarget[] = [];
    render(
      <HomeCockpit
        snapshot={DEMO_SNAPSHOT}
        providers={DEMO_PROVIDERS}
        nowMs={Date.parse("2026-12-30T08:00:00Z")}
        live
        signals={LIVE_SIGNALS}
        runningWorkers={2}
        totalDelegates={5}
        onNavigate={(target) => navigated.push(target)}
      />,
    );

    for (const link of HOME_QUICK_LINKS) {
      const btn = document.querySelector<HTMLButtonElement>(`[data-quick-target="${link.id}"]`);
      expect(btn, link.id).not.toBeNull();
      fireEvent.click(btn!);
    }

    expect(navigated).toEqual(HOME_QUICK_LINKS.map((link) => link.id));

    navigated.length = 0;
    const subagentsBtn = document.querySelector<HTMLButtonElement>('[data-home-jump="subagents"]');
    const flowchartBtn = document.querySelector<HTMLButtonElement>('[data-home-jump="flowchart"]');
    expect(subagentsBtn).not.toBeNull();
    expect(flowchartBtn).not.toBeNull();
    fireEvent.click(subagentsBtn!);
    fireEvent.click(flowchartBtn!);
    expect(navigated).toEqual(["subagents", "flowchart"]);
  });
});

describe("homeCockpit.css theme & motion guard", () => {
  const stripComments = (css: string) => css.replace(/\/\*[\s\S]*?\*\//g, "");

  it("contains zero hardcoded hex colors", async () => {
    const css = stripComments(await readCss("components/home/homeCockpit.css"));
    expect(css).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
  });

  it("contains zero !important overrides", async () => {
    const css = stripComments(await readCss("components/home/homeCockpit.css"));
    expect(css).not.toMatch(/!important/i);
  });

  it("uses Theme Studio custom properties across all 4 UI styles and honors prefers-reduced-motion", async () => {
    const css = await readCss("components/home/homeCockpit.css");
    expect(css).toContain("var(--accent)");
    expect(css).toContain("var(--fw-control-radius");
    expect(css).toContain("color-mix(in srgb,");
    for (const style of ["glass", "instrument", "gallery", "material"]) {
      expect(css).toContain(`data-design-theme="${style}"`);
    }
    expect(css).toContain("@media (prefers-reduced-motion: reduce)");
  });
});
