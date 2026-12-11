// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "../../App";
import { createDefaultFleetSharingConfig, type FleetPeersResponse } from "../../daemonApi";
import { TailscalePairingCard, deriveTailscalePairingInfo } from "./index";

const TS_DOMAIN = ["ts", "net"].join(".");
const SAMPLE_SELF_DNS = `workstation.tail12345.${TS_DOMAIN}.`;
const SAMPLE_EXPECTED_URL = `https://workstation.tail12345.${TS_DOMAIN}/`;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function makeFleetPeersResponse(overrides?: Partial<FleetPeersResponse>): FleetPeersResponse {
  return {
    schema_version: 1,
    ok: true,
    share_tailscale_local_llms: true,
    legacy: false,
    fleet_sharing: createDefaultFleetSharingConfig(true),
    peers: [
      {
        host: "workstation",
        hostname: "workstation",
        dns: `workstation.tail12345.${TS_DOMAIN}`,
        dns_name: SAMPLE_SELF_DNS,
        os: "windows",
        online: true,
        ip: "100.64.0.10",
        tailscale_ips: ["100.64.0.10"],
        last_seen: null,
        is_self: true,
        local_llms: [],
      },
      {
        host: "phone-node",
        hostname: "phone-node",
        dns: `phone-node.tail12345.${TS_DOMAIN}`,
        dns_name: `phone-node.tail12345.${TS_DOMAIN}.`,
        os: "ios",
        online: false,
        ip: "100.64.0.15",
        tailscale_ips: ["100.64.0.15"],
        last_seen: null,
        is_self: false,
        local_llms: [],
      },
    ],
    ...overrides,
  };
}

describe("TailscalePairingCard & App Fleet view mount", () => {
  it("derives connected local Tailscale status and HTTPS MagicDNS pairing URL from self peer", () => {
    const info = deriveTailscalePairingInfo(makeFleetPeersResponse());
    expect(info).toEqual({
      status: "connected",
      pairingUrl: SAMPLE_EXPECTED_URL,
      deviceLabel: "workstation",
      selfIp: "100.64.0.10",
      peerCount: 2,
      onlinePeerCount: 1,
    });
  });

  it("falls back to configured MagicDNS hosts when no self peer is discovered", () => {
    const info = deriveTailscalePairingInfo(null, `laptop.tail999.${TS_DOMAIN}, ignored-host`);
    expect(info.status).toBe("configured");
    expect(info.pairingUrl).toBe(`https://laptop.tail999.${TS_DOMAIN}/`);
    expect(info.peerCount).toBe(0);
  });

  it("renders local Tailscale status and interactive TailscaleQrCard", () => {
    render(<TailscalePairingCard initialData={makeFleetPeersResponse()} />);

    expect(screen.getByTestId("tailscale-pairing-status").textContent).toBe("Tailscale Connected");
    expect(screen.getByTestId("tailscale-qr-card")).toBeTruthy();
    expect(screen.getByTestId("tailscale-qr-svg")).toBeTruthy();
    expect(screen.getByTestId("tailscale-qr-url").textContent).toBe(SAMPLE_EXPECTED_URL);

    // Inline editing remains enabled for custom MagicDNS URLs.
    const input = screen.getByTestId("tailscale-qr-input") as HTMLInputElement;
    fireEvent.change(input, { target: { value: `https://studio.tail777.${TS_DOMAIN}/pair` } });
    expect(screen.getByTestId("tailscale-qr-url").textContent).toBe(
      `https://studio.tail777.${TS_DOMAIN}/pair`,
    );
  });

  it("mounts TailscaleQrCard inside the Fleet (updates) view in App", () => {
    const { container } = render(<App initialView="updates" />);
    expect(container.innerHTML).toContain("Tailscale Status &amp; Mobile Pairing");
    expect(screen.getByTestId("tailscale-pairing-section")).toBeTruthy();
    expect(screen.getByTestId("tailscale-qr-card")).toBeTruthy();
  });
});
