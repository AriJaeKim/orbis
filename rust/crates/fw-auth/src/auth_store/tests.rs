use super::*;
use RuntimeEnvironment::{Production, Staging};
const USER: &str = "owner";
const PASS: &str = "first test password";
#[test]
fn pairing_code_expires_rotates_and_respects_lockout_and_logout() {
    let (root, _) = fixture();
    let owner = issue(&root);
    let mint = || pairing_code(&root, Production, 1, &owner).unwrap().unwrap();
    let redeem = |code: &str, now, source: &str| {
        redeem_pairing(&root, Production, source, || now, code).unwrap()
    };
    let old = mint();
    let code = mint();
    assert!(matches!(redeem(&old, 1, "a"), AuthResult::Denied));
    assert!(matches!(
        redeem(&code, 1 + PAIRING_TTL_SECS, "b"),
        AuthResult::Denied
    ));
    assert!(matches!(
        redeem_pairing(&root, Staging, "c", || 1, &code).unwrap(),
        AuthResult::Denied
    ));
    for _ in 0..LOCKOUT_THRESHOLD {
        let _ = redeem("bad", 1, "d");
    }
    assert!(matches!(redeem(&code, 1, "d"), AuthResult::Locked));
    session(&root, Production, "local", 1, Some(&owner), true).unwrap();
    assert!(matches!(redeem(&code, 1, "e"), AuthResult::Denied));
}

#[test]
fn auth_lock_unlocks_on_drop_even_with_duplicated_handle() {
    let root = crate::storage::tests::temp_root("fw-auth-lock");
    let dir = directory(&root);
    fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(DIR_MODE)).unwrap();
    }
    let guard = lock(&dir).unwrap();
    let dup = guard.0.try_clone().unwrap();
    let probe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("auth.lock"))
        .unwrap();
    assert!(matches!(
        probe.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(guard);
    probe
        .try_lock()
        .expect("dropping the guard must release the lock despite the duplicate");
    drop(dup);
    let _ = fs::remove_dir_all(&root);
}
pub(super) fn fixture() -> (PathBuf, Vec<String>) {
    let root = storage::tests::temp_root("auth-store");
    let codes = init(&root, USER, PASS).unwrap();
    (root, codes)
}
fn issue(root: &Path) -> String {
    let AuthResult::Granted(id) = login(root, Production, "a", 1, USER, PASS, false).unwrap()
    else {
        panic!("login failed")
    };
    id
}
#[test]
fn roundtrip_and_integrity() {
    let key = random().unwrap();
    let data = seal(&key, b"example").unwrap();
    assert_eq!(open(&key, &mut data.clone()).unwrap(), b"example");
    assert!(open(&random().unwrap(), &mut data.clone()).is_err());
    for pos in [
        0,
        MAGIC.len(),
        HEADER_BYTES - 1,
        HEADER_BYTES,
        data.len() - 1,
    ] {
        let mut bad = data.clone();
        bad[pos] ^= 1;
        assert!(open(&key, &mut bad).is_err());
    }
    assert!(open(&key, &mut []).is_err());
}
#[test]
fn rollback_and_break_glass() {
    let (root, _) = fixture();
    let path = directory(&root).join(STORE);
    let old = fs::read(&path).unwrap();
    issue(&root);
    fs::write(&path, old).unwrap();
    assert!(Transaction::load(&root).is_err());
    assert!(enabled(&root).unwrap());
    fs::remove_file(path).unwrap();
    assert!(!enabled(&root).unwrap());
}
fn lock_after_first_failure(root: &Path, source: &str, now: u64) {
    for _ in 2..LOCKOUT_THRESHOLD {
        assert!(matches!(
            recover(root, source, now, "bad", "new").unwrap(),
            AuthResult::Denied
        ));
    }
    assert!(matches!(
        recover(root, source, now, "bad", "new").unwrap(),
        AuthResult::Locked
    ));
}
#[test]
fn recovery_rotates_once_and_revokes() {
    let (root, codes) = fixture();
    assert_eq!(codes.len(), CODE_COUNT);
    let id = issue(&root);
    let before = Transaction::load(&root).unwrap();
    let epoch = before.state.session_epoch;
    let key = before.key.clone();
    drop(before);
    assert!(
        session(&root, Production, "a", 2, Some(&id), false)
            .unwrap()
            .0
    );
    assert!(matches!(
        login(&root, Production, "a", 3, "wrong", PASS, false).unwrap(),
        AuthResult::Denied
    ));
    lock_after_first_failure(&root, "a", 4);
    assert!(matches!(
        recover(&root, "a", 4, &codes[0], "new").unwrap(),
        AuthResult::Locked
    ));
    let pasted = format!("  {}\n", codes[0].replace('-', " ").to_uppercase());
    let AuthResult::Granted(fresh) = recover(&root, "b", 4, &pasted, "new").unwrap() else {
        panic!("recovery failed")
    };
    assert_eq!(fresh.len(), CODE_COUNT);
    assert_ne!(codes, fresh);
    assert!(matches!(
        recover(&root, "b", 4, &codes[0], "reuse").unwrap(),
        AuthResult::Denied
    ));
    lock_after_first_failure(&root, "b", 5);
    assert!(matches!(
        recover(&root, "b", 5, &fresh[0], "new").unwrap(),
        AuthResult::Locked
    ));
    assert!(matches!(
        login(&root, Production, "b", 5, USER, "new", false).unwrap(),
        AuthResult::Locked
    ));
    assert_eq!(
        session(&root, Production, "a", 4, Some(&id), false).unwrap(),
        (false, 0)
    );
    let after = Transaction::load(&root).unwrap();
    assert_eq!(after.key, key);
    assert_eq!(after.state.session_epoch, epoch + 1);
}
#[test]
fn progressive_backoff_and_host_reset() {
    let (root, _) = fixture();
    let mut now = 1;
    for _ in 1..LOCKOUT_THRESHOLD {
        assert!(matches!(
            recover(&root, "a", now, "bad", "new").unwrap(),
            AuthResult::Denied
        ));
        assert_eq!(
            session(&root, Production, "a", now, None, false).unwrap().1,
            0
        );
    }
    for delay in [30, 60, 120, 240, 480, 900, 900] {
        assert!(matches!(
            login(&root, Production, "a", now, USER, "wrong", false).unwrap(),
            AuthResult::Locked
        ));
        assert!(matches!(
            login(&root, Production, "a", now, USER, PASS, false).unwrap(),
            AuthResult::Locked
        ));
        assert_eq!(
            session(&root, Production, "a", now, None, false).unwrap().1,
            delay
        );
        assert_eq!(
            session(&root, Production, "b", now, None, false).unwrap().1,
            0
        );
        now += delay;
    }
    reset_password(&root, "new").unwrap();
    assert_eq!(
        session(&root, Production, "a", now - 1, None, false)
            .unwrap()
            .1,
        0
    );
    disable(&root).unwrap();
    assert!(!enabled(&root).unwrap());
}
#[test]
fn grouped_digest_accepts_unhyphenated_paste() {
    let (root, codes) = fixture();
    let mut tx = Transaction::load(&root).unwrap();
    let (salt, hash) = &mut tx.state.recovery[0];
    *hash = recovery_hash(salt, &codes[0]);
    tx.save().unwrap();
    drop(tx);
    let pasted = codes[0].replace('-', "").to_uppercase();
    assert!(matches!(
        recover(&root, "a", 1, &pasted, "new").unwrap(),
        AuthResult::Granted(_)
    ));
}
#[test]
fn concurrent_pairing_redemption_has_one_winner() {
    let (root, _) = fixture();
    let owner = issue(&root);
    let code = pairing_code(&root, Production, 1, &owner)
        .unwrap()
        .unwrap()
        .to_ascii_uppercase();
    let barrier = std::sync::Barrier::new(2);
    let redeem = || {
        barrier.wait();
        redeem_pairing(&root, Production, "peer", || 2, &code).unwrap()
    };
    std::thread::scope(|scope| {
        let other = scope.spawn(redeem);
        assert!(matches!(
            (redeem(), other.join().unwrap()),
            (AuthResult::Granted(_), AuthResult::Denied)
                | (AuthResult::Denied, AuthResult::Granted(_))
        ));
    });
    let tx = Transaction::load(&root).unwrap();
    assert_eq!(tx.state.sessions.iter().filter(|s| s.peer).count(), 1);
    assert!(tx.state.pairing.is_none());
}

#[test]
fn concurrent_recovery_has_one_winner() {
    let (root, codes) = fixture();
    let recover_once = || {
        matches!(
            recover(&root, "a", 1, &codes[0], "replacement").unwrap(),
            AuthResult::Granted(_)
        )
    };
    std::thread::scope(|scope| {
        let other = scope.spawn(recover_once);
        assert_ne!(recover_once(), other.join().unwrap());
    });
}

#[test]
fn oversized_store_fails_closed() {
    let (root, _) = fixture();
    fs::write(
        directory(&root).join(STORE),
        vec![0; MAX_AUTH_STORE_BYTES + 1],
    )
    .unwrap();
    assert!(enabled(&root).unwrap());
    assert!(Transaction::load(&root).is_err());
}

#[test]
fn shared_store_rejects_foreign_and_unscoped_sessions() {
    let (root, _) = fixture();
    for (issuer, other) in [(Production, Staging), (Staging, Production)] {
        let AuthResult::Granted(id) = login(&root, issuer, "a", 1, USER, PASS, false).unwrap()
        else {
            panic!("login failed")
        };
        let valid = |env| session(&root, env, "a", 2, Some(&id), false).unwrap().0;
        assert!(!valid(other));
        session(&root, other, "a", 2, Some(&id), true).unwrap();
        assert!(valid(issuer));

        // Serialize a record without the environment field, as before the migration.
        let mut tx = Transaction::load(&root).unwrap();
        tx.state.sessions.last_mut().unwrap().environment = None;
        tx.save().unwrap();
        drop(tx);
        assert!(!valid(issuer));
        assert!(!valid(other));
    }
}

#[test]
fn session_touch_is_throttled() {
    let (root, _) = fixture();
    let id = issue(&root);
    let path = directory(&root).join(STORE);
    let before = fs::read(&path).unwrap();
    let due = 1 + SESSION_TOUCH_INTERVAL_SECS;
    assert!(
        session(&root, Production, "a", due - 1, Some(&id), false)
            .unwrap()
            .0
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(
        session(&root, Production, "a", due, Some(&id), false)
            .unwrap()
            .0
    );
    assert_eq!(
        Transaction::load(&root).unwrap().state.sessions[0].last,
        due
    );
}
#[test]
fn old_session_records_keep_the_idle_timeout() {
    let (root, _) = fixture();
    issue(&root);
    let tx = Transaction::load(&root).unwrap();
    let mut record = serde_json::to_value(&tx.state.sessions[0]).unwrap();
    record.as_object_mut().unwrap().remove("stay_logged_in");
    let legacy: Session = serde_json::from_value(record).unwrap();
    assert!(State::active(
        &legacy,
        tx.state.session_epoch,
        legacy.last + IDLE_SECS - 1
    ));
    assert!(!State::active(
        &legacy,
        tx.state.session_epoch,
        legacy.last + IDLE_SECS
    ));
}
#[test]
fn logout_removes_persistent_session_even_during_clock_rollback() {
    let (root, _) = fixture();
    let login_at = 1_000;
    let AuthResult::Granted(id) =
        login(&root, Production, "a", login_at, USER, PASS, true).unwrap()
    else {
        panic!("persistent login failed");
    };
    // Simulate clock rollback (now < session.last) so active() is false during logout.
    let rolled_back_at = login_at - 100;
    assert!(
        !session(&root, Production, "a", rolled_back_at, Some(&id), true)
            .unwrap()
            .0
    );
    // When the clock moves forward again, the logged-out session must stay revoked.
    assert!(
        !session(&root, Production, "a", login_at + 10, Some(&id), false)
            .unwrap()
            .0
    );
}

#[test]
fn idle_and_absolute_expiry() {
    let (root, _) = fixture();
    let id = issue(&root);
    assert!(
        !session(&root, Production, "a", 1 + IDLE_SECS, Some(&id), false)
            .unwrap()
            .0
    );
    let mut tx = Transaction::load(&root).unwrap();
    tx.state.sessions[0].last = ABSOLUTE_SECS;
    assert!(!State::active(
        &tx.state.sessions[0],
        tx.state.session_epoch,
        1 + ABSOLUTE_SECS
    ));
}

#[test]
fn expired_sessions_are_pruned_before_evicting_live_sessions() {
    let (root, _) = fixture();
    let now = 1 + IDLE_SECS;
    let grant = |at, browser| {
        let tx = Transaction::load(&root).unwrap();
        let AuthResult::Granted(id) =
            grant_session(tx, Production, digest("a"), at, browser).unwrap()
        else {
            panic!("session grant failed")
        };
        id
    };
    let persistent = grant(1, Some(true));
    let peer = grant(1, None);
    for _ in 2..MAX_SESSIONS {
        grant(1, Some(false));
    }
    // Refresh the peer while the ordinary browser sessions sit idle.
    assert!(
        check_session(&root, Production, "a", now - 1, Some(&peer), false, true)
            .unwrap()
            .0
    );
    grant(now, Some(false));
    let tx = Transaction::load(&root).unwrap();
    assert_eq!(tx.state.sessions.len(), 3);
    for (id, is_peer) in [(persistent, false), (peer, true)] {
        assert!(
            tx.state
                .session_index(Production, &digest(&id), Some(now), is_peer)
                .is_some()
        );
    }
}
