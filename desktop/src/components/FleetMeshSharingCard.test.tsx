// @vitest-environment jsdom
import { V1_ROUTES } from "../generated/v1-client";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  buildFleetSharingTogglePayload,
  fetchFleetPeers,
  normalizeFleetPeersResponse,
  patchFleetSharing,
  type FleetPeersResponse,
  type FleetSharingConfig,
} from "../daemonApi";
import { CAPABILITY_COLUMNS, FleetMeshSharingCard } from "./FleetMeshSharingCard";
import { ViewActive } from "../KeepAlive";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function makeSampleResponse(overrides?: Partial<FleetPeersResponse>): FleetPeersResponse {
  return {
    schema_version: 1,
    ok: true,
    share_tailscale_local_llms: true,
    legacy: false,
    fleet_sharing: {
      local_llms: true,
      rag: true,
      skills: true,
      services: true,
      schedules: true,
      updates: true,
      peers: {
        "beta-node": {
          rag: false,
        },
      },
    },
    peers: [
      {
        host: "alpha-node",
        hostname: "alpha-node",
        dns: "alpha-node.example-tailnet",
        dns_name: "alpha-node.example-tailnet.",
        os: "linux",
        online: true,
        ip: "100.64.0.10",
        tailscale_ips: ["100.64.0.10"],
        last_seen: null,
        is_self: true,
        local_llms: [
          { kind: "bonsai", port: 8089, endpoint: ["http:", "", "100.64.0.10:8089"].join("/"), reachable: true },
        ],
      },
      {
        host: "beta-node",
        hostname: "beta-node",
        dns: null,
        dns_name: null,
        os: "macos",
        online: true,
        ip: "100.64.0.22",
        tailscale_ips: ["100.64.0.22"],
        last_seen: null,
        is_self: false,
        local_llms: [
          { kind: "ollama", port: 11434, endpoint: ["http:", "", "100.64.0.22:11434"].join("/"), reachable: false },
        ],
      },
    ],
    ...overrides,
  };
}

describe("FleetMeshSharingCard", () => {
  it("mounts peer security and reads identity only after it is opened", async () => {
    const request = vi.fn(async () => ({ mode: "observe", identity: null, trusted_peers: [], recent_failures: [] }));
    render(<FleetMeshSharingCard initialData={makeSampleResponse()} peerSecurity={{ request }} />);
    expect(request).not.toHaveBeenCalled();
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Peer security" })); });
    expect(request).toHaveBeenCalledWith(V1_ROUTES.getPeersIdentity);
    expect(screen.getByRole("button", { name: "Initialize host key" })).toBeTruthy();
  });

  it("lets operators edit confirmed sharing defaults when the daemon has zero nodes", async () => {
    const sharing = { ...makeSampleResponse().fleet_sharing, rag: false, peers: {} };
    const empty = normalizeFleetPeersResponse({ ok: false, nodes: [], fleet_sharing: sharing });
    const saveSharing = vi.fn(async () => ({ ...sharing, rag: true }));
    render(<FleetMeshSharingCard loadPeers={async () => empty} saveSharing={saveSharing} />);
    await screen.findByText(/No Tailscale peers discovered/);
    const rag = screen.getByRole<HTMLInputElement>("checkbox", { name: "Default RAG" });
    expect(rag.checked).toBe(false);
    expect(rag.disabled).toBe(false);
    await act(async () => { fireEvent.click(rag); });
    expect(saveSharing).toHaveBeenCalledWith({ rag: true });
    expect(rag.checked).toBe(true);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("retains a confirmed OFF override when a refresh sends a non-boolean value", async () => {
    const sample = makeSampleResponse();
    const malformed = normalizeFleetPeersResponse({
      ...sample, fleet_sharing: { ...sample.fleet_sharing, peers: { "beta-node": { rag: "false" } } },
    });
    const loadPeers = vi.fn().mockResolvedValueOnce(sample).mockResolvedValueOnce(malformed);
    const view = (active: boolean) => <ViewActive.Provider value={active}>
      <FleetMeshSharingCard loadPeers={loadPeers} />
    </ViewActive.Provider>;
    const { rerender } = render(view(true));
    await screen.findByText("beta-node");
    rerender(view(false));
    rerender(view(true));
    expect((await screen.findByRole("alert")).textContent).toMatch(/stale/i);
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: "Toggle RAG for beta-node" }).checked).toBe(false);
    expect(screen.getByRole("button", { name: "Reset RAG override for beta-node" })).toBeTruthy();
  });

  it("locks unknown defaults while loading and after a failed read, then recovers on reshow", async () => {
    const loadPeers = vi.fn<() => Promise<FleetPeersResponse>>()
      .mockResolvedValueOnce(makeSampleResponse({ ok: false }))
      .mockResolvedValueOnce(makeSampleResponse());
    const saveSharing = vi.fn();
    const view = (active: boolean) => <ViewActive.Provider value={active}>
      <FleetMeshSharingCard loadPeers={loadPeers} saveSharing={saveSharing} />
    </ViewActive.Provider>;
    const { rerender } = render(view(true));
    const toggle = () => screen.getByRole<HTMLInputElement>("checkbox", { name: "Default RAG" });
    expect(toggle().disabled).toBe(true);
    expect((await screen.findByRole("alert")).textContent).toMatch(/unavailable/i);
    expect(toggle().disabled).toBe(true);
    expect(screen.queryByText(/defaults ON/)).toBeNull();
    expect(screen.queryByText("alpha-node")).toBeNull();
    fireEvent.click(toggle());
    expect(saveSharing).not.toHaveBeenCalled();
    rerender(view(false));
    rerender(view(true));
    await screen.findByText("alpha-node");
    expect(toggle().disabled).toBe(false);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("keeps OFF and peer overrides visible as stale after a failed refresh", async () => {
    const sample = makeSampleResponse();
    sample.fleet_sharing.rag = false;
    const loadPeers = vi.fn<() => Promise<FleetPeersResponse>>().mockResolvedValueOnce(sample)
      .mockResolvedValueOnce(normalizeFleetPeersResponse(null)).mockResolvedValueOnce(makeSampleResponse());
    const view = (active: boolean) => <ViewActive.Provider value={active}>
      <FleetMeshSharingCard loadPeers={loadPeers} />
    </ViewActive.Provider>;
    const { rerender } = render(view(true));
    await screen.findByText("alpha-node");
    rerender(view(false));
    rerender(view(true));
    expect((await screen.findByRole("alert")).textContent).toMatch(/stale/i);
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: "Default RAG" }).checked).toBe(false);
    expect(screen.getByRole("button", { name: "Reset RAG override for beta-node" })).toBeTruthy();
    rerender(view(false));
    rerender(view(true));
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: "Default RAG" }).checked).toBe(true);
  });

  it("does not use peer inventory alone as a sharing snapshot", async () => {
    const inventory = normalizeFleetPeersResponse({ ok: true, peers: [{ host: "alpha-node" }] });
    expect(inventory.ok).toBe(true);
    render(<FleetMeshSharingCard initialData={inventory} />);
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: "Default RAG" }).disabled).toBe(true);
    expect(screen.getByRole("alert").textContent).toMatch(/unavailable/i);
  });

  it("ignores an older successful read after a newer refresh confirms OFF", async () => {
    const latest = makeSampleResponse();
    latest.fleet_sharing.rag = false;
    let release!: (data: FleetPeersResponse) => void;
    const loadPeers = vi.fn<() => Promise<FleetPeersResponse>>()
      .mockReturnValueOnce(new Promise(resolve => { release = resolve; }))
      .mockResolvedValueOnce(latest);
    const view = (active: boolean) => <ViewActive.Provider value={active}>
      <FleetMeshSharingCard loadPeers={loadPeers} />
    </ViewActive.Provider>;
    const { rerender } = render(view(true));
    rerender(view(false));
    rerender(view(true));
    await screen.findByText("alpha-node");
    await act(async () => release(makeSampleResponse()));
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: "Default RAG" }).checked).toBe(false);
  });

  it("rejects missing or failed toggle replies instead of inventing all-ON settings", async () => {
    vi.stubGlobal("fetch", vi.fn()
      .mockResolvedValueOnce(Response.json({ ok: true, toggles: {} }))
      .mockResolvedValueOnce(Response.json({ ok: false, toggles: { fleet_sharing: makeSampleResponse().fleet_sharing } })));
    await expect(patchFleetSharing({ rag: false })).rejects.toThrow();
    await expect(patchFleetSharing({ rag: false })).rejects.toThrow();
  });

  it.each(["success", "error"])("keeps a confirmed toggle after a late peer load (%s)", async (result) => {
    const sample = makeSampleResponse();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const loadPeers = vi.fn<() => Promise<FleetPeersResponse>>()
      .mockResolvedValueOnce({ ...sample, peers: [] })
      .mockImplementationOnce(async () => {
        await gate;
        if (result === "error") throw new Error("stale load");
        return sample;
      });
    const saveSharing = vi.fn(async () => ({ ...sample.fleet_sharing, rag: false }));
    const view = (active: boolean) => <ViewActive.Provider value={active}>
      <FleetMeshSharingCard loadPeers={loadPeers} saveSharing={saveSharing} />
    </ViewActive.Provider>;
    const { rerender } = render(view(true));
    await screen.findByText(/No Tailscale peers discovered/);
    rerender(view(false));
    rerender(view(true));
    const toggle = screen.getByRole("checkbox", { name: "Default RAG" }) as HTMLInputElement;
    await act(async () => { fireEvent.click(toggle); });
    expect(saveSharing).toHaveBeenCalledWith({ rag: false });
    expect(toggle.disabled).toBe(false);
    await act(async () => { release(); });
    expect(toggle.checked).toBe(false);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByText(/Loading Tailscale fleet peers/)).toBeNull();
    if (result === "success") expect(screen.getByText("alpha-node")).toBeTruthy();
  });

  it("renders all 6 global defaults, per-peer rows, CGNAT IPs, and live local_llms badges", async () => {
    const loadPeers = vi.fn<() => Promise<FleetPeersResponse>>().mockResolvedValue(makeSampleResponse());
    render(<FleetMeshSharingCard loadPeers={loadPeers} />);

    await waitFor(() => {
      expect(screen.getByText("alpha-node")).toBeTruthy();
    });

    for (const col of CAPABILITY_COLUMNS) {
      expect(screen.getByRole("columnheader", { name: col.label })).toBeTruthy();
      expect(screen.getByRole("checkbox", { name: `Default ${col.label}` })).toBeTruthy();
    }

    expect(screen.getByText("All Peers (Default)")).toBeTruthy();
    expect(screen.getByText("beta-node")).toBeTruthy();
    expect(screen.getByText("self")).toBeTruthy();
    expect(screen.getByText("100.64.0.10")).toBeTruthy();
    expect(screen.getByText("100.64.0.22")).toBeTruthy();
    expect(screen.getByText("bonsai:8089")).toBeTruthy();
    expect(screen.getByText("ollama:11434")).toBeTruthy();

    const betaRag = screen.getByRole("checkbox", { name: "Toggle RAG for beta-node" }) as HTMLInputElement;
    expect(betaRag.checked).toBe(false);
    expect(screen.getByRole("button", { name: "Reset RAG override for beta-node" })).toBeTruthy();
  });

  it("syncs share_tailscale_local_llms when toggling Local LLMs and supports per-peer override + null reset", async () => {
    const sample = makeSampleResponse();
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === V1_ROUTES.getFleetPeers) {
        return new Response(JSON.stringify(sample), { status: 200 });
      }
      if (url === V1_ROUTES.patchToggles && init?.method === "PATCH") {
        const body = JSON.parse(String(init.body)) as { fleet_sharing: Record<string, unknown> };
        const nextConfig: FleetSharingConfig = {
          ...sample.fleet_sharing,
          ...(typeof body.fleet_sharing.local_llms === "boolean"
            ? { local_llms: body.fleet_sharing.local_llms }
            : {}),
        };
        return new Response(
          JSON.stringify({
            share_tailscale_local_llms: nextConfig.local_llms,
            fleet_sharing: nextConfig,
          }),
          { status: 200 },
        );
      }
      return new Response("Not Found", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<FleetMeshSharingCard loadPeers={fetchFleetPeers} saveSharing={patchFleetSharing} />);

    await waitFor(() => {
      expect(screen.getByText("alpha-node")).toBeTruthy();
    });

    const defaultLlms = screen.getByRole("checkbox", { name: "Default Local LLMs" }) as HTMLInputElement;
    expect(defaultLlms.checked).toBe(true);
    fireEvent.click(defaultLlms);

    await waitFor(() => {
      const patchCall = fetchMock.mock.calls.find(([url, init]) => url === V1_ROUTES.patchToggles && init?.method === "PATCH");
      expect(patchCall).toBeTruthy();
      const sent = JSON.parse(String(patchCall?.[1]?.body));
      expect(sent).toEqual({
        fleet_sharing: { local_llms: false },
        share_tailscale_local_llms: false,
      });
    });

    const alphaSkills = screen.getByRole("checkbox", { name: "Toggle Skills for alpha-node" });
    fireEvent.click(alphaSkills);

    await waitFor(() => {
      const patchCalls = fetchMock.mock.calls.filter(([url, init]) => url === V1_ROUTES.patchToggles && init?.method === "PATCH");
      const lastSent = JSON.parse(String(patchCalls[patchCalls.length - 1]?.[1]?.body));
      expect(lastSent).toEqual({
        fleet_sharing: {
          peers: {
            "alpha-node.example-tailnet": {
              skills: false,
            },
          },
        },
      });
    });

    const resetBtn = screen.getByRole("button", { name: "Reset RAG override for beta-node" });
    fireEvent.click(resetBtn);

    await waitFor(() => {
      const patchCalls = fetchMock.mock.calls.filter(([url, init]) => url === V1_ROUTES.patchToggles && init?.method === "PATCH");
      const lastSent = JSON.parse(String(patchCalls[patchCalls.length - 1]?.[1]?.body));
      expect(lastSent).toEqual({
        fleet_sharing: {
          peers: {
            "beta-node": {
              rag: null,
            },
          },
        },
      });
    });
  });

  it("falls back gracefully when peers list is empty or daemon returns legacy response", async () => {
    const legacyRaw = {
      ok: true,
      share_tailscale_local_llms: false,
      nodes: [],
    };
    const fetchMock = vi.fn(async () => new Response(JSON.stringify(legacyRaw), { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);

    render(<FleetMeshSharingCard loadPeers={fetchFleetPeers} />);

    await waitFor(() => {
      expect(screen.getByText(/No Tailscale peers discovered yet/i)).toBeTruthy();
    });
    expect(screen.getByText(/Legacy daemon response detected/i)).toBeTruthy();

    const defaultLlms = screen.getByRole("checkbox", { name: "Default Local LLMs" }) as HTMLInputElement;
    const defaultRag = screen.getByRole("checkbox", { name: "Default RAG" }) as HTMLInputElement;
    expect(defaultLlms.checked).toBe(false);
    expect(defaultRag.checked).toBe(true);
  });

  it("handles missing fleet peers endpoint and normalizes payloads safely", async () => {
    const fetchMock = vi.fn(async () => new Response("Not Found", { status: 404 }));
    vi.stubGlobal("fetch", fetchMock);

    const empty = await fetchFleetPeers();
    expect(empty.ok).toBe(false);
    expect(empty.legacy).toBe(true);
    expect(empty.peers).toEqual([]);
    expect(empty.fleet_sharing.local_llms).toBe(true);

    const normalized = normalizeFleetPeersResponse({
      share_tailscale_local_llms: false,
      nodes: [{ host: "gamma-node", os: "windows", online: true, tailscale_ips: ["100.64.0.33"] }],
    });
    expect(normalized.legacy).toBe(true);
    expect(normalized.fleet_sharing.local_llms).toBe(false);
    expect(normalized.peers[0]?.local_llms).toEqual([]);

    expect(buildFleetSharingTogglePayload({ local_llms: true })).toEqual({
      fleet_sharing: { local_llms: true },
      share_tailscale_local_llms: true,
    });
  });
});
