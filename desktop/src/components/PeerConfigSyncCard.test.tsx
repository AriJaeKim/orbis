// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../generated/v1-client";
import { KeepAlive } from "../KeepAlive";
import { changePeerConfigSync, fetchPeerConfigSync, parsePeerConfigSync } from "../peerConfigSyncApi";
import { PeerConfigSyncCard } from "./PeerConfigSyncCard";

const invokeMock = vi.hoisted(() => vi.fn());
const live = vi.hoisted(() => ({ value: false }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("../api", () => ({ isLiveTauri: () => live.value }));

function reply(config: Record<string, unknown> = {}) {
  return {
    schema_version: 1,
    peers: [{ node_id: "office.test", role: "backup", sync_status: "stale" }],
    config_sync: {
      local_role: "main",
      active_authority: "local",
      config_revision: 7,
      config_sha256: "a".repeat(64),
      last_sync_at_ms: 1,
      fallback_active: false,
      status: "in_sync",
      error: null,
      ...config,
    },
  };
}

beforeEach(() => {
  live.value = false;
  invokeMock.mockReset();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("PeerConfigSyncCard", () => {
  it("shows each role and status, changes roles and syncs now", async () => {
    const load = vi.fn(async () => parsePeerConfigSync(reply()));
    const save = vi.fn(async () => parsePeerConfigSync(reply({ config_revision: 8 })));
    render(<PeerConfigSyncCard load={load} save={save} />);
    const own = (await screen.findByLabelText("Config role for This computer")) as HTMLSelectElement;
    const peer = screen.getByLabelText("Config role for office.test") as HTMLSelectElement;
    expect([own.value, peer.value]).toEqual(["main", "backup"]);
    expect(screen.getByRole("status").textContent).toContain("In Sync · Revision 7");
    expect(screen.getByText("Stale")).toBeTruthy();

    fireEvent.change(peer, { target: { value: "main" } });
    expect(save).toHaveBeenLastCalledWith({ action: "set_role", role: "main", node_id: "office.test" });
    await waitFor(() => expect(screen.getByRole("status").textContent).toContain("Revision 8"));
    fireEvent.change(own, { target: { value: "worker" } });
    expect(save).toHaveBeenLastCalledWith({ action: "set_role", role: "worker" });
    await waitFor(() => expect(own.disabled).toBe(false));
    fireEvent.click(screen.getByRole("button", { name: "Sync Now" }));
    expect(save).toHaveBeenLastCalledWith({ action: "sync_config" });
    await waitFor(() => expect(own.disabled).toBe(false));
  });

  it("names backup fallback and explains a stopped sync", async () => {
    const load = async () =>
      parsePeerConfigSync(reply({ local_role: "worker", status: "fallback_active", error: "another_main" }));
    render(<PeerConfigSyncCard load={load} />);
    expect(await screen.findByText("Fallback Active")).toBeTruthy();
    expect(screen.getByText("Another computer is also set as Main. Keep only one.")).toBeTruthy();
  });

  it("reports unavailable status and failed changes", async () => {
    const { unmount } = render(<PeerConfigSyncCard load={() => Promise.reject(new Error("offline"))} />);
    expect((await screen.findByRole("alert")).textContent).toContain("unavailable");
    expect(screen.queryByText("In Sync")).toBeNull();
    unmount();

    const load = async () => parsePeerConfigSync(reply());
    render(<PeerConfigSyncCard load={load} save={() => Promise.reject(new Error("HTTP 409"))} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sync Now" }));
    expect((await screen.findByRole("alert")).textContent).toContain("Could not update config sync");
  });

  it("does not livelock or stack concurrent peer config sync polls when latency exceeds 10s", async () => {
    vi.useFakeTimers();
    let resolveFirst!: (value: ReturnType<typeof parsePeerConfigSync>) => void;
    const load = vi.fn()
      .mockImplementationOnce(() => new Promise<ReturnType<typeof parsePeerConfigSync>>((res) => { resolveFirst = res; }))
      .mockResolvedValue(parsePeerConfigSync(reply({ config_revision: 9 })));

    render(<PeerConfigSyncCard load={load} />);
    expect(load).toHaveBeenCalledTimes(1);

    // Advance past 2.5 poll intervals while the first request is still pending.
    await act(async () => { await vi.advanceTimersByTimeAsync(25_000); });
    expect(load).toHaveBeenCalledTimes(1);

    // Resolving the slow response updates the card instead of being discarded by a newer tick.
    await act(async () => { resolveFirst(parsePeerConfigSync(reply({ config_revision: 7 }))); });
    expect(screen.getByRole("status").textContent).toContain("In Sync · Revision 7");

    // Next poll runs 10s after the first request settled.
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(load).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("status").textContent).toContain("Revision 9");
  });

  it("pauses 10s background polling while hidden in KeepAlive and resumes when shown", async () => {
    vi.useFakeTimers();
    const load = vi.fn(async () => parsePeerConfigSync(reply()));
    const { rerender } = render(
      <KeepAlive active={true}>
        <PeerConfigSyncCard load={load} />
      </KeepAlive>,
    );
    await act(async () => { await Promise.resolve(); });
    expect(load).toHaveBeenCalledTimes(1);

    rerender(
      <KeepAlive active={false}>
        <PeerConfigSyncCard load={load} />
      </KeepAlive>,
    );
    await act(async () => { await vi.advanceTimersByTimeAsync(35_000); });
    expect(load).toHaveBeenCalledTimes(1);

    rerender(
      <KeepAlive active={true}>
        <PeerConfigSyncCard load={load} />
      </KeepAlive>,
    );
    await act(async () => { await Promise.resolve(); });
    expect(load).toHaveBeenCalledTimes(2);
  });
});

describe("peer config sync API", () => {
  it("uses the canonical peers route in a browser", async () => {
    const fetchMock = vi.fn(async () => new Response(JSON.stringify(reply()), { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);
    expect((await fetchPeerConfigSync()).config.config_revision).toBe(7);
    expect(fetchMock).toHaveBeenLastCalledWith(V1_ROUTES.getPeers, expect.anything());
    await changePeerConfigSync({ action: "sync_config" });
    expect(fetchMock).toHaveBeenLastCalledWith(
      V1_ROUTES.postPeers,
      expect.objectContaining({ method: "POST", body: JSON.stringify({ action: "sync_config" }) }),
    );
  });

  it("uses the native commands in the desktop app", async () => {
    live.value = true;
    invokeMock.mockResolvedValue(reply());
    await fetchPeerConfigSync();
    expect(invokeMock).toHaveBeenLastCalledWith("daemon_get_peers");
    const payload = { action: "set_role", role: "backup" } as const;
    await changePeerConfigSync(payload);
    expect(invokeMock).toHaveBeenLastCalledWith("daemon_change_peer_config", { payload });
  });

  it("rejects a reply without config sync and reads an unknown role as worker", () => {
    expect(() => parsePeerConfigSync({ peers: [] })).toThrow();
    expect(parsePeerConfigSync(reply({ local_role: "owner" })).config.local_role).toBe("worker");
  });
});
