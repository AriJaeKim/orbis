// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../generated/v1-client";
import { parsePeerIdentity, PeerSecurityCard, peerKeyStatus, type PeerIdentitySnapshot, type TrustedPeer } from "./PeerSecurityCard";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const HEX = "ab".repeat(32);
const OTHER_HEX = "cd".repeat(32);

function snapshot(overrides: Partial<PeerIdentitySnapshot> = {}): PeerIdentitySnapshot {
  return {
    mode: "observe",
    identity: { peer_id: "desk.example", active_key_id: "key-host", public_key_hex: HEX },
    trusted_peers: [{
      peer_id: "laptop.example", label: "<img src=x>", revoked: false,
      keys: [{ key_id: "key-peer", public_key_hex: OTHER_HEX, state: "active", valid_until_secs: null }],
    }],
    recent_failures: [{ at_secs: 1_760_000_000, code: "peer_signature_missing", reason: "request is unsigned", method: "GET", path: V1_ROUTES.getPeers, mode: "observe" }],
    ...overrides,
  };
}

async function open(view: unknown = snapshot(), confirmed = true) {
  const request = vi.fn(async (_url: string, method?: string, _body?: unknown) => (method ? {} : view));
  const confirmAction = vi.fn(() => confirmed);
  render(<PeerSecurityCard request={request} confirmAction={confirmAction} />);
  await click("Peer security");
  return { request, confirmAction };
}

async function click(name: string) {
  await act(async () => { fireEvent.click(screen.getByRole("button", { name })); });
}

const sent = (request: { mock: { calls: unknown[][] } }) => request.mock.calls.filter((call) => call[1]);

function fill(form: HTMLElement, label: RegExp, value: string) {
  fireEvent.change(within(form).getByLabelText(label), { target: { value } });
}

describe("PeerSecurityCard", () => {
  it("shows host identity, peers and failures as text, and copies the public key", async () => {
    const writeText = vi.fn(async () => undefined);
    vi.stubGlobal("navigator", { clipboard: { writeText } });
    await open();
    expect(screen.getByText("desk.example")).toBeTruthy();
    expect(screen.getByText("key-host")).toBeTruthy();
    expect(screen.getByText("<img src=x> (laptop.example)")).toBeTruthy();
    expect(document.querySelector("img")).toBeNull();
    expect(screen.getByRole("list", { name: "Recent verification failures" }).textContent).toContain("peer_signature_missing");
    await click("Copy public key");
    expect(writeText).toHaveBeenCalledWith(HEX);
  });

  it.each([
    ["a failed read", null],
    ["a missing mode", { identity: null, trusted_peers: [], recent_failures: [] }],
    ["an unknown key state", snapshot({ trusted_peers: [{ peer_id: "p", label: null, revoked: false,
      keys: [{ key_id: "k", public_key_hex: HEX, state: "unknown" as never, valid_until_secs: null }] }] })],
  ])("shows nothing as trusted after %s", async (_name, view) => {
    await open(view);
    expect(screen.getByText(/Peer identity is unavailable/)).toBeTruthy();
    expect(screen.queryByText("Trusted peers")).toBeNull();
    expect(screen.queryByRole("switch")).toBeNull();
  });

  it("initializes, stages and activates the host key", async () => {
    const empty = await open(snapshot({ identity: null }));
    fireEvent.change(screen.getByLabelText(/private DNS name/), { target: { value: "desk.example" } });
    await click("Initialize host key");
    expect(sent(empty.request)[0]).toEqual([V1_ROUTES.postPeersIdentityHost, "POST", { action: "init", peer_id: "desk.example" }]);
    cleanup();

    const ready = await open();
    await click("Stage new host key");
    expect(sent(ready.request)[0][2]).toEqual({ action: "stage", peer_id: null });
    cleanup();

    const staged = await open(snapshot({ identity: {
      peer_id: "desk.example", active_key_id: "key-host", public_key_hex: HEX,
      staged_key_id: "key-next", staged_public_key_hex: OTHER_HEX,
    } }));
    await click("Activate staged key");
    expect(staged.confirmAction).toHaveBeenCalled();
    expect(sent(staged.request)[0][2]).toEqual({ action: "activate", peer_id: null });
  });

  it("does not revoke without confirmation", async () => {
    const { request, confirmAction } = await open(snapshot(), false);
    await click("Revoke peer laptop.example");
    await click("Revoke key key-peer of laptop.example");
    expect(confirmAction).toHaveBeenCalledTimes(2);
    expect(sent(request)).toEqual([]);
  });

  it("revokes a key or a whole peer after confirmation", async () => {
    const { request } = await open();
    await click("Revoke key key-peer of laptop.example");
    await click("Revoke peer laptop.example");
    expect(sent(request).map((call) => [call[0], call[2]])).toEqual([
      [V1_ROUTES.postPeersIdentityRevoke, { peer_id: "laptop.example", key_id: "key-peer" }],
      [V1_ROUTES.postPeersIdentityRevoke, { peer_id: "laptop.example", key_id: null }],
    ]);
  });

  it("pins and rotates peer keys", async () => {
    const { request } = await open();
    const pin = screen.getByRole("form", { name: "Pin peer key" });
    fill(pin, /^Peer ID/, "new.example");
    fill(pin, /Public key/, HEX);
    await click("Pin key");
    const rotate = screen.getByRole("form", { name: "Rotate peer key" });
    fill(rotate, /New public key/, HEX);
    fill(rotate, /Overlap/, "60");
    await click("Rotate key");
    expect(sent(request)).toEqual([
      [V1_ROUTES.postPeersIdentityPin, "POST", { peer_id: "new.example", label: null, public_key_hex: HEX, key_id: null }],
      [V1_ROUTES.postPeersIdentityRotate, "POST", { peer_id: "laptop.example", new_public_key_hex: HEX, new_key_id: null, overlap_secs: 60 }],
    ]);
  });

  it("patches the verification mode, confirming before require", async () => {
    const declined = await open(snapshot(), false);
    await act(async () => { fireEvent.click(screen.getByRole("switch")); });
    expect(sent(declined.request)).toEqual([]);
    cleanup();

    const { request } = await open();
    await act(async () => { fireEvent.click(screen.getByRole("switch")); });
    expect(sent(request)[0]).toEqual([V1_ROUTES.patchToggles, "PATCH", { peer_verify_mode: "require" }]);
    // The mode shown is the daemon's reread value, not the click.
    expect(screen.getByRole<HTMLInputElement>("switch").checked).toBe(false);
  });

  it("reports the daemon error code from the default transport", async () => {
    const fetch = vi.fn(async (_url: string, init: RequestInit) => init.method === "GET"
      ? new Response(JSON.stringify(snapshot()))
      : new Response(JSON.stringify({ error: { code: "rotation_already_staged" } }), { status: 409 }));
    vi.stubGlobal("fetch", fetch);
    render(<PeerSecurityCard />);
    await click("Peer security");
    await click("Stage new host key");
    expect(screen.getByRole("status").textContent).toBe("Change not confirmed: rotation_already_staged");
  });

  it.each([
    ["a short public key", { public_key_hex: "ab" }],
    ["a non-hex public key", { public_key_hex: "z".repeat(64) }],
    ["a non-string staged key ID", { staged_key_id: 7, staged_public_key_hex: OTHER_HEX }],
    ["a non-string staged public key", { staged_key_id: "key-next", staged_public_key_hex: {} }],
    ["half a staged key", { staged_key_id: "key-next" }],
  ])("rejects an identity with %s", async (_name, bad) => {
    await open(snapshot({ identity: { ...snapshot().identity!, ...bad } as never }));
    expect(screen.getByText(/Peer identity is unavailable/)).toBeTruthy();
    expect(screen.queryByText("Trusted peers")).toBeNull();
  });

  it("rejects a pinned key that is not 64 hex", () => {
    const bad = snapshot();
    bad.trusted_peers[0].keys[0].public_key_hex = "ab";
    expect(() => parsePeerIdentity(bad)).toThrow();
  });

  it("ignores an older read that finishes after a newer one", async () => {
    const reads: ((view: unknown) => void)[] = [];
    render(<PeerSecurityCard request={() => new Promise((resolve) => reads.push(resolve))} />);
    await click("Peer security");
    await click("Peer security");
    await click("Peer security");
    await act(async () => reads[0](snapshot()));
    expect(screen.getByText("Loading peer security…")).toBeTruthy();
    expect(screen.queryByText("desk.example")).toBeNull();

    await click("Peer security");
    await click("Peer security");
    await act(async () => reads[2](snapshot({ trusted_peers: [] })));
    await act(async () => reads[1](snapshot()));
    expect(screen.getByText("No peer keys pinned.")).toBeTruthy();
  });

  it("does not show the previous snapshot while reopening or after a failed reload", async () => {
    let view: unknown = snapshot();
    render(<PeerSecurityCard request={async () => view} />);
    await click("Peer security");
    await click("Peer security");
    view = null;
    await click("Peer security");
    expect(screen.queryByText("desk.example")).toBeNull();
    expect(screen.getByText(/Peer identity is unavailable/)).toBeTruthy();
  });

  it.each([
    ["the readback shows it", snapshot({ mode: "require" }), "Verification mode set to require."],
    ["the readback contradicts it", snapshot(), "Change not confirmed: the daemon's state does not show it."],
    ["the readback fails", null, "Change sent, but reading it back failed. Do not assume it applied."],
  ])("reports the result only after the readback: %s", async (_name, after, expected) => {
    let finish: (view: unknown) => void = () => undefined;
    let reads = 0;
    render(<PeerSecurityCard confirmAction={() => true} request={async (_url, method) => {
      if (method) return {};
      return reads++ === 0 ? snapshot() : new Promise((resolve) => { finish = resolve; });
    }} />);
    await click("Peer security");
    await act(async () => { fireEvent.click(screen.getByRole("switch")); });
    expect(screen.getByRole("status").textContent).toBe("Saving…");
    await act(async () => finish(after));
    expect(screen.getByRole("status").textContent).toBe(expected);
  });

  it.each(["Activate staged key", "Discard staged key"])("sends nothing when %s is declined", async (name) => {
    const { request, confirmAction } = await open(snapshot({ identity: {
      ...snapshot().identity!, staged_key_id: "key-next", staged_public_key_hex: OTHER_HEX,
    } }), false);
    await click(name);
    expect(confirmAction).toHaveBeenCalledOnce();
    expect(sent(request)).toEqual([]);
  });

  it.each([
    ["a confirming", snapshot({ mode: "require" })],
    ["a contradicting", snapshot()],
    ["a failed", null],
  ])("writes no banner after %s readback superseded by reopening", async (_name, stale) => {
    let finish: (view: unknown) => void = () => undefined;
    let reads = 0;
    render(<PeerSecurityCard confirmAction={() => true} request={async (_url, method) => {
      if (method) return {};
      return ++reads === 2 ? new Promise((resolve) => { finish = resolve; }) : snapshot();
    }} />);
    await click("Peer security");
    await act(async () => { fireEvent.click(screen.getByRole("switch")); });
    await click("Peer security");
    await click("Peer security");
    await act(async () => finish(stale));
    expect(screen.getByRole("status").textContent).toBe("");
    expect(screen.getByRole<HTMLInputElement>("switch").checked).toBe(false);
  });

  it.each([
    ["was discarded", { active_key_id: "key-host", public_key_hex: HEX }, "Host key discard done."],
    ["still has public bytes", { active_key_id: "key-host", public_key_hex: HEX, staged_key_id: "", staged_public_key_hex: OTHER_HEX },
      "Change not confirmed: the daemon's state does not show it."],
    ["was activated instead", { active_key_id: "key-next", public_key_hex: OTHER_HEX },
      "Change not confirmed: the daemon's state does not show it."],
  ])("confirms a discard only if the staged key %s", async (_name, active, expected) => {
    const identity = { ...snapshot().identity!, staged_key_id: "key-next", staged_public_key_hex: OTHER_HEX };
    let changed = false;
    render(<PeerSecurityCard confirmAction={() => true} request={async (_url, method) => {
      if (method) { changed = true; return {}; }
      return snapshot({ identity: changed ? { peer_id: "desk.example", ...active } : identity });
    }} />);
    await click("Peer security");
    await click("Discard staged key");
    expect(screen.getByRole("status").textContent).toBe(expected);
  });

  it("never reports revoked or expired keys as active", () => {
    const peer: TrustedPeer = { peer_id: "p", label: null, revoked: false, keys: [] };
    const key = { key_id: "k", public_key_hex: HEX, state: "retiring" as const, valid_until_secs: 100 };
    expect(peerKeyStatus(peer, key, 99)).toBe("retiring");
    expect(peerKeyStatus(peer, key, 100)).toBe("expired");
    expect(peerKeyStatus(peer, { ...key, valid_until_secs: null }, 1)).toBe("retiring (expiry unknown)");
    expect(peerKeyStatus({ ...peer, revoked: true }, { ...key, state: "active" as never }, 1)).toBe("revoked");
    expect(() => parsePeerIdentity({ ...snapshot(), mode: "unknown" })).toThrow();
  });
});
