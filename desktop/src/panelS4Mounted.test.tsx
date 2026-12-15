// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ByokByoSubPanel } from "./components/commercial-ops/ByokByoSubPanel";
import { OrbitConstellationPanel } from "./components/orbit/OrbitConstellationPanel";
import { ProPowerPanel } from "./components/pro-power/ProPowerPanel";
import { normalizeFleetPeersResponse } from "./daemonApi";
import { loadFleetGraph, scanIdleWorktrees, testByokConnection } from "./panelS4Actions";
import { loadSweeperTelemetry, orbitGraph, ORBIT_POLL_INTERVAL_MS } from "./panelS4Feeds";
import { LiveFeed } from "./panelWorkbench/LiveFeed";

const mocks = vi.hoisted(() => ({ peers: vi.fn(), delegates: vi.fn() }));
vi.mock("./daemonApi", async (load) => ({
  ...await load<typeof import("./daemonApi")>(),
  fetchFleetPeers: mocks.peers,
  listDaemonDelegates: mocks.delegates,
}));

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("S4 daemon-backed controls", () => {
  it.each([[], ["worktree-a"]].map((candidates) => ({ candidates })))(
    "renders a host dry run without offering deletion for $candidates", async ({ candidates }) => {
      const read = vi.fn(async () => ({
        dry_run: true, removed_count: 0, skipped_active: 1, skipped_dirty: 0, skipped_unpushed: 0, skipped_unknown: 0, candidates,
      }));
      const telemetry = await loadSweeperTelemetry(read);
      render(<ProPowerPanel storage={null} initialSweeperTelemetry={telemetry}
        onHostSweeperScan={(shown) => scanIdleWorktrees(shown, read)} />);
      fireEvent.click(screen.getByTestId("sweeper-dry-run-btn"));
      const preview = await screen.findByTestId("sweeper-dry-run-preview");
      expect(preview.textContent).toMatch(/Unknown junctions skipped/);
      expect(screen.getByTestId("sweeper-preview-hash").textContent).toBeTruthy();
      expect(screen.getByTestId("storage-sweeper-card").textContent).not.toMatch(/merged|simulated|safe to prune/i);
      expect(screen.queryByTestId("sweeper-confirm-checkbox")).toBeNull();
      expect((screen.getByTestId("sweeper-safe-prune-btn") as HTMLButtonElement).disabled).toBe(true);
      expect(read).toHaveBeenCalledTimes(2);
    },
  );

  it("separates saved profile readiness from custom URL verification", async () => {
    const read = vi.fn(async () => ({ ok: true, message: "connected" }));
    const { container } = render(<ByokByoSubPanel savedProfileOnly storage={null}
      onTestConnection={(provider) => testByokConnection(provider, read)} />);
    const card = within(container.querySelector<HTMLElement>('[data-provider-id="openai"]')!);
    const button = card.getByRole("button", { name: "Check saved profile" }) as HTMLButtonElement;
    fireEvent.click(button);
    expect(await card.findByText(/saved codex profile ready.*endpoint unverified/i)).toBeTruthy();
    expect(card.queryByText(/verified the connection/i)).toBeNull();
    fireEvent.change(card.getByLabelText("Custom Base URL"), { target: { value: "https://example.test" } });
    expect(button.disabled).toBe(true);
    expect(card.queryByText(/profile ready/i)).toBeNull();
    expect(card.getByText(/endpoint unverified/i)).toBeTruthy();
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("preserves source timestamps, marks stale polls and replaces the full graph on recovery", async () => {
    vi.useFakeTimers();
    const stamp = "2025-01-01T00:00:00Z";
    const snapshot = (host: string) => normalizeFleetPeersResponse({
      ok: true, peers: [{ host, online: false, last_seen: stamp }],
    });
    mocks.peers.mockResolvedValueOnce(snapshot("old")).mockResolvedValueOnce({ ok: false })
      .mockResolvedValueOnce(snapshot("new")).mockRejectedValueOnce(new Error("offline"));
    mocks.delegates.mockResolvedValue([]);
    const { container, unmount } = render(<LiveFeed source="Fleet" load={loadFleetGraph} pollMs={ORBIT_POLL_INTERVAL_MS}
      render={(feed) => feed && <OrbitConstellationPanel {...orbitGraph(feed)} />} />);
    const tick = async (ms = ORBIT_POLL_INTERVAL_MS) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    await tick(0);
    const oldNode = () => container.querySelector('[data-orbit-node="peer:old"]');
    fireEvent.click(oldNode()!);
    expect(screen.getByTestId("orbit-inspector").textContent).toContain(stamp);
    await tick();
    expect(screen.getByRole("alert").textContent).toMatch(/stale/);
    expect(oldNode()).toBeTruthy();
    await tick();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(oldNode()).toBeNull();
    expect(container.querySelector('[data-route-id="route:peer:old"]')).toBeNull();
    fireEvent.click(container.querySelector('[data-orbit-node="peer:new"]')!);
    expect(screen.getByTestId("orbit-inspector").textContent).toContain(stamp);
    expect(container.querySelector('[data-route-id="route:peer:new"]')).toBeTruthy();
    await tick();
    expect(screen.getByRole("alert").textContent).toMatch(/stale/);
    unmount();
    await tick();
    expect(mocks.peers).toHaveBeenCalledTimes(4);
  });
});
