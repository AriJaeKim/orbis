// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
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
    expect(WORKBENCH_PANELS.length + WORKBENCH_CONSOLIDATED.length).toBe(AUDIT_UNMOUNTED.length);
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
  it("opens the Panels tab and navigates to every registered panel", async () => {
    render(<App />);
    expect(screen.queryByTestId("panel-workbench")).toBeNull();
    fireEvent.click(screen.getByRole("tab", { name: "Panels" }));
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
    expect(tabs).toBe(8);
    const css = fs.readFileSync("src/styles.css", "utf8") as string;
    const declarations = css.split("\n").filter((line) => /\.bottom-nav\s*\{[^}]*grid-template-columns/.test(line));
    expect(declarations.length).toBeGreaterThanOrEqual(2);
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

  it("displays daemon effective values in ContextWindowPanel and marks apply read-only", async () => {
    const payload = {
      schema_version: 1,
      context_policy: {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 68,
        auto_clear_enabled: false,
        auto_clear_trigger: "manual_only",
        context_window_k_tokens: 512,
      },
    };
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      new Response(JSON.stringify(payload), { status: 200, headers: { "Content-Type": "application/json" } }),
    );
    try {
      render(<PanelWorkbench sourceKind="live" live initialPanelId="context-window" />);
      const stage = await readyStage();
      await waitFor(() => expect(within(stage).getByTestId("context-window-summary").textContent).toContain("512K window"));
      expect(stage.textContent).toContain("Host confirmed · Read-only");
      const applyBtn = within(stage).getByTestId("context-window-apply-btn") as HTMLButtonElement;
      expect(applyBtn.disabled).toBe(true);
      expect(applyBtn.textContent).toMatch(/unavailable.*read-only/i);
    } finally {
      fetchSpy.mockRestore();
    }
  });
});
