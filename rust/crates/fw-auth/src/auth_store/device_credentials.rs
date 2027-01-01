//! Access keys for the owner's own devices, such as the phone app.
//!
//! The daemon's primary bearer changes on every launch, so a device that saved it had to
//! be paired again after every update. A device now exchanges it once for its own key. The
//! store keeps only a SHA-256 digest of each key, sealed and apart from browser login, and
//! each key can be revoked alone. Revocation is on disk before `revoke` returns.
use super::sealed_file::SealedFile;
use super::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

/// Lets a client tell its own durable key from a per-launch bearer.
pub const DEVICE_TOKEN_PREFIX: &str = "orb_d1_";
const DEVICE_TOKEN_BYTES: usize = 32;
const DEVICE_ID_BYTES: usize = 8;
const DAY_SECS: u64 = 24 * 60 * 60;
/// A device that has not connected for this long must be paired again.
pub const DEVICE_IDLE_SECS: u64 = 90 * DAY_SECS;
/// The bearer of the last launch before this store existed works this long, so phones
/// paired with it can exchange it.
pub const PREVIOUS_BEARER_SECS: u64 = 30 * DAY_SECS;
/// `last_used_at` is written at most this often.
const TOUCH_SECS: u64 = DAY_SECS;
pub const MAX_DEVICES: usize = 32;
pub const MAX_DEVICE_NAME_CHARS: usize = 64;
const MIN_CLIENT_ID_BYTES: usize = 8;
const MAX_CLIENT_ID_BYTES: usize = 64;
const PREVIOUS_BEARER_NAME: &str = "Phones paired before this update";

const FILE: SealedFile = SealedFile {
    dir: "device-credentials",
    data: "devices.enc",
    key: "devices.key",
    context: "device-credentials/devices.key",
};

#[derive(Clone, Default, Serialize, Deserialize)]
struct Store {
    devices: Vec<Record>,
    /// Environments that already took over their last per-launch bearer.
    adopted: Vec<RuntimeEnvironment>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    digest: Hash,
    environment: RuntimeEnvironment,
    /// Chosen by the device, so pairing it again replaces its old key.
    client_id: String,
    name: String,
    created_at: u64,
    last_used_at: u64,
    /// Set only for the bearer taken over from an earlier launch.
    ends_at: Option<u64>,
}

impl Record {
    fn expires_at(&self) -> u64 {
        let idle = self.last_used_at.saturating_add(DEVICE_IDLE_SECS);
        self.ends_at.map_or(idle, |end| end.min(idle))
    }

    fn view(&self) -> Device {
        Device {
            id: hex::encode(&self.digest[..DEVICE_ID_BYTES]),
            hash: self.digest,
            name: self.name.clone(),
            created_at: self.created_at,
            last_used_at: self.last_used_at,
            expires_at: self.expires_at(),
            per_launch: self.ends_at.is_some(),
        }
    }
}

/// One accepted device. It never holds the key itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub hash: Hash,
    pub name: String,
    pub created_at: u64,
    pub last_used_at: u64,
    pub expires_at: u64,
    /// This is the bearer of an earlier launch, which a device must still exchange.
    pub per_launch: bool,
}

pub enum Issued {
    Granted(Zeroizing<String>, Device),
    TooManyDevices,
    InvalidRequest,
}

/// Decrypted stores by root. An entry is used only while the file is unchanged, so a write
/// by another process is seen on the next check.
struct Cached {
    stamp: (SystemTime, u64),
    loaded_at: Instant,
    store: Arc<Store>,
}
static CACHE: Mutex<BTreeMap<PathBuf, Cached>> = Mutex::new(BTreeMap::new());

fn cache() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, Cached>> {
    CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn decode(bytes: &[u8]) -> io::Result<Store> {
    serde_json::from_slice(bytes).map_err(|_| invalid("bad device store"))
}

fn load(root: &Path) -> io::Result<Arc<Store>> {
    // Serialize the stamp check with updates and evict on removal or read failure.
    let mut cache = cache();
    let path = FILE.path(root);
    let stamp = storage::verify_parent_no_reparse(&path)
        .and_then(|()| storage::regular_metadata_no_follow(&path))
        .and_then(|meta| meta.map(|m| Ok((m.modified()?, m.len()))).transpose());
    if let (Ok(Some(stamp)), Some(held)) = (&stamp, cache.get(root))
        && held.stamp == *stamp
        && held.loaded_at.elapsed() < super::stream_session::SNAPSHOT_TTL
    {
        return Ok(Arc::clone(&held.store));
    }
    cache.remove(root);
    let Some(stamp) = stamp? else {
        return Ok(Arc::default());
    };
    let loaded_at = Instant::now();
    let store = Arc::new(
        FILE.load(root)?
            .map_or_else(|| Ok(Store::default()), |b| decode(&b))?,
    );
    cache.insert(
        root.to_owned(),
        Cached {
            stamp,
            loaded_at,
            store: Arc::clone(&store),
        },
    );
    Ok(store)
}

fn update<T>(
    root: &Path,
    now: u64,
    change: impl FnOnce(&mut Store) -> io::Result<(bool, T)>,
) -> io::Result<T> {
    // Held until the write is done, so no reader can keep the old content.
    let mut cache = cache();
    cache.remove(root);
    FILE.update(root, |old| {
        let mut store = old.map_or_else(|| Ok(Store::default()), |bytes| decode(&bytes))?;
        store.devices.retain(|device| now < device.expires_at());
        let (changed, out) = change(&mut store)?;
        let bytes = serde_json::to_vec(&store).map_err(io::Error::other)?;
        Ok((changed.then_some(bytes), out))
    })
}

fn valid_client_id(id: &str) -> bool {
    (MIN_CLIENT_ID_BYTES..=MAX_CLIENT_ID_BYTES).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_DEVICE_NAME_CHARS
        && !name.chars().any(char::is_control)
}

/// Create a key for one device. The caller has authenticated the owner. The key is returned
/// once and replaces an earlier key of the same `client_id`.
pub fn issue(
    root: &Path,
    environment: RuntimeEnvironment,
    client_id: &str,
    name: &str,
    now: u64,
) -> io::Result<Issued> {
    if !valid_client_id(client_id) || !valid_name(name) {
        return Ok(Issued::InvalidRequest);
    }
    let secret = Zeroizing::new(random::<DEVICE_TOKEN_BYTES>()?);
    let token = Zeroizing::new(format!("{DEVICE_TOKEN_PREFIX}{}", *Zeroizing::new(hex::encode(*secret))));
    update(root, now, |store| {
        store.devices.retain(|d| d.environment != environment || d.client_id != client_id);
        if store.devices.len() >= MAX_DEVICES {
            return Ok((false, Issued::TooManyDevices));
        }
        let record = Record {
            digest: digest(&token),
            environment,
            client_id: client_id.to_owned(),
            name: name.trim().to_owned(),
            created_at: now,
            last_used_at: now,
            ends_at: None,
        };
        let device = record.view();
        store.devices.push(record);
        Ok((true, Issued::Granted(token, device)))
    })
}

/// The device that holds `token`, if it is current in this environment.
pub fn verify(
    root: &Path,
    environment: RuntimeEnvironment,
    token: &str,
    now: u64,
) -> io::Result<Option<Device>> {
    let store = load(root)?;
    if store.devices.is_empty() {
        return Ok(None);
    }
    let hash = digest(token);
    let Some(found) = find(&store, environment, &hash, now) else {
        return Ok(None);
    };
    let device = found.view();
    if now >= device.last_used_at.saturating_add(TOUCH_SECS) {
        // Only the idle deadline depends on this write, so a full disk must not lock the
        // owner out. The next request tries again.
        let _ = update(root, now, |store| {
            let live = store.devices.iter_mut().find(|d| d.digest == hash);
            Ok((live.map(|d| d.last_used_at = now).is_some(), ()))
        });
    }
    Ok(Some(device))
}

fn find<'a>(
    store: &'a Store,
    environment: RuntimeEnvironment,
    hash: &Hash,
    now: u64,
) -> Option<&'a Record> {
    store.devices.iter().find(|device| {
        device.environment == environment
            && now < device.expires_at()
            && equal(&device.digest, hash).is_ok()
    })
}

/// Whether an open stream may continue. It never extends the device's idle deadline.
pub(super) fn is_current(
    root: &Path,
    environment: RuntimeEnvironment,
    hash: &Hash,
    now: u64,
) -> io::Result<bool> {
    Ok(find(&*load(root)?, environment, hash, now).is_some())
}

pub fn list(root: &Path, environment: RuntimeEnvironment, now: u64) -> io::Result<Vec<Device>> {
    let store = load(root)?;
    let live = |d: &&Record| d.environment == environment && now < d.expires_at();
    Ok(store.devices.iter().filter(live).map(Record::view).collect())
}

/// End one device's access. Returns whether it had any.
pub fn revoke(root: &Path, environment: RuntimeEnvironment, id: &str, now: u64) -> io::Result<bool> {
    if !FILE.exists(root)? {
        return Ok(false);
    }
    update(root, now, |store| {
        let before = store.devices.len();
        store.devices.retain(|d| d.environment != environment || d.view().id != id);
        let removed = store.devices.len() != before;
        Ok((removed, removed))
    })
}

/// Runs at every start and acts on the first one only. Phones paired with a build that had
/// no device keys hold the bearer of its last launch, `previous`. Keep it for
/// [`PREVIOUS_BEARER_SECS`] so they can exchange it instead of being paired again. Later
/// launches never extend their own bearer.
pub fn adopt_previous_bearer(
    root: &Path,
    environment: RuntimeEnvironment,
    previous: impl FnOnce() -> Option<Zeroizing<String>>,
    now: u64,
) -> io::Result<()> {
    if load(root)?.adopted.contains(&environment) {
        return Ok(());
    }
    update(root, now, |store| {
        if store.adopted.contains(&environment) {
            return Ok((false, ()));
        }
        store.adopted.push(environment);
        if let Some(token) = previous() {
            store.devices.push(Record {
                digest: digest(&token),
                environment,
                client_id: String::new(),
                name: PREVIOUS_BEARER_NAME.into(),
                created_at: now,
                last_used_at: now,
                ends_at: Some(now.saturating_add(PREVIOUS_BEARER_SECS)),
            });
        }
        Ok((true, ()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use RuntimeEnvironment::{Production, Staging};

    const NOW: u64 = 1_800_000_000;
    const PHONE: &str = "phone-0001";

    fn grant(root: &Path, client: &str, now: u64) -> (Zeroizing<String>, Device) {
        match issue(root, Production, client, "Phone", now).unwrap() {
            Issued::Granted(token, device) => (token, device),
            _ => panic!("device refused"),
        }
    }

    #[test]
    fn device_streams_share_a_snapshot_and_detect_external_replacement() {
        let temp = TempDir::new("device-stream-cache");
        let root = temp.path();
        let (_, device) = grant(root, PHONE, chrono::Utc::now().timestamp() as u64);
        let browser = crate::browser::Browser::Device(device.hash);
        let stream = || StreamSession::for_caller(root, Production, &browser).unwrap();
        assert!(!stream().revoked());
        let first = Arc::clone(&cache()[root].store);
        for _ in 0..16 {
            assert!(!stream().revoked());
            assert!(Arc::ptr_eq(&first, &cache()[root].store));
        }
        // Simulate a second process, bypassing update's in-process invalidation.
        FILE.save(root, &serde_json::to_vec(&Store::default()).unwrap())
            .unwrap();
        assert!(stream().revoked());
        assert!(!Arc::ptr_eq(&first, &cache()[root].store));
    }

    fn known(root: &Path, token: &str, now: u64) -> bool {
        // A restarted daemon starts without the cache.
        cache().remove(root);
        verify(root, Production, token, now).unwrap().is_some()
    }

    #[test]
    fn a_device_key_survives_restarts_and_revocation_does_too() {
        let temp = TempDir::new("device-restart");
        let root = temp.path();
        let (phone, device) = grant(root, PHONE, NOW);
        let (tablet, _) = grant(root, "tablet-0001", NOW);
        assert!(phone.starts_with(DEVICE_TOKEN_PREFIX) && crate::bearer::is_token68(&phone));
        assert!(known(root, &phone, NOW + 1) && known(root, &tablet, NOW + 1));
        assert!(verify(root, Staging, &phone, NOW).unwrap().is_none());
        assert!(!known(root, &phone[..phone.len() - 1], NOW));
        let file = fs::read(FILE.path(root)).unwrap();
        let digest_json = serde_json::to_vec(&device.hash).unwrap();
        assert!(!file.windows(digest_json.len()).any(|w| w == digest_json), "sealed");

        assert!(!revoke(root, Staging, &device.id, NOW).unwrap());
        assert!(revoke(root, Production, &device.id, NOW).unwrap());
        assert!(verify(root, Production, &phone, NOW).unwrap().is_none(), "at once");
        assert!(!known(root, &phone, NOW), "and after a restart");
        assert!(!is_current(root, Production, &device.hash, NOW).unwrap());
        assert!(known(root, &tablet, NOW), "other devices keep their access");
        assert!(!revoke(root, Production, &device.id, NOW).unwrap());
    }

    #[test]
    fn use_extends_a_device_key_and_absence_ends_it() {
        let temp = TempDir::new("device-idle");
        let root = temp.path();
        let (used, _) = grant(root, PHONE, NOW);
        let (idle, _) = grant(root, "tablet-0001", NOW);
        let later = NOW + DEVICE_IDLE_SECS - 1;
        assert!(known(root, &used, later));
        assert!(known(root, &used, NOW + DEVICE_IDLE_SECS));
        assert!(!known(root, &idle, NOW + DEVICE_IDLE_SECS));
        assert!(!known(root, &used, later + DEVICE_IDLE_SECS));
    }

    #[test]
    fn pairing_a_device_again_replaces_its_key_and_the_count_is_capped() {
        let temp = TempDir::new("device-cap");
        let root = temp.path();
        let (old, _) = grant(root, PHONE, NOW);
        let (new, _) = grant(root, PHONE, NOW);
        assert!(!known(root, &old, NOW) && known(root, &new, NOW));
        for n in 1..MAX_DEVICES {
            grant(root, &format!("device-{n:04}"), NOW);
        }
        let ask = |client: &str, name: &str, now| issue(root, Production, client, name, now).unwrap();
        assert!(matches!(ask("device-9999", "Phone", NOW), Issued::TooManyDevices));
        assert!(matches!(ask(PHONE, "Phone", NOW), Issued::Granted(..)), "a known device still fits");
        let after = NOW + DEVICE_IDLE_SECS;
        assert!(matches!(ask("device-9999", "Phone", after), Issued::Granted(..)), "expired ones free space");
        for (client, name) in [("short", "Phone"), ("bad/0001", "Phone"), (PHONE, " "), (PHONE, "a\nb")] {
            assert!(matches!(ask(client, name, NOW), Issued::InvalidRequest), "{client} {name}");
        }
        let long = "n".repeat(MAX_DEVICE_NAME_CHARS + 1);
        assert!(matches!(ask(PHONE, &long, NOW), Issued::InvalidRequest));
    }

    #[test]
    fn only_the_first_launch_takes_over_the_previous_bearer() {
        let temp = TempDir::new("device-adopt");
        let root = temp.path();
        let launch = |token: &str, now| {
            let token = Zeroizing::new(token.to_owned());
            adopt_previous_bearer(root, Production, || Some(token), now).unwrap();
        };
        launch("bearer-of-the-old-build", NOW);
        launch("bearer-of-the-first-new-launch", NOW + 1);
        let old = verify(root, Production, "bearer-of-the-old-build", NOW + 2).unwrap().unwrap();
        assert!(old.per_launch);
        assert!(!known(root, "bearer-of-the-first-new-launch", NOW + 2));
        assert!(known(root, "bearer-of-the-old-build", NOW + PREVIOUS_BEARER_SECS - 1));
        assert!(!known(root, "bearer-of-the-old-build", NOW + PREVIOUS_BEARER_SECS));

        let fresh = TempDir::new("device-adopt-fresh");
        adopt_previous_bearer(fresh.path(), Production, || None, NOW).unwrap();
        adopt_previous_bearer(fresh.path(), Production, || panic!("asked twice"), NOW).unwrap();
        assert!(list(fresh.path(), Production, NOW).unwrap().is_empty());
    }

    #[test]
    fn a_damaged_store_accepts_nobody() {
        let temp = TempDir::new("device-damaged");
        let root = temp.path();
        let (token, _) = grant(root, PHONE, NOW);
        fs::write(FILE.path(root), b"damaged").unwrap();
        assert!(verify(root, Production, &token, NOW).is_err());
        assert!(issue(root, Production, PHONE, "Phone", NOW).is_err(), "and is not overwritten");
    }
}
