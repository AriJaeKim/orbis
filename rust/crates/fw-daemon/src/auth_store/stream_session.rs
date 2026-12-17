use super::*;
use std::time::{Duration, Instant};

/// A passive stream must never refresh the session's idle deadline. Keep only
/// the already authenticated digest, and fail closed if the store cannot be read.
pub(crate) struct StreamSession {
    root: PathBuf,
    environment: RuntimeEnvironment,
    hash: Hash,
    next_check: Instant,
}

impl StreamSession {
    const CHECK_INTERVAL: Duration = Duration::from_secs(2);

    pub(crate) fn new(root: &Path, environment: RuntimeEnvironment, hash: Hash) -> Self {
        Self {
            root: root.to_owned(),
            environment,
            hash,
            next_check: Instant::now(),
        }
    }

    pub(crate) fn remaining(&self) -> Duration {
        self.next_check.saturating_duration_since(Instant::now())
    }

    pub(crate) fn revoked(&mut self) -> bool {
        if !self.remaining().is_zero() {
            return false;
        }
        let Ok(tx) = Transaction::load(&self.root) else {
            return true;
        };
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        self.next_check = Instant::now() + Self::CHECK_INTERVAL;
        tx.state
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
}
