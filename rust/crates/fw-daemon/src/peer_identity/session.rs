//! A successful host-signed peer RPC bootstraps a proof-of-possession SVID.
//! The TLS reply carries only a public handle. Each subsequent Ed25519 signature
//! covers both the handle (in the key-id field) and the big-endian sequence (in
//! the nonce field). Neither can be stripped to turn it into a legacy request.
//! No bearer secret is created. Restart loses both maps and invalidates all grants.
use super::{PeerTrustStore, PeerVerifyError, ReplayCache, ReplayError, VerifiedPeerRequest};
use fw_core::{
    boot_clock::{BootClock, SystemBootClock},
    peer_envelope::{
        CanonicalRequest, KEY_ID_DIGEST_BYTES, NONCE_BYTES, PeerEnvelope, generate_nonce,
    },
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

pub(crate) const HEADER: &str = "X-Orbis-Svid";
pub(crate) const PREFIX: &str = "svid.";
const TTL_MS: u64 = 15 * 60 * 1000;
const RENEW_EARLY_MS: u64 = 30_000;
const WINDOW: usize = 2048;
const WORD: usize = u64::BITS as usize;
const MAX_PER_PEER: usize = 4;
const MAX_OUTBOUND_SESSIONS: usize = 64;

#[derive(Default)]
struct ReplayWindow {
    high: u128,
    bits: [u64; WINDOW / WORD],
}

impl ReplayWindow {
    // Bit zero is the high-water sequence. Never subtract in the wrong
    // direction or truncate an unbounded jump to a machine-sized index.
    fn record(&mut self, seq: u128) -> Result<(), ReplayError> {
        if seq > self.high {
            let shift = (seq - self.high).min(WINDOW as u128) as usize;
            let words = shift / WORD;
            let rem = shift % WORD;
            self.bits.copy_within(..WINDOW / WORD - words, words);
            self.bits[..words].fill(0);
            if rem != 0 {
                for i in (words..self.bits.len()).rev() {
                    self.bits[i] <<= rem;
                    if i > words {
                        self.bits[i] |= self.bits[i - 1] >> (WORD - rem);
                    }
                }
            }
            self.high = seq;
        }
        let age = self.high - seq;
        if age >= WINDOW as u128 {
            return Err(ReplayError::ReplayedNonce);
        }
        let index = age as usize;
        let mask = 1u64 << (index % WORD);
        let word = &mut self.bits[index / WORD];
        if *word & mask != 0 {
            return Err(ReplayError::ReplayedNonce);
        }
        *word |= mask;
        Ok(())
    }
}

struct PeerSessionSvid {
    receiver: String,
    id: String,
    minted_ms: u64,
    window: ReplayWindow,
}

struct Outbound {
    id: String,
    learned_ms: u64,
    last_used: u64,
    sequence: u128,
}

#[derive(Default)]
struct OutboundCache {
    tick: u64,
    entries: HashMap<(PathBuf, String), Outbound>,
}

impl OutboundCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn learn_at(&mut self, root: &Path, peer: &str, status: u16, head: &[u8], now: u64) {
        if status != 200 || now == 0 {
            return;
        }
        let Ok(head) = std::str::from_utf8(head) else {
            return;
        };
        let Some(id) = head
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case(HEADER))
            .map(|(_, value)| value.trim())
        else {
            return;
        };
        if key_id(id).is_none() {
            return;
        }
        let pair = (root.into(), peer.to_ascii_lowercase());
        if self.entries.get(&pair).is_some_and(|s| s.id == id) {
            return;
        }
        self.entries.retain(|_, s| fresh(s.learned_ms, now, TTL_MS));
        if !self.entries.contains_key(&pair) {
            while self.entries.len() >= MAX_OUTBOUND_SESSIONS {
                let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                self.entries.remove(&oldest);
            }
        }
        let tick = self.next_tick();
        self.entries.insert(
            pair,
            Outbound {
                id: id.into(),
                learned_ms: now,
                last_used: tick,
                sequence: 0,
            },
        );
    }

    fn forget(&mut self, root: &Path, peer: &str, rejected: &str) {
        let pair = (root.into(), peer.to_ascii_lowercase());
        if self.entries.get(&pair).is_some_and(|s| s.id == rejected) {
            self.entries.remove(&pair);
        }
    }

    fn next_at(
        &mut self,
        root: &Path,
        receiver: &str,
        key: &str,
        now: u64,
    ) -> Option<(String, [u8; NONCE_BYTES])> {
        let tick = self.next_tick();
        let s = self.entries.get_mut(&(root.into(), receiver.into()))?;
        if key_id(&s.id)? != key || !fresh(s.learned_ms, now, TTL_MS - RENEW_EARLY_MS) {
            return None;
        }
        s.sequence = s.sequence.checked_add(1)?;
        s.last_used = tick;
        Some((s.id.clone(), s.sequence.to_be_bytes()))
    }
}

type Sessions<T> = LazyLock<Mutex<HashMap<(PathBuf, String), T>>>;
static INBOUND: Sessions<Vec<PeerSessionSvid>> = LazyLock::new(Mutex::default);
static OUTBOUND: LazyLock<Mutex<OutboundCache>> = LazyLock::new(Mutex::default);

fn fresh(start: u64, now: u64, ttl: u64) -> bool {
    start != 0 && now.checked_sub(start).is_some_and(|age| age < ttl)
}

fn key_id(id: &str) -> Option<&str> {
    let (key, random) = id.strip_prefix(PREFIX)?.split_once('.')?;
    (key.len() == KEY_ID_DIGEST_BYTES * 2
        && random.len() == NONCE_BYTES * 2
        && key
            .bytes()
            .chain(random.bytes())
            .all(|b| b.is_ascii_hexdigit()))
    .then_some(key)
}

/// Called with the trust lock held. Even unpinning and then re-pinning
/// the same key must not resurrect an old session.
pub(crate) fn invalidate(root: &Path, peer: &str) {
    if let Ok(mut sessions) = INBOUND.lock() {
        sessions.remove(&(root.into(), peer.into()));
    }
}

pub(crate) fn mint(root: &Path, peer: &VerifiedPeerRequest, now_secs: u64) -> Option<String> {
    if peer.via_session {
        return None;
    }
    PeerTrustStore::with_active_key(root, &peer.sender_peer_id, &peer.key_id, now_secs, |_| {
        let mut sessions = INBOUND.lock().ok()?;
        let now = SystemBootClock.boot_ms();
        sessions.retain(|_, grants| {
            grants.retain(|s| fresh(s.minted_ms, now, TTL_MS));
            !grants.is_empty()
        });
        if now == 0 {
            return None;
        }
        let grants = sessions
            .entry((root.into(), peer.sender_peer_id.clone()))
            .or_default();
        grants.retain(|s| key_id(&s.id) == Some(peer.key_id.as_str()));
        while grants.len() >= MAX_PER_PEER {
            let oldest = grants
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.minted_ms)
                .map_or(0, |(i, _)| i);
            grants.remove(oldest);
        }
        let id = format!(
            "{PREFIX}{}.{}",
            peer.key_id,
            hex::encode(generate_nonce().ok()?)
        );
        grants.push(PeerSessionSvid {
            receiver: peer.receiver_peer_id.clone(),
            id: id.clone(),
            minted_ms: now,
            window: ReplayWindow::default(),
        });
        Some(id)
    })
    .ok()?
}

pub(crate) fn verify(
    root: &Path,
    local: &str,
    envelope: &PeerEnvelope,
    request: CanonicalRequest<'_>,
    now_secs: u64,
    skew_secs: u64,
) -> Result<VerifiedPeerRequest, PeerVerifyError> {
    use PeerVerifyError::InvalidSession;
    let key = key_id(&envelope.key_id).ok_or(InvalidSession)?;
    let peer = &envelope.sender_peer_id;
    ReplayCache::new(root.into(), skew_secs)
        .check_timestamp_fresh(envelope.timestamp_secs, now_secs)?;
    let public = PeerTrustStore::resolve_verification_key(root, peer, key, now_secs)?;
    super::domain::verify(envelope, request, local, &public)?;
    PeerTrustStore::with_active_key(root, peer, key, now_secs, |current| {
        if *current != public {
            return Err(InvalidSession);
        }
        let mut sessions = INBOUND.lock().map_err(|_| InvalidSession)?;
        let grants = sessions
            .get_mut(&(root.into(), peer.clone()))
            .ok_or(PeerVerifyError::UnknownSession)?;
        let now = SystemBootClock.boot_ms();
        grants.retain(|s| fresh(s.minted_ms, now, TTL_MS));
        let grant = grants
            .iter_mut()
            .find(|s| s.receiver == local && s.id == envelope.key_id)
            .ok_or(PeerVerifyError::UnknownSession)?;
        grant.window.record(u128::from_be_bytes(envelope.nonce))?;
        Ok(VerifiedPeerRequest {
            sender_peer_id: peer.clone(),
            receiver_peer_id: local.into(),
            key_id: key.into(),
            timestamp_secs: envelope.timestamp_secs,
            via_session: true,
        })
    })?
}

/// Do not discard a replacement session learned by a concurrent request.
pub(crate) fn forget(root: &Path, peer: &str, rejected: &str) {
    if let Ok(mut cache) = OUTBOUND.lock() {
        cache.forget(root, peer, rejected);
    }
}
pub(crate) fn learn(root: &Path, peer: &str, status: u16, head: &[u8]) {
    if let Ok(mut cache) = OUTBOUND.lock() {
        cache.learn_at(root, peer, status, head, SystemBootClock.boot_ms());
    }
}

pub(super) fn next(root: &Path, receiver: &str, key: &str) -> Option<(String, [u8; NONCE_BYTES])> {
    let mut cache = OUTBOUND.lock().ok()?;
    cache.next_at(root, receiver, key, SystemBootClock.boot_ms())
}

#[cfg(test)]
mod tests;
