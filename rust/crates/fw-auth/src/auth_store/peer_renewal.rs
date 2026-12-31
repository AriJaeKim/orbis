//! Renewal of an expired linked-computer session.
//!
//! The session record is the enrollment. It outlives the short session lifetime, but on its own it
//! authorizes nothing: `State::active` still ends the session after `IDLE_SECS` or `ABSOLUTE_SECS`.
//! The caller must first verify a fresh signature from the owner-pinned host key of `peer_id`.
//! Logout, recovery, login being disabled and peer revocation remove the record, so none of them
//! can be undone by a renewal.
use super::*;

/// A linked computer that stayed away longer than this must be linked again.
pub const PEER_ENROLLMENT_IDLE_SECS: u64 = 90 * 24 * 60 * 60;

pub(super) fn renewable(session: &Session, epoch: u64, now: u64) -> bool {
    session.peer
        && session.peer_source.is_some()
        && session.environment.is_some()
        && session.epoch == epoch
        // A clock that moved back must not end an enrollment.
        && now.saturating_sub(session.last) < PEER_ENROLLMENT_IDLE_SECS
}

/// Restart the lifetime of the session `id`. `peer_id` is the verified signer. The first renewal
/// binds the record to it, and no other computer can renew that record afterwards.
pub fn renew_peer(
    root: &Path,
    environment: RuntimeEnvironment,
    source: &str,
    now: u64,
    id: &str,
    peer_id: &str,
) -> io::Result<bool> {
    let mut tx = Transaction::load(root)?;
    let s = &mut tx.state;
    let Some(index) = s.session_index(environment, &digest(id), None, true) else {
        return Ok(false);
    };
    let session = &s.sessions[index];
    if session.peer_source != Some(digest(source))
        || !renewable(session, s.session_epoch, now)
        || session.peer_id.as_deref().is_some_and(|bound| !bound.eq_ignore_ascii_case(peer_id))
    {
        return Ok(false);
    }
    // Move to the end: a full store drops the oldest record first.
    let mut session = s.sessions.remove(index);
    session.peer_id = Some(peer_id.to_ascii_lowercase());
    session.start = now;
    session.last = now;
    s.sessions.push(session);
    tx.save()?;
    Ok(true)
}

/// End every session that `peer_id` has renewed. Returns how many were removed.
pub fn revoke_peer(root: &Path, peer_id: &str) -> io::Result<usize> {
    let mut tx = Transaction::load(root)?;
    let before = tx.state.sessions.len();
    tx.state.sessions.retain(|session| {
        session.peer_id.as_deref().is_none_or(|bound| !bound.eq_ignore_ascii_case(peer_id))
    });
    let removed = before - tx.state.sessions.len();
    if removed > 0 {
        tx.save()?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use RuntimeEnvironment::{Production, Staging};

    const PEER: &str = "worker.example.org";
    const SOURCE: &str = "100.64.0.1";
    const PASS: &str = "first test password";
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;

    fn linked(now: u64) -> (PathBuf, String) {
        let (root, _) = super::super::tests::fixture();
        let id = link(&root, now);
        (root, id)
    }
    fn link(root: &Path, now: u64) -> String {
        match issue(root, Production, SOURCE, now, "owner", PASS, None).unwrap() {
            AuthResult::Granted(id) => id,
            _ => panic!("peer login refused"),
        }
    }
    fn valid(root: &Path, now: u64, id: &str) -> bool {
        check_session(root, Production, SOURCE, now, Some(id), false, true).unwrap().0
    }
    fn renew(root: &Path, now: u64, id: &str) -> bool {
        renew_peer(root, Production, SOURCE, now, id, PEER).unwrap()
    }

    #[test]
    fn enrolled_peer_renews_after_idle_and_absolute_expiry() {
        let (root, id) = linked(1);
        let idle = 1 + 31 * MINUTE;
        assert!(!valid(&root, idle, &id), "a renewal, not a longer session");
        assert!(renew(&root, idle, &id));
        assert!(valid(&root, idle, &id));
        let old = idle + 13 * HOUR;
        assert!(!valid(&root, old, &id));
        assert!(renew(&root, old, &id));
        assert!(valid(&root, old + 29 * MINUTE, &id));
        assert!(!valid(&root, old + 13 * HOUR, &id));
        // A stepped-back clock refuses the session until a renewal rewrites its times.
        assert!(!valid(&root, old - HOUR, &id));
        assert!(renew(&root, old - HOUR, &id) && valid(&root, old - HOUR, &id));
    }

    #[test]
    fn a_later_login_keeps_an_expired_enrollment_but_not_an_expired_browser() {
        let (root, id) = linked(1);
        assert!(matches!(
            login(&root, Production, "local", 1, "owner", PASS, false).unwrap(),
            AuthResult::Granted(_)
        ));
        let later = 1 + 13 * HOUR;
        let other = link(&root, later);
        let sessions = Transaction::load(&root).unwrap().state.sessions;
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().all(|s| s.peer));
        assert!(renew(&root, later, &id) && valid(&root, later, &other));
        // The record itself ends after a long absence.
        let gone = later + PEER_ENROLLMENT_IDLE_SECS;
        assert!(!renew(&root, gone, &id));
        link(&root, gone);
        assert_eq!(Transaction::load(&root).unwrap().state.sessions.len(), 1);
    }

    #[test]
    fn renewal_keeps_source_environment_and_signer_restrictions() {
        let (root, id) = linked(1);
        let later = 1 + 13 * HOUR;
        let attempt = |environment, source, peer| {
            renew_peer(&root, environment, source, later, &id, peer).unwrap()
        };
        assert!(!attempt(Staging, SOURCE, PEER));
        assert!(!attempt(Production, "100.64.0.9", PEER));
        assert!(!renew_peer(&root, Production, SOURCE, later, "unknown", PEER).unwrap());
        assert!(attempt(Production, SOURCE, PEER));
        assert!(!attempt(Production, SOURCE, "other.example.org"));
        let AuthResult::Granted(browser) =
            login(&root, Production, SOURCE, later, "owner", PASS, true).unwrap()
        else {
            panic!("browser login refused")
        };
        assert!(!renew(&root, later, &browser), "a browser session is never an enrollment");
    }

    #[test]
    fn logout_recovery_and_revocation_end_the_enrollment() {
        let later = 1 + 13 * HOUR;
        let (root, id) = linked(1);
        check_session(&root, Production, SOURCE, later, Some(&id), true, true).unwrap();
        assert!(!renew(&root, later, &id));

        let id = link(&root, later);
        assert!(renew(&root, later, &id));
        assert_eq!(revoke_peer(&root, "other.example.org").unwrap(), 0);
        assert_eq!(revoke_peer(&root, PEER).unwrap(), 1);
        assert!(!valid(&root, later, &id) && !renew(&root, later, &id));

        let id = link(&root, later);
        let mut tx = Transaction::load(&root).unwrap();
        tx.state.rotate("second test password").unwrap();
        tx.save().unwrap();
        drop(tx);
        assert!(!renew(&root, later, &id));
    }
}
