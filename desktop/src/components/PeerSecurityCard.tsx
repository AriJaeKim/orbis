// This computer's signing key, pinned peer keys and signature enforcement.
// Everything shown comes from the last successful read; a failed read shows nothing.
import { useCallback, useEffect, useId, useRef, useState, type FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../api";
import { V1_ROUTES } from "../generated/v1-client";
import type { PeerVerifyMode } from "../generated/v1-contract";
import { isObj } from "../daemonValues";

const PUBLIC_KEY_HEX = /^[0-9a-fA-F]{64}$/;
const MAX_OVERLAP_SECS = 24 * 60 * 60;
const MS_PER_SEC = 1000;
const KEY_STATES = ["active", "retiring", "revoked"];

export interface PeerHostIdentity {
  peer_id: string;
  active_key_id: string;
  public_key_hex: string;
  staged_key_id?: string | null;
  staged_public_key_hex?: string | null;
}

export interface PeerKey {
  key_id: string;
  public_key_hex: string;
  state: "active" | "retiring" | "revoked";
  valid_until_secs: number | null;
}

export interface TrustedPeer {
  peer_id: string;
  label: string | null;
  revoked: boolean;
  keys: PeerKey[];
}

export interface PeerFailure {
  at_secs: number;
  code: string;
  reason: string;
  method: string;
  path: string;
  mode: string;
}

export interface PeerIdentitySnapshot {
  mode: PeerVerifyMode;
  identity: PeerHostIdentity | null;
  trusted_peers: TrustedPeer[];
  recent_failures: PeerFailure[];
}

export type PeerSecurityRequest = (url: string, method?: "POST" | "PATCH", body?: unknown) => Promise<unknown>;

export interface PeerSecurityCardProps {
  request?: PeerSecurityRequest;
  confirmAction?: (message: string) => boolean;
}

const strings = (raw: Record<string, unknown>, keys: string[]) => keys.every((key) => typeof raw[key] === "string");

const isPublicKey = (raw: unknown) => typeof raw === "string" && PUBLIC_KEY_HEX.test(raw);

function isKey(raw: unknown): boolean {
  return isObj(raw) && typeof raw.key_id === "string" && isPublicKey(raw.public_key_hex) &&
    KEY_STATES.includes(raw.state as string) && (raw.valid_until_secs == null || typeof raw.valid_until_secs === "number");
}

// The staged key ID and public key are both present or both absent.
function isIdentity(raw: unknown): boolean {
  return isObj(raw) && strings(raw, ["peer_id", "active_key_id"]) && isPublicKey(raw.public_key_hex) &&
    ((raw.staged_key_id == null && raw.staged_public_key_hex == null) ||
      (typeof raw.staged_key_id === "string" && isPublicKey(raw.staged_public_key_hex)));
}

function isPeer(raw: unknown): boolean {
  return isObj(raw) && typeof raw.peer_id === "string" && typeof raw.revoked === "boolean" &&
    (raw.label == null || typeof raw.label === "string") && Array.isArray(raw.keys) && raw.keys.every(isKey);
}

export function parsePeerIdentity(raw: unknown): PeerIdentitySnapshot {
  if (
    !isObj(raw) || (raw.mode !== "observe" && raw.mode !== "require") ||
    !(raw.identity === null || isIdentity(raw.identity)) ||
    !Array.isArray(raw.trusted_peers) || !raw.trusted_peers.every(isPeer) ||
    !Array.isArray(raw.recent_failures) || !raw.recent_failures.every(
      (f) => isObj(f) && typeof f.at_secs === "number" && strings(f, ["code", "reason", "method", "path", "mode"]),
    )
  ) {
    throw new Error("invalid_peer_identity_reply");
  }
  return raw as unknown as PeerIdentitySnapshot;
}

async function daemonRequest(url: string, method?: "POST" | "PATCH", body?: unknown): Promise<unknown> {
  if (isLiveTauri()) {
    return invoke("daemon_panel_request", { request: { route: url, method: method ?? "GET", body } });
  }
  const res = await fetch(url, {
    method: method ?? "GET",
    credentials: "same-origin",
    cache: "no-store",
    redirect: "error",
    headers: { Accept: "application/json", ...(method ? { "Content-Type": "application/json" } : {}) },
    ...(method ? { body: JSON.stringify(body) } : {}),
  });
  const reply: unknown = await res.json().catch(() => null);
  if (!res.ok) {
    const error = isObj(reply) ? reply.error : null;
    const code = isObj(error) ? error.code : error;
    throw new Error(typeof code === "string" ? code : `HTTP ${res.status}`);
  }
  return reply;
}

export function peerKeyStatus(peer: TrustedPeer, key: PeerKey, nowSecs: number): string {
  if (peer.revoked || key.state === "revoked") return "revoked";
  // valid_until_secs is exclusive, and a retiring key without one is not known to be accepted.
  if (key.state === "retiring") {
    if (key.valid_until_secs == null) return "retiring (expiry unknown)";
    if (key.valid_until_secs <= nowSecs) return "expired";
  }
  return key.state;
}

// The daemon lowercases peer IDs and public keys.
const findPeer = (view: PeerIdentitySnapshot, peerId: string) =>
  view.trusted_peers.find((peer) => peer.peer_id === peerId.toLowerCase());
const hasActiveKey = (view: PeerIdentitySnapshot, peerId: string, hex: string) => {
  const peer = findPeer(view, peerId);
  return !!peer && !peer.revoked &&
    peer.keys.some((key) => key.state === "active" && key.public_key_hex.toLowerCase() === hex.toLowerCase());
};

type Confirms = (view: PeerIdentitySnapshot) => boolean;

const formatTime = (secs: number) => new Date(secs * MS_PER_SEC).toLocaleString();
const wrap = { overflowWrap: "anywhere" } as const;

export function PeerSecurityCard(props: PeerSecurityCardProps) {
  const { request = daemonRequest, confirmAction = (message: string) => window.confirm(message) } = props;
  const [open, setOpen] = useState(false);
  const [view, setView] = useState<PeerIdentitySnapshot | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const inFlight = useRef(false);
  const bodyId = useId();
  const openRef = useRef(false);
  // Only the newest read may update the card. Closing or unmounting invalidates all of them.
  const loadGen = useRef(0);
  // eslint-disable-next-line no-restricted-syntax -- unmount must invalidate reads that are still in flight
  useEffect(() => () => {
    openRef.current = false;
    loadGen.current += 1;
  }, []);

  // Resolves to what this read returned, even when a newer read has replaced it on screen.
  const load = useCallback(async (): Promise<PeerIdentitySnapshot | null> => {
    const gen = ++loadGen.current;
    setLoading(true);
    let next: PeerIdentitySnapshot | null = null;
    try {
      next = parsePeerIdentity(await request(V1_ROUTES.getPeersIdentity));
    } catch {
      next = null;
    }
    if (gen === loadGen.current) {
      setView(next);
      setLoading(false);
    }
    return next;
  }, [request]);

  const toggleOpen = () => {
    openRef.current = !open;
    setOpen(!open);
    setNotice("");
    if (!open) {
      void load();
      return;
    }
    loadGen.current += 1;
    setView(null);
    setLoading(false);
  };

  // Success is reported only when a read made after the change shows it.
  const change = async (
    url: string, method: "POST" | "PATCH", body: unknown, done: string, confirms: Confirms,
  ): Promise<boolean> => {
    if (inFlight.current) return false;
    inFlight.current = true;
    setBusy(true);
    setNotice("Saving…");
    let sent = false;
    let confirmed = false;
    try {
      try {
        await request(url, method, body);
        sent = true;
      } catch (err) {
        setNotice(`Change not confirmed: ${err instanceof Error ? err.message : "request failed"}`);
      }
      // A closed card reads again when it is next opened.
      if (openRef.current) {
        const reading = load();
        const gen = loadGen.current;
        const after = await reading;
        // A close, reopen or newer read supersedes this one, so it reports nothing.
        if (gen !== loadGen.current) {
          setNotice((current) => (current === "Saving…" ? "" : current));
        } else if (sent) {
          confirmed = !!after && confirms(after);
          setNotice(confirmed ? done : after
            ? "Change not confirmed: the daemon's state does not show it."
            : "Change sent, but reading it back failed. Do not assume it applied.");
        }
      }
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
    return confirmed;
  };

  const host = (action: "init" | "stage" | "activate" | "discard", confirms: Confirms, peerId: string | null = null) =>
    change(V1_ROUTES.postPeersIdentityHost, "POST", { action, peer_id: peerId }, `Host key ${action} done.`, confirms);

  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setNotice("Public key copied.");
    } catch {
      setNotice("Copy failed. Select the key and copy it manually.");
    }
  };

  const setMode = (mode: PeerVerifyMode) => {
    if (mode === "require" && !confirmAction("Require signatures? Unsigned or unverified peer requests will be rejected.")) return;
    void change(V1_ROUTES.patchToggles, "PATCH", { peer_verify_mode: mode }, `Verification mode set to ${mode}.`,
      (after) => after.mode === mode);
  };

  const revoke = (peerId: string, keyId: string | null) => {
    const target = keyId ? `key ${keyId} of ${peerId}` : `peer ${peerId} and all of its keys`;
    if (!confirmAction(`Revoke ${target}? This takes effect immediately.`)) return;
    void change(V1_ROUTES.postPeersIdentityRevoke, "POST", { peer_id: peerId, key_id: keyId }, `Revoked ${target}.`,
      (after) => {
        const peer = findPeer(after, peerId);
        return !!peer && (peer.revoked || peer.keys.some((key) => key.key_id === keyId && key.state === "revoked"));
      });
  };

  const submit = (event: FormEvent<HTMLFormElement>, send: (field: (name: string) => string) => Promise<boolean>) => {
    event.preventDefault();
    const form = event.currentTarget;
    const data = new FormData(form);
    void send((name) => String(data.get(name) ?? "").trim()).then((ok) => { if (ok) form.reset(); });
  };

  const identity = view?.identity ?? null;
  const nowSecs = Date.now() / MS_PER_SEC;
  const livePeers = view?.trusted_peers.filter((peer) => !peer.revoked) ?? [];

  return (
    <section aria-label="Peer security">
      <button type="button" className="fms-reset-btn" aria-expanded={open} aria-controls={bodyId} onClick={toggleOpen}>
        Peer security
      </button>
      {open && (
        <div id={bodyId} className="fms-card-body">
          <p role="status" className="fms-note">{notice}</p>
          {!view && (
            <div className="banner error">
              {loading ? "Loading peer security…" : isLiveTauri()
                ? "Peer identity is unavailable in this desktop window. Open the Orbis web dashboard on this computer."
                : "Peer identity is unavailable. No key or peer is shown as trusted."}
              {!loading && <button type="button" className="fms-reset-btn" onClick={() => void load()}>Retry</button>}
            </div>
          )}
          {view && (
            <>
              <h3>This computer</h3>
              {identity ? (
                <>
                  <dl className="mono" style={wrap}>
                    <dt>Peer ID</dt><dd>{identity.peer_id}</dd>
                    <dt>Active key ID</dt><dd>{identity.active_key_id}</dd>
                    <dt>Public key</dt><dd>{identity.public_key_hex}</dd>
                  </dl>
                  <button type="button" className="fms-reset-btn" onClick={() => void copy(identity.public_key_hex)}>Copy public key</button>
                  {identity.staged_key_id && identity.staged_public_key_hex ? (
                    <>
                      <p className="mono" style={wrap}>Staged key {identity.staged_key_id}: {identity.staged_public_key_hex}</p>
                      <button type="button" className="fms-reset-btn" onClick={() => void copy(identity.staged_public_key_hex!)}>Copy staged key</button>
                      <button type="button" className="fms-reset-btn" disabled={busy} onClick={() => {
                        if (confirmAction("Activate the staged host key? Peers that have not pinned it will fail to verify this computer.")) {
                          void host("activate", (after) => after.identity?.active_key_id === identity.staged_key_id);
                        }
                      }}>Activate staged key</button>
                      <button type="button" className="fms-reset-btn" disabled={busy} onClick={() => {
                        if (confirmAction("Discard the staged host key?")) {
                          // Activation also clears the staged key, so the active key must be unchanged.
                          void host("discard", (after) => !!after.identity && after.identity.staged_key_id == null && after.identity.staged_public_key_hex == null &&
                            after.identity.active_key_id === identity.active_key_id &&
                            after.identity.public_key_hex === identity.public_key_hex);
                        }
                      }}>Discard staged key</button>
                    </>
                  ) : (
                    <button type="button" className="fms-reset-btn" disabled={busy} onClick={() => void host("stage", (after) => !!after.identity?.staged_key_id)}>Stage new host key</button>
                  )}
                </>
              ) : (
                <form onSubmit={(e) => submit(e, (field) => host("init",
                  (after) => after.identity?.peer_id === field("peer_id").toLowerCase(), field("peer_id")))}>
                  <p className="fms-note">No host key yet.</p>
                  <label>This computer's private DNS name <input name="peer_id" required /></label>
                  <button type="submit" className="fms-reset-btn" disabled={busy}>Initialize host key</button>
                </form>
              )}

              <h3>Signature verification</h3>
              <label>
                <input type="checkbox" role="switch" checked={view.mode === "require"} disabled={busy}
                  onChange={(e) => setMode(e.target.checked ? "require" : "observe")} />
                Require valid peer signatures
              </label>
              <p className="fms-note">
                {view.mode === "require"
                  ? "Mode: require. Requests that fail verification are rejected."
                  : "Mode: observe. Failures are logged and the request is still served."}
              </p>
              <h4>Recent failures</h4>
              {view.recent_failures.length === 0 ? (
                <p className="fms-note">None recorded since the daemon started.</p>
              ) : (
                <ul aria-label="Recent verification failures" style={wrap}>
                  {[...view.recent_failures].reverse().map((failure, index) => (
                    <li key={index}>
                      {formatTime(failure.at_secs)} · {failure.code} · {failure.method} {failure.path} · {failure.mode} · {failure.reason}
                    </li>
                  ))}
                </ul>
              )}

              <h3>Trusted peers</h3>
              {view.trusted_peers.length === 0 && <p className="fms-note">No peer keys pinned.</p>}
              {view.trusted_peers.map((peer) => (
                <div key={peer.peer_id} style={wrap}>
                  <strong>{peer.label ? `${peer.label} (${peer.peer_id})` : peer.peer_id}</strong>
                  {peer.revoked ? <span> · revoked</span> : (
                    <button type="button" className="fms-reset-btn" disabled={busy} aria-label={`Revoke peer ${peer.peer_id}`}
                      onClick={() => revoke(peer.peer_id, null)}>Revoke peer</button>
                  )}
                  <ul>
                    {peer.keys.map((key) => {
                      const status = peerKeyStatus(peer, key, nowSecs);
                      return (
                        <li key={key.key_id} className="mono">
                          {key.key_id} · {status}
                          {key.valid_until_secs != null && ` · valid until ${formatTime(key.valid_until_secs)} (valid_until_secs ${key.valid_until_secs})`}
                          {` · ${key.public_key_hex}`}
                          {status !== "revoked" && (
                            <button type="button" className="fms-reset-btn" disabled={busy}
                              aria-label={`Revoke key ${key.key_id} of ${peer.peer_id}`}
                              onClick={() => revoke(peer.peer_id, key.key_id)}>Revoke key</button>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                </div>
              ))}

              <form aria-label="Pin peer key" onSubmit={(e) => submit(e, (field) => change(
                V1_ROUTES.postPeersIdentityPin, "POST",
                {
                  peer_id: field("peer_id"), label: field("label") || null,
                  public_key_hex: field("public_key_hex"), key_id: field("key_id") || null,
                },
                "Peer key pinned.",
                (after) => hasActiveKey(after, field("peer_id"), field("public_key_hex")),
              ))}>
                <h4>Pin new peer key</h4>
                <label>Peer ID <input name="peer_id" required /></label>
                <label>Label <input name="label" /></label>
                <label>Public key (64 hex) <input name="public_key_hex" required pattern={PUBLIC_KEY_HEX.source.slice(1, -1)} /></label>
                <label>Key ID (optional) <input name="key_id" /></label>
                <button type="submit" className="fms-reset-btn" disabled={busy}>Pin key</button>
              </form>

              {livePeers.length > 0 && (
                <form aria-label="Rotate peer key" onSubmit={(e) => submit(e, (field) => change(
                  V1_ROUTES.postPeersIdentityRotate, "POST",
                  {
                    peer_id: field("peer_id"), new_public_key_hex: field("new_public_key_hex"),
                    new_key_id: field("new_key_id") || null,
                    overlap_secs: field("overlap_secs") ? Number(field("overlap_secs")) : null,
                  },
                  "Peer key rotated.",
                  (after) => hasActiveKey(after, field("peer_id"), field("new_public_key_hex")),
                ))}>
                  <h4>Rotate peer key</h4>
                  <label>Peer <select name="peer_id">
                    {livePeers.map((peer) => <option key={peer.peer_id} value={peer.peer_id}>{peer.peer_id}</option>)}
                  </select></label>
                  <label>New public key (64 hex) <input name="new_public_key_hex" required pattern={PUBLIC_KEY_HEX.source.slice(1, -1)} /></label>
                  <label>New key ID (optional) <input name="new_key_id" /></label>
                  <label>Overlap seconds (optional) <input name="overlap_secs" type="number" min={0} max={MAX_OVERLAP_SECS} /></label>
                  <button type="submit" className="fms-reset-btn" disabled={busy}>Rotate key</button>
                </form>
              )}
              <button type="button" className="fms-reset-btn" disabled={busy || loading} onClick={() => void load()}>Refresh</button>
            </>
          )}
        </div>
      )}
    </section>
  );
}
