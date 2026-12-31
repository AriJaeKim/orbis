use super::PushError;
use crate::{browser_url_policy::EgressPolicy, storage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    net::{Shutdown, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use url::Url;

const MAX_ENDPOINT_BYTES: usize = 4096;
const MAX_REGISTRY_BYTES: usize = 2 * 1024 * 1024;
const MAX_DEVICES: usize = 256;
const MAX_RECENT_IDS: usize = 256;
const BAD: PushError = PushError::InvalidRegistration;

pub(super) fn endpoint(raw: &str, test_loopback: bool) -> Result<Url, PushError> {
    if raw.len() > MAX_ENDPOINT_BYTES
        || raw
            .bytes()
            .any(|b| !b.is_ascii_graphic() || matches!(b, b'\\' | b'#' | b'"' | b'<' | b'>' | b'`'))
    {
        return Err(BAD);
    }
    let (_, rest) = raw.split_once("://").ok_or(BAD)?;
    let authority = rest.split(['/', '?']).next().ok_or(BAD)?;
    if authority.is_empty() || authority.contains('@') || authority.ends_with(':') {
        return Err(BAD);
    }
    let url = Url::parse(raw).map_err(|_| BAD)?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
        || url.as_str().len() > MAX_ENDPOINT_BYTES
    {
        return Err(BAD);
    }
    if raw.starts_with("https://") {
        EgressPolicy::Public
            .check_host(&url.host().ok_or(BAD)?)
            .map_err(|_| BAD)?;
    } else if !(cfg!(test)
        && test_loopback
        && raw.starts_with("http://")
        && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
        && authority == &url[url::Position::BeforeHost..url::Position::AfterPort])
    {
        return Err(BAD);
    }
    Ok(url)
}

#[derive(Default)]
struct Activity {
    cancelled: bool,
    socket: Option<TcpStream>,
}

/// A fresh lease on replacement prevents stale deliveries and stale 410s.
#[derive(Default)]
pub(super) struct Lease {
    state: Mutex<Activity>,
    wake: Condvar,
}

impl Lease {
    fn cancel(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.cancelled = true;
        if let Some(socket) = state.socket.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        self.wake.notify_all();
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
    #[serde(skip)]
    recent: VecDeque<String>,
}

type Devices = BTreeMap<String, Registration>;

/// Single owner of the per-daemon registration file. Never log its contents.
pub struct Registry {
    path: PathBuf,
    _lock: storage::FileLock,
    devices: Mutex<Devices>,
    test_loopback: bool,
}

fn valid_device(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| b.is_ascii_graphic())
}

impl Registry {
    pub(super) fn open(dir: &Path, test_loopback: bool) -> Result<Self, PushError> {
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
            let records: Devices = serde_json::from_value(doc).map_err(|_| PushError::Storage)?;
            if records.len() > MAX_DEVICES {
                return Err(PushError::Storage);
            }
            for (id, entry) in &records {
                if !valid_device(id)
                    || entry.token_hash.len() != 64
                    || !entry.token_hash.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(PushError::Storage);
                }
                endpoint(&entry.endpoint_url, test_loopback)?;
            }
            records
        } else {
            Devices::new()
        };
        Ok(Self {
            path,
            _lock: lock,
            devices: Mutex::new(devices),
            test_loopback,
        })
    }

    fn persist(&self, devices: &Devices) -> Result<(), PushError> {
        let data = serde_json::to_vec(devices).map_err(|_| PushError::Storage)?;
        if data.len() > MAX_REGISTRY_BYTES {
            return Err(PushError::Storage);
        }
        storage::atomic_private_local(&self.path, &data).map_err(|_| PushError::Storage)
    }

    /// Only the digest of the caller's high-entropy registration token is
    /// stored. It is never an outbound bearer credential.
    pub fn register(&self, id: &str, raw: &str, token: &[u8]) -> Result<(), PushError> {
        if !valid_device(id) || token.is_empty() || token.len() > 4096 {
            return Err(BAD);
        }
        let url = endpoint(raw, self.test_loopback)?;
        let mut devices = self.devices.lock().map_err(|_| PushError::Storage)?;
        if devices.len() >= MAX_DEVICES && !devices.contains_key(id) {
            return Err(PushError::Busy);
        }
        // Token refresh must not make an already delivered event eligible again.
        let recent = devices
            .get(id)
            .map(|entry| entry.recent.clone())
            .unwrap_or_default();
        let old = devices.insert(
            id.to_owned(),
            Registration {
                endpoint_url: url.into(),
                token_hash: hex::encode(Sha256::digest(token)),
                registered_at_ms: chrono::Utc::now().timestamp_millis(),
                revoked: false,
                lease: Arc::default(),
                recent,
            },
        );
        if let Err(err) = self.persist(&devices) {
            devices.remove(id);
            if let Some(prev) = old {
                devices.insert(id.to_owned(), prev);
            }
            return Err(err);
        }
        if let Some(prev) = old {
            prev.lease.cancel();
        }
        Ok(())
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
        entry.lease.cancel();
        entry.revoked = true;
        // A failed write leaves a disabled entry so the caller can retry.
        let removed = if remove { devices.remove(id) } else { None };
        if let Err(err) = self.persist(&devices) {
            if let Some(old) = removed {
                devices.insert(id.to_owned(), old);
            }
            return Err(err);
        }
        Ok(())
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
        if entry.recent.iter().any(|e| e == event_id) {
            return Err(PushError::Duplicate);
        }
        let result = enqueue(
            endpoint(&entry.endpoint_url, self.test_loopback)?,
            entry.lease.clone(),
        )?;
        if entry.recent.len() == MAX_RECENT_IDS {
            entry.recent.pop_front();
        }
        entry.recent.push_back(event_id.to_owned());
        Ok(result)
    }

    pub(super) fn cancel_all(&self) {
        for entry in self
            .devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            entry.lease.cancel();
        }
    }
}
