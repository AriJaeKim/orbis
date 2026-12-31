use super::{PushError, RelayAllowlist};
use crate::storage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::{Shutdown, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use url::Url;

const MAX_REGISTRY_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_DEVICES: usize = 256;
const MAX_RECENT_IDS: usize = 256;
const BAD: PushError = PushError::InvalidRegistration;

#[derive(Default)]
struct Activity {
    cancelled: bool,
    socket: Option<TcpStream>,
    pending: BTreeSet<String>,
    delivered: VecDeque<String>,
}

/// A fresh lease on replacement prevents stale deliveries and stale 410s.
#[derive(Default)]
pub(super) struct Lease {
    state: Mutex<Activity>,
    wake: Condvar,
}

impl Lease {
    fn cancel(&self) -> VecDeque<String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.cancelled = true;
        if let Some(socket) = state.socket.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        self.wake.notify_all();
        state.pending.clear();
        state.delivered.clone()
    }

    // A replacement inherits only acknowledged IDs. An old worker finishing
    // later can only release reservations on its own lease.
    pub(super) fn finish(
        &self,
        event_id: &str,
        result: Result<u16, PushError>,
    ) -> Result<u16, PushError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.pending.remove(event_id);
        if result.is_ok() {
            // Serialize the last cancellation check and acknowledgement with
            // the transfer of delivered IDs to a replacement.
            if state.cancelled {
                return Err(PushError::Cancelled);
            }
            if state.delivered.len() == MAX_RECENT_IDS {
                state.delivered.pop_front();
            }
            state.delivered.push_back(event_id.to_owned());
        }
        result
    }

    pub(super) fn check(&self) -> Result<(), PushError> {
        if self
            .state
            .lock()
            .map_err(|_| PushError::Cancelled)?
            .cancelled
        {
            return Err(PushError::Cancelled);
        }
        Ok(())
    }

    pub(super) fn attach(&self, socket: &TcpStream) -> Result<(), PushError> {
        let mut state = self.state.lock().map_err(|_| PushError::Cancelled)?;
        if state.cancelled {
            return Err(PushError::Cancelled);
        }
        state.socket = Some(socket.try_clone().map_err(|_| PushError::Transport)?);
        Ok(())
    }

    pub(super) fn detach(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).socket = None;
    }

    pub(super) fn backoff(&self, delay: Duration) -> Result<(), PushError> {
        let state = self.state.lock().map_err(|_| PushError::Cancelled)?;
        let (state, _) = self
            .wake
            .wait_timeout_while(state, delay, |s| !s.cancelled)
            .map_err(|_| PushError::Cancelled)?;
        if state.cancelled {
            Err(PushError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    endpoint_url: String,
    token_hash: String,
    registered_at_ms: i64,
    revoked: bool,
    #[serde(skip)]
    lease: Arc<Lease>,
}

type Devices = BTreeMap<String, Registration>;

/// Single owner of the per-daemon registration file. Never log its contents.
pub struct Registry {
    path: PathBuf,
    _lock: storage::FileLock,
    devices: Mutex<Devices>,
    pub(super) environment: Option<fw_contract::environment::RuntimeEnvironment>,
    test_loopback: bool,
    pub(super) relays: RelayAllowlist,
    #[cfg(test)]
    pub(super) fail_after_publish: std::sync::atomic::AtomicBool,
}

fn valid_device(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| b.is_ascii_graphic())
}

impl Registry {
    pub(super) fn open(dir: &Path, test_loopback: bool) -> Result<Self, PushError> {
        Self::with_relays(dir, test_loopback, RelayAllowlist::default())
    }

    pub(super) fn with_relays(
        dir: &Path,
        test_loopback: bool,
        relays: RelayAllowlist,
    ) -> Result<Self, PushError> {
        let storage_error = |_| PushError::Storage;
        storage::verify_local_path(dir, false).map_err(storage_error)?;
        storage::verify_dir_no_reparse(dir).map_err(storage_error)?;
        let path = dir.join("push_registrations.json");
        let lock = storage::lock(&dir.join("push_registrations.lock"))
            .map_err(storage_error)?
            .ok_or(PushError::Busy)?;
        let devices: Devices = if storage::regular_exists_no_follow(&path).map_err(storage_error)? {
            let file = storage::open_local_mirror(&path).map_err(storage_error)?;
            #[cfg(windows)]
            storage::repair_private_acl(&path).map_err(storage_error)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if file.metadata().map_err(storage_error)?.permissions().mode() & 0o777 != 0o600 {
                    return Err(PushError::Storage);
                }
            }
            let data = storage::read_bounded(file, MAX_REGISTRY_BYTES).map_err(storage_error)?;
            let limits = fw_core::json::Limits {
                max_bytes: MAX_REGISTRY_BYTES,
                ..Default::default()
            };
            let doc = fw_core::json::parse_strict(&data, limits).map_err(|_| PushError::Storage)?;
            let mut records: Devices =
                serde_json::from_value(doc).map_err(|_| PushError::Storage)?;
            if records.len() > MAX_DEVICES {
                return Err(PushError::Storage);
            }
            for (id, entry) in &mut records {
                if !valid_device(id)
                    || entry.token_hash.len() != 64
                    || !entry.token_hash.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(PushError::Storage);
                }
                // A policy change quarantines this device only. Structural
                // corruption still rejects the entire file.
                if relays.endpoint(&entry.endpoint_url, test_loopback).is_err() {
                    entry.revoked = true;
                }
            }
            records
        } else {
            Devices::new()
        };
        Ok(Self {
            path,
            _lock: lock,
            environment: None,
            devices: Mutex::new(devices),
            test_loopback,
            relays,
            #[cfg(test)]
            fail_after_publish: false.into(),
        })
    }

    fn persist(&self, devices: &Devices, published: &mut bool) -> Result<(), PushError> {
        let data = serde_json::to_vec(devices).map_err(|_| PushError::Storage)?;
        if data.len() > MAX_REGISTRY_BYTES {
            return Err(PushError::Storage);
        }
        storage::atomic_private_local_checked(&self.path, &data, || Ok(()), published)
            .map_err(|_| PushError::Storage)?;
        #[cfg(test)]
        if self
            .fail_after_publish
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return Err(PushError::Storage);
        }
        Ok(())
    }

    /// Only the digest of the caller's high-entropy registration token is
    /// stored. It is never an outbound bearer credential.
    pub fn register(&self, id: &str, raw: &str, token: &[u8]) -> Result<(), PushError> {
        if !valid_device(id) || token.is_empty() || token.len() > 4096 {
            return Err(BAD);
        }
        let url = self.relays.endpoint(raw, self.test_loopback)?;
        let mut devices = self.devices.lock().map_err(|_| PushError::Storage)?;
        let evicted = if devices.len() >= MAX_DEVICES && !devices.contains_key(id) {
            let victim = devices
                .iter()
                .filter(|(_, r)| r.revoked)
                .min_by_key(|(_, r)| r.registered_at_ms)
                .map(|(key, _)| key.clone())
                .ok_or(PushError::Busy)?;
            devices.remove_entry(&victim)
        } else {
            None
        };
        let lease = Arc::<Lease>::default();
        let old = devices.insert(
            id.to_owned(),
            Registration {
                endpoint_url: url.into(),
                token_hash: hex::encode(Sha256::digest(token)),
                registered_at_ms: chrono::Utc::now().timestamp_millis(),
                revoked: false,
                lease: lease.clone(),
            },
        );
        // A directory sync failure after rename still published the replacement.
        // Keep it active and report the durability error to the owner.
        let mut published = false;
        let result = self.persist(&devices, &mut published);
        if !published {
            devices.remove(id);
            if let Some((key, record)) = evicted {
                devices.insert(key, record);
            }
            if let Some(prev) = old {
                devices.insert(id.to_owned(), prev);
            }
        } else if let Some(prev) = old {
            lease
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .delivered = prev.lease.cancel();
        }
        result
    }

    pub(super) fn active_ids(&self) -> Result<Vec<String>, PushError> {
        let devices = self.devices.try_lock().map_err(|_| PushError::Busy)?;
        Ok(devices
            .iter()
            .filter(|(_, entry)| !entry.revoked)
            .map(|(id, _)| id.clone())
            .collect())
    }

    // Check the durable device key again after queueing and on each retry.
    // An unavailable device store must never fall back to operator access.
    pub(super) fn authorized(&self, id: &str) -> bool {
        let Some(environment) = self.environment else {
            return true;
        };
        if id.starts_with("operator:") {
            return true;
        }
        let Some(device) = id.strip_prefix("device:") else {
            return false;
        };
        let Some(dir) = self.path.parent() else {
            return false;
        };
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        fw_auth::auth_store::device_credentials::list(dir, environment, now)
            .is_ok_and(|keys| keys.iter().any(|key| !key.per_launch && key.id == device))
    }

    pub fn revoke(&self, id: &str) -> Result<(), PushError> {
        self.disable(id, None, false)
    }

    pub fn unregister(&self, id: &str) -> Result<(), PushError> {
        self.disable(id, None, true)
    }

    pub(super) fn disable(
        &self,
        id: &str,
        expected: Option<&Arc<Lease>>,
        remove: bool,
    ) -> Result<(), PushError> {
        let mut devices = self.devices.lock().map_err(|_| PushError::Storage)?;
        let entry = devices.get_mut(id).ok_or(PushError::Inactive)?;
        if expected.is_some_and(|lease| !Arc::ptr_eq(lease, &entry.lease)) {
            return Err(PushError::Cancelled);
        }
        let _ = entry.lease.cancel();
        entry.revoked = true;
        // A failed write leaves a disabled entry so the caller can retry.
        let removed = if remove { devices.remove(id) } else { None };
        let mut published = false;
        let result = self.persist(&devices, &mut published);
        if !published && let Some(old) = removed {
            devices.insert(id.to_owned(), old);
        }
        result
    }

    /// Serialize duplicate detection with admission. A full queue consumes no ID.
    pub(super) fn admit<T>(
        &self,
        id: &str,
        event_id: &str,
        enqueue: impl FnOnce(Url, Arc<Lease>) -> Result<T, PushError>,
    ) -> Result<T, PushError> {
        let mut devices = self.devices.try_lock().map_err(|_| PushError::Busy)?;
        let entry = devices
            .get_mut(id)
            .filter(|e| !e.revoked)
            .ok_or(PushError::Inactive)?;
        let mut state = entry.lease.state.lock().map_err(|_| PushError::Cancelled)?;
        if state.pending.contains(event_id) || state.delivered.iter().any(|e| e == event_id) {
            return Err(PushError::Duplicate);
        }
        let result = enqueue(
            self.relays
                .endpoint(&entry.endpoint_url, self.test_loopback)?,
            entry.lease.clone(),
        )?;
        state.pending.insert(event_id.to_owned());
        Ok(result)
    }

    pub(super) fn cancel_all(&self) {
        for entry in self
            .devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            let _ = entry.lease.cancel();
        }
    }
}

#[cfg(test)]
impl Registry {
    pub(super) fn while_locked(&self, action: impl FnOnce()) {
        let _guard = self.devices.lock().unwrap();
        action();
    }
}

#[cfg(test)]
#[test]
fn capacity_reclaims_only_revoked_records() {
    let dir = crate::storage::tests::TempDir::new("push-reclaim");
    let registry = Registry::open(dir.path(), false).unwrap();
    let url = "https://push.example.org/topic";
    {
        let mut devices = registry.devices.lock().unwrap();
        for n in 0..MAX_DEVICES {
            devices.insert(
                n.to_string(),
                Registration {
                    endpoint_url: url.into(),
                    token_hash: "a".repeat(64),
                    registered_at_ms: n as i64,
                    revoked: false,
                    lease: Arc::default(),
                },
            );
        }
    }
    assert_eq!(
        registry.register("new", url, b"token"),
        Err(PushError::Busy)
    );
    registry.revoke("2").unwrap();
    registry.register("new", url, b"token").unwrap();
    drop(registry);
    let reopened = Registry::open(dir.path(), false).unwrap();
    let devices = reopened.devices.lock().unwrap();
    assert_eq!(devices.len(), MAX_DEVICES);
    assert!(devices.contains_key("new") && !devices.contains_key("2"));
}
