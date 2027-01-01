use super::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How long all open streams share one validation snapshot.
pub(super) const SNAPSHOT_TTL: Duration = Duration::from_secs(2);

/// Identifies the published store file without reading it.
type StoreStamp = (SystemTime, u64);

struct Snapshot {
    state: Arc<State>,
    stamp: StoreStamp,
    loaded_at: Instant,
}

/// Shares one decrypted session table across streams, so their checks cost one
/// disk read per [`SNAPSHOT_TTL`] per root. A rewrite or removal of the store is
/// seen on the next check; failures are never cached.
struct SessionValidationHub {
    snapshots: Mutex<BTreeMap<PathBuf, Snapshot>>,
    #[cfg(test)]
    loads: Mutex<BTreeMap<PathBuf, usize>>,
}

static HUB: SessionValidationHub = SessionValidationHub {
    snapshots: Mutex::new(BTreeMap::new()),
    #[cfg(test)]
    loads: Mutex::new(BTreeMap::new()),
};

impl SessionValidationHub {
    fn state(&self, root: &Path) -> io::Result<Arc<State>> {
        // Held across the load so concurrent streams wait for it instead of repeating it.
        let mut snapshots = self
            .snapshots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stamp = fs::metadata(directory(root).join(STORE))
            .and_then(|meta| Ok((meta.modified()?, meta.len())));
        if let (Ok(stamp), Some(held)) = (&stamp, snapshots.get(root))
            && held.stamp == *stamp
            && held.loaded_at.elapsed() < SNAPSHOT_TTL
        {
            return Ok(Arc::clone(&held.state));
        }
        snapshots.remove(root);
        // Stamped before loading: a write that lands during the load forces another.
        let stamp = stamp?;
        #[cfg(test)]
        {
            *self
                .loads
                .lock()
                .unwrap()
                .entry(root.to_owned())
                .or_default() += 1;
        }
        let loaded_at = Instant::now();
        let state = Arc::new(Transaction::load(root)?.state);
        snapshots.insert(
            root.to_owned(),
            Snapshot {
                state: Arc::clone(&state),
                stamp,
                loaded_at,
            },
        );
        Ok(state)
    }
}

/// A passive stream must never refresh the session's idle deadline. Keep only
/// the already authenticated digest, and fail closed if the store cannot be read.
pub struct StreamSession {
    root: PathBuf,
    environment: RuntimeEnvironment,
    hash: Hash,
    device: bool,
    next_check: Instant,
}

impl StreamSession {
    const CHECK_INTERVAL: Duration = Duration::from_secs(2);

    pub fn new(root: &Path, environment: RuntimeEnvironment, hash: Hash) -> Self {
        Self {
            root: root.to_owned(),
            environment,
            hash,
            device: false,
            next_check: Instant::now(),
        }
    }

    /// The check for a stream opened by a browser session or a device. Other callers hold a
    /// credential that cannot end before the daemon does.
    pub fn for_caller(
        root: &Path,
        environment: RuntimeEnvironment,
        caller: &crate::browser::Browser,
    ) -> Option<Self> {
        use crate::browser::Browser;
        let (hash, device) = match caller {
            Browser::Session(hash) => (hash, false),
            Browser::Device(hash) => (hash, true),
            _ => return None,
        };
        Some(Self { device, ..Self::new(root, environment, *hash) })
    }

    pub fn remaining(&self) -> Duration {
        self.next_check.saturating_duration_since(Instant::now())
    }

    pub fn revoked(&mut self) -> bool {
        if !self.remaining().is_zero() {
            return false;
        }
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        if self.device {
            // The device store shares its stamped snapshot with request validation.
            let current =
                device_credentials::is_current(&self.root, self.environment, &self.hash, now)
                    .unwrap_or(false);
            self.next_check = Instant::now() + Self::CHECK_INTERVAL;
            return !current;
        }
        let Ok(state) = HUB.state(&self.root) else {
            return true;
        };
        self.next_check = Instant::now() + Self::CHECK_INTERVAL;
        state
            .session_index(self.environment, &self.hash, Some(now), false)
            .is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use RuntimeEnvironment::{Production, Staging};

    #[test]
    fn peer_session_never_authorizes_browser_streams() {
        let root = storage::tests::temp_root("stream-peer");
        init(&root, "owner", "test").unwrap();
        let now = chrono::Utc::now().timestamp() as u64;
        let AuthResult::Granted(id) =
            issue(&root, Production, "a", now, "owner", "test", None).unwrap()
        else {
            panic!("peer login failed");
        };
        assert!(
            check_session(&root, Production, "a", now, Some(&id), false, true)
                .unwrap()
                .0
        );
        assert!(StreamSession::new(&root, Production, digest(&id)).revoked());
    }

    #[test]
    fn stream_session_observes_idle_expiry_without_touching_the_store() {
        let root = storage::tests::temp_root("stream-expiry");
        init(&root, "owner", "test").unwrap();
        let now = chrono::Utc::now().timestamp() as u64;
        let AuthResult::Granted(id) = login(
            &root,
            Production,
            "a",
            now - SESSION_TOUCH_INTERVAL_SECS,
            "owner",
            "test",
            false,
        )
        .unwrap() else {
            panic!("login failed");
        };
        let mut stream = StreamSession::new(&root, Production, digest(&id));
        assert!(!stream.revoked());
        assert!(StreamSession::new(&root, Staging, digest(&id)).revoked());
        {
            let mut tx = Transaction::load(&root).unwrap();
            let record = &mut tx.state.sessions[0];
            assert_eq!(record.last, now - SESSION_TOUCH_INTERVAL_SECS);
            record.start = now - IDLE_SECS;
            record.last = record.start;
            tx.save().unwrap();
        }
        stream.next_check = Instant::now();
        assert!(stream.revoked());
    }

    fn loads(root: &Path) -> usize {
        HUB.loads.lock().unwrap().get(root).copied().unwrap_or(0)
    }

    #[test]
    fn open_streams_share_one_load_and_see_revocation_on_write() {
        let root = storage::tests::temp_root("stream-hub");
        init(&root, "owner", "test").unwrap();
        let now = chrono::Utc::now().timestamp() as u64;
        let AuthResult::Granted(id) =
            login(&root, Production, "a", now, "owner", "test", false).unwrap()
        else {
            panic!("login failed");
        };
        let mut streams: Vec<_> = (0..64)
            .map(|_| StreamSession::new(&root, Production, digest(&id)))
            .collect();
        std::thread::scope(|scope| {
            for stream in &mut streams {
                scope.spawn(|| assert!(!stream.revoked()));
            }
        });
        assert_eq!(loads(&root), 1);
        {
            let mut tx = Transaction::load(&root).unwrap();
            tx.state.sessions.clear();
            tx.save().unwrap();
        }
        for stream in &mut streams {
            stream.next_check = Instant::now();
            assert!(stream.revoked());
        }
        assert_eq!(loads(&root), 2);
        disable(&root).unwrap();
        streams[0].next_check = Instant::now();
        assert!(streams[0].revoked());
    }
}
