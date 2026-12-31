//! Third vote for a group that cannot reach one member.
//!
//! The witness is one object per group, changed only by compare-and-swap. It
//! holds the whole lease, so a takeover also learns every launch the old owner
//! reserved while cut off. Healthy groups never contact it.
//!
//! R2 and GitHub are alternatives, not failovers for each other. Two stores
//! could each elect a different owner, so a lease names the one store it uses.
use super::{Fence, Lease, MAX_BYTES, MS_PER_SEC, State, TTL_SECS, WITNESS_MAX_GAP_MS, WitnessSeen};
use crate::toggles::{LEASE_LEADER, ToggleStore};
use crate::{
    browser_url_policy::resolve_public_addrs_with_deadline, preview_routes::fetch::DeadlineTcpStream,
};
use aws_lc_rs::hmac;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    io::{Read, Write},
    net::TcpStream,
    sync::Arc,
    time::{Duration, Instant},
};
use url::{Position, Url};
use zeroize::Zeroizing;

/// Covers DNS and every round trip of one read or swap.
const CALL_TIMEOUT: Duration = Duration::from_secs(4);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HEAD_BYTES: usize = 32 * 1024;
const MAX_HEADERS: usize = 64;
/// `1xx` replies accepted before the real one.
const MAX_INTERIM_REPLIES: usize = 8;
/// JSON escaping and API wrapping need room beyond the lease itself.
const MAX_REPLY_BYTES: usize = 2 * MAX_BYTES + MAX_HEAD_BYTES;
/// R2 rejects signatures whose time is further off than 15 minutes.
const MAX_SIGNING_SKEW: TimeDelta = TimeDelta::minutes(5);
const GITHUB_API: &str = "https://api.github.com";
const LEASE_PATH: &str = "lease.json";
/// Wait after a failed attempt to write the first record of a healthy group.
const RECORD_RETRY_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WitnessError {
    Unreachable,
    Refused(u16),
    InvalidReply,
}
type Result<T> = std::result::Result<T, WitnessError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Record {
    /// Changes on every write.
    pub(super) tag: String,
    pub(super) body: Vec<u8>,
}

pub(super) trait WitnessClient: Send + Sync {
    /// Same on every member that uses the same store. Contains no secret.
    fn id(&self) -> &str;
    fn read(&self, cluster: &str) -> Result<Option<Record>>;
    /// `Ok(false)` when the record is no longer `expected`. `None` means absent.
    /// After an error the write may still have happened.
    fn swap(&self, cluster: &str, expected: Option<&str>, body: &[u8]) -> Result<bool>;
}

/// Same name on every member. Does not reveal the node IDs.
pub(super) fn cluster(members: &BTreeSet<String>) -> String {
    let mut hash = Sha256::new();
    for id in members {
        hash.update(id);
        hash.update([0]);
    }
    hex::encode(&hash.finalize()[..16])
}

/// A record written by another group or another version is not a vote.
pub(super) fn lease(record: &Record, next: &Lease) -> Option<Lease> {
    let lease: Lease = serde_json::from_slice(&record.body).ok()?;
    (lease.valid() && lease.members == next.members && lease.witness == next.witness).then_some(lease)
}

/// Written where no record exists, so that a wait has a tag that a later write or
/// deletion ends for good. It gives nobody authority.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Placeholder {
    /// Random. R2 derives the tag from the content, so equal bodies would share one.
    wait_id: String,
}

fn is_placeholder(record: &Record) -> bool {
    serde_json::from_slice::<Placeholder>(&record.body).is_ok_and(|p| super::valid_id(&p.wait_id))
}

impl Fence {
    /// Asks the witness to let `next` replace whatever it holds. A vote this node
    /// cannot confirm is no vote. The caller has started its own window already.
    pub(super) fn vote(
        &self, state: &State, mut next: Lease, before_write: impl FnOnce(),
        check_claim: impl FnOnce() -> Option<()>,
    ) -> Option<Lease> {
        let store = self.witness.as_ref().filter(|w| Some(w.id()) == next.witness.as_deref())?;
        let old = state.local.lease.as_ref()?;
        if old.witness != next.witness {
            return None;
        }
        let me = &state.local.node_id;
        let failed = |e| eprintln!("fw-daemon: failover witness unavailable: {e:?}");
        let group = cluster(&next.members);
        let record = store.read(&group).map_err(failed).ok()?;
        if record.is_none() {
            self.forget_witness_record();
        }
        let read_ms = self.boot_ms()?;
        let mut newest = old.epoch;
        let mut current = false;
        if let Some(record) = &record
            && let Some(held) = lease(record, &next)
        {
            self.note_vote(&held);
            current = held.epoch >= old.epoch;
            // Another owner may be live. It writes at least once per window, so
            // a tag that stays the same for a full wait means it stopped.
            // A record older than this node's lease does not prove that its owner
            // stopped: a deleted record can be recreated by a node that is behind.
            // Only a node that is still active may replace it without waiting.
            if (current || !self.holds(me, old))
                && &held.owner_node != me
                && !self.witness_expired(&record.tag, read_ms)?
            {
                let mut last = self.last_witness.lock().ok()?;
                if last.as_ref().is_none_or(|prior| prior.epoch < held.epoch) {
                    *last = Some(held);
                }
                return None;
            }
            newest = newest.max(held.epoch);
            next.absorb(&held)?;
        } else if record.as_ref().is_some_and(|r| !is_placeholder(r)) {
            eprintln!("fw-daemon: failover witness holds an unusable record");
            return None;
        } else if !self.holds(me, old) {
            // Claims made while this node was excluded were only in the record. A
            // wait cannot recover them, so only reconnecting the members can.
            if self.claim_history(old) {
                eprintln!(
                    "fw-daemon: failover witness record is lost; reconnect every member to recover backlog claims"
                );
                return None;
            }
            // Someone may have deleted the record of a live owner. Only a node that
            // is still active knows that nobody else is, and it replaces a missing
            // record or a placeholder at once. All others wait on a placeholder.
            let Some(record) = &record else {
                self.start_wait(store.as_ref(), &group).map_err(failed).ok()?;
                return None;
            };
            if !self.witness_expired(&record.tag, read_ms)? {
                return None;
            }
            // Only a full wait on the new placeholder permits recovery. Use
            // the last known history as a floor, never as a vote or a timer.
            if let Some(held) = self.last_witness.lock().ok()?.as_ref() {
                if held.members != next.members || held.witness != next.witness || held.backlog.is_some() {
                    return None;
                }
                newest = newest.max(held.epoch);
                next.absorb(held)?;
            }
        }
        // An excluded node lacks the newest reservations unless the record has them.
        if old.excluded.as_ref() == Some(me) && !current {
            return None;
        }
        // The previous owner can pass its last record by two epochs alone: one to
        // let a peer rejoin and one to drain. Skip both so the new lease covers them.
        next.epoch = newest.checked_add(2)?;
        next.retake_claims(old);
        let body = serde_json::to_vec(&next).ok().filter(|b| b.len() <= MAX_BYTES)?;
        let expected = record.as_ref().map(|r| r.tag.as_str());
        check_claim()?;
        if self.superseded(&next) {
            return None;
        }
        before_write();
        store.swap(&group, expected, &body).map_err(failed).ok()?.then_some(next)
    }

    /// With shared claims, a computer that may be behind refuses a missing record,
    /// so a healthy group writes one. Best effort: without a record that computer
    /// waits until the group is linked again.
    pub(super) fn record_claim_history(&self, next: &Lease) {
        if next.excluded.is_some() || !self.claim_history(next) {
            return;
        }
        let Some(store) = self.witness.as_ref().filter(|w| Some(w.id()) == next.witness.as_deref()) else {
            return;
        };
        let group = cluster(&next.members);
        let Ok(mut recorded) = self.witness_recorded.lock() else {
            return;
        };
        let now_ms = self.boot_ms().unwrap_or(0);
        // The caller holds `outgoing`, so a store that keeps failing is not asked every time.
        if recorded.0.as_deref() == Some(group.as_str()) || now_ms < recorded.1 {
            return;
        }
        let Ok(body) = serde_json::to_vec(next) else {
            return;
        };
        let written = store.read(&group).and_then(|record| match record {
            Some(record) if !is_placeholder(&record) => Ok(true),
            record => store.swap(&group, record.as_ref().map(|r| r.tag.as_str()), &body),
        });
        match written {
            Ok(true) => *recorded = (Some(group), 0),
            Ok(false) => recorded.1 = now_ms.saturating_add(RECORD_RETRY_MS),
            Err(e) => {
                recorded.1 = now_ms.saturating_add(RECORD_RETRY_MS);
                eprintln!("fw-daemon: failover witness unavailable: {e:?}");
            }
        }
    }

    /// The record may be gone, so the next healthy replication looks again.
    pub(super) fn forget_witness_record(&self) {
        if let Ok(mut recorded) = self.witness_recorded.lock() {
            recorded.0 = None;
        }
    }

    /// Whether this group may have backlog claims that this node has not seen.
    /// An unreadable setting counts as yes.
    fn claim_history(&self, old: &Lease) -> bool {
        old.backlog.is_some()
            || ToggleStore::new(&self.root).load().map_or(true, |toggles| {
                toggles.fleet_sharing.backlog_main.as_deref() == Some(LEASE_LEADER)
            })
    }

    /// Creates a placeholder and starts to wait on its tag. If another node wrote
    /// first or the reply is lost, the next poll waits on what is there then.
    fn start_wait(&self, store: &dyn WitnessClient, group: &str) -> Result<()> {
        if let Ok(mut slot) = self.witness_seen.lock() {
            *slot = None;
        }
        let wait_id = crate::storage::nonce().map_err(|_| WitnessError::InvalidReply)?;
        let body = serde_json::to_vec(&Placeholder { wait_id }).map_err(|_| WitnessError::InvalidReply)?;
        if store.swap(group, None, &body)?
            && let Some(record) = store.read(group)?.filter(|r| r.body == body)
            && let Some(now_ms) = self.boot_ms()
        {
            self.witness_expired(&record.tag, now_ms);
        }
        Ok(())
    }

    /// True once regular reads have returned the same `tag` for `TTL_SECS`. Every
    /// write has a new tag, so a write or deletion in between restarts the wait.
    /// So does a gap over `WITNESS_MAX_GAP_MS` or a boot clock that went back.
    pub(super) fn witness_expired(&self, tag: &str, now_ms: u64) -> Option<bool> {
        let mut slot = self.witness_seen.lock().ok()?;
        let unbroken = |s: &WitnessSeen| {
            s.tag == tag && now_ms.checked_sub(s.last_ms).is_some_and(|gap| gap <= WITNESS_MAX_GAP_MS)
        };
        let first_ms = slot.take().filter(unbroken).map_or(now_ms, |s| s.first_ms);
        *slot = Some(WitnessSeen { tag: tag.to_owned(), first_ms, last_ms: now_ms });
        Some(now_ms.checked_sub(first_ms)? >= TTL_SECS * MS_PER_SEC)
    }
}

/// The configured store. R2 wins when both are set.
pub(super) fn from_env() -> Option<Arc<dyn WitnessClient>> {
    from_lookup(&|name| std::env::var(name).ok())
}

fn from_lookup(env: &dyn Fn(&str) -> Option<String>) -> Option<Arc<dyn WitnessClient>> {
    let get = |name: &str| {
        let value = env(&format!("ORBIS_WITNESS_{name}"))?.trim().to_owned();
        (!value.is_empty()).then_some(value)
    };
    let r2 = ["R2_ACCOUNT_ID", "R2_BUCKET", "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY"].map(get);
    let github = ["GITHUB_REPO", "GITHUB_TOKEN"].map(get);
    if r2.iter().any(Option::is_some) {
        if let [Some(account), Some(bucket), Some(key), Some(secret)] = r2
            && let Some(client) = R2::new(&account, &bucket, key, secret)
        {
            return Some(Arc::new(client));
        }
    } else if github.iter().any(Option::is_some) {
        if let [Some(repo), Some(token)] = github
            && let Some(client) = GitHub::new(&repo, token)
        {
            return Some(Arc::new(client));
        }
    } else {
        return None;
    }
    eprintln!("fw-daemon: ORBIS_WITNESS_* is incomplete or invalid; failover runs without a witness");
    None
}

fn store_id(kind: &str, parts: &[&str]) -> String {
    let mut hash = Sha256::new_with_prefix(kind);
    for part in parts {
        hash.update([0]);
        hash.update(part);
    }
    hex::encode(&hash.finalize()[..16])
}

fn header_safe(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && value.bytes().all(|b| b.is_ascii_graphic())
}

fn slug(value: &str, extra: &[u8]) -> bool {
    (1..=100).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
        && value.bytes().any(|b| b.is_ascii_alphanumeric())
}

mod github;
mod http;
#[cfg(test)]
mod memory;
mod r2;
#[cfg(test)]
mod tests;

use github::GitHub;
use http::{Headers, Reply, Transport, https};
#[cfg(test)]
pub(super) use memory::Memory;
use r2::R2;
