use super::*;
use crate::storage::tests::temp_root;

const ORIGIN: &str = "https://app.example.com";
const NOW: u64 = 1_800_000_000;

fn paired(root: &Path, remember: bool) -> Approved {
    let grant = begin(Some(root), ORIGIN, remember, NOW).unwrap();
    approve(Some(root), &grant.grant_id, None, NOW).unwrap()
}

#[test]
fn origin_must_be_an_exact_http_origin() {
    for ok in [
        "https://app.example.com",
        "http://localhost:5173",
        "http://127.0.0.1:8080",
        "https://[::1]:8443",
        "https://xn--bcher-kva.example",
    ] {
        assert!(valid_origin(ok), "{ok}");
    }
    let long = format!("https://{}.example", "a".repeat(MAX_ORIGIN_BYTES));
    for bad in [
        "",
        "null",
        "*",
        "app.example.com",
        "ftp://app.example.com",
        "HTTPS://app.example.com",
        "https://App.example.com",
        "https://app.example.com/",
        "https://app.example.com/path",
        "https://app.example.com?x=1",
        "https://user@app.example.com",
        "https://*.example.com",
        "https://app.example.com:0",
        "https://app.example.com:65536",
        "https://app.example.com:",
        "https://.example.com",
        "https://[::1",
        "https://[zz]",
        "https://app example.com",
        long.as_str(),
    ] {
        assert!(!valid_origin(bad), "{bad}");
    }
}

#[test]
fn tokens_are_32_random_bytes_as_unpadded_base64url() {
    assert_eq!(base64url(b""), "");
    assert_eq!(base64url(b"f"), "Zg");
    assert_eq!(base64url(b"fo"), "Zm8");
    assert_eq!(base64url(b"foo"), "Zm9v");
    assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    let root = temp_root("pairing-token");
    let (a, b) = (paired(&root, false), paired(&root, false));
    assert_eq!(a.token.len(), 43);
    assert!(a.token.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
    assert_ne!(a.token, b.token);
    assert_ne!(a.session.session_id, b.session.session_id);
}

#[test]
fn ephemeral_session_lasts_twelve_hours_and_never_touches_disk() {
    let root = temp_root("pairing-ephemeral");
    let grant = begin(Some(&root), ORIGIN, false, NOW).unwrap();
    assert_eq!(grant.expires_at, NOW + GRANT_TTL_S);
    assert_eq!(pending(Some(&root), NOW), vec![grant.clone()]);
    let approved = approve(Some(&root), &grant.grant_id, None, NOW).unwrap();
    assert!(pending(Some(&root), NOW).is_empty(), "approval removes the pending request");
    assert!(!approved.session.remembered);
    assert_eq!(approved.session.origin, ORIGIN);
    assert_eq!(approved.session.expires_at, Some(NOW + SESSION_TTL_S));
    assert!(!root.join(STORE_FILE).exists());
    let last = NOW + SESSION_TTL_S - 1;
    assert_eq!(resolve(Some(&root), &approved.token, last), Some(approved.session.clone()));
    assert_eq!(resolve(Some(&root), &approved.token, last + 1), None);
    assert!(sessions(Some(&root), last + 1).unwrap().is_empty());
    assert_eq!(resolve(Some(&root), "not-a-token", NOW), None);
}

#[test]
fn a_grant_is_single_use_and_expires_after_two_minutes() {
    let root = temp_root("pairing-grant");
    let grant = begin(Some(&root), ORIGIN, false, NOW).unwrap();
    assert!(approve(Some(&root), &grant.grant_id, None, NOW).is_ok());
    let again = approve(Some(&root), &grant.grant_id, None, NOW);
    assert!(matches!(again, Err(PairingError::UnknownGrant)));
    let unknown = approve(Some(&root), "0000", None, NOW);
    assert!(matches!(unknown, Err(PairingError::UnknownGrant)));

    let late = begin(Some(&root), ORIGIN, true, NOW).unwrap();
    let expired = approve(Some(&root), &late.grant_id, None, NOW + GRANT_TTL_S);
    assert!(matches!(expired, Err(PairingError::ExpiredGrant)));
    assert!(!root.join(STORE_FILE).exists(), "an expired request stores nothing");
    assert_eq!(PairingError::ExpiredGrant.status_and_code(), (410, "pairing_grant_expired"));
    assert!(matches!(begin(Some(&root), "https://x/", false, NOW), Err(PairingError::InvalidOrigin)));
}

#[test]
fn remembered_token_persists_only_its_sha256_and_survives_reopen() {
    let root = temp_root("pairing-remembered");
    let approved = paired(&root, true);
    assert!(approved.session.remembered);
    assert_eq!(approved.session.expires_at, Some(NOW + REMEMBERED_SESSION_TTL_S));

    let text = std::fs::read_to_string(root.join(STORE_FILE)).unwrap();
    assert!(!text.contains(&approved.token), "the plaintext token must never reach disk");
    let file: serde_json::Value = serde_json::from_str(&text).unwrap();
    let row = &file["remembered"][0];
    assert_eq!(row["token_sha256"], hex::encode(Sha256::digest(approved.token.as_bytes())));
    assert_eq!(row["origin"], ORIGIN);
    assert_eq!(row.as_object().unwrap().len(), 3, "digest, origin and created_at only");
    assert!(!text.contains(&approved.session.session_id) || approved.session.session_id.is_empty());

    // A daemon restart drops all in-memory state; the remembered digest still resolves.
    memory().remove(root.as_path());
    let far_future = NOW + 10 * SESSION_TTL_S;
    assert_eq!(resolve(Some(&root), &approved.token, far_future), Some(approved.session.clone()));
    assert_eq!(sessions(Some(&root), far_future).unwrap(), vec![approved.session]);
}

#[test]
fn store_write_is_atomic_owner_only_and_takes_the_sidecar_lock() {
    let root = temp_root("pairing-atomic");
    paired(&root, true);
    assert!(root.join(LOCK_FILE).exists(), "sidecar lock file is created next to the store");
    let leftovers: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name != STORE_FILE && name != LOCK_FILE)
        .collect();
    assert!(leftovers.is_empty(), "temp file must be renamed away: {leftovers:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(root.join(STORE_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // While another writer holds the lock, a second approval waits instead of racing.
    let held = storage::store_lock(&root.join(LOCK_FILE)).unwrap();
    let dir = root.clone();
    let grant = begin(Some(&root), ORIGIN, true, NOW).unwrap();
    let worker = std::thread::spawn(move || approve(Some(&dir), &grant.grant_id, None, NOW).is_ok());
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert_eq!(load(&root).unwrap().len(), 1, "write is blocked while the lock is held");
    drop(held);
    assert!(worker.join().unwrap());
    assert_eq!(load(&root).unwrap().len(), 2);
}

#[test]
fn damaged_store_fails_closed() {
    let root = temp_root("pairing-damaged");
    let approved = paired(&root, true);
    std::fs::write(root.join(STORE_FILE), b"{not json").unwrap();
    assert_eq!(resolve(Some(&root), &approved.token, NOW), None);
    assert!(sessions(Some(&root), NOW).is_err());
    let grant = begin(Some(&root), ORIGIN, true, NOW).unwrap();
    assert!(matches!(approve(Some(&root), &grant.grant_id, None, NOW), Err(PairingError::Io(_))));
    assert_eq!(std::fs::read(root.join(STORE_FILE)).unwrap(), b"{not json", "never overwritten");
}

#[test]
fn disconnect_revokes_immediately() {
    let root = temp_root("pairing-disconnect");
    let (live, kept) = (paired(&root, false), paired(&root, true));
    let remembered = paired(&root, true);
    assert_eq!(sessions(Some(&root), NOW).unwrap().len(), 3);

    assert!(disconnect(Some(&root), &live.session.session_id).unwrap());
    assert_eq!(resolve(Some(&root), &live.token, NOW), None);
    assert!(disconnect(Some(&root), &remembered.session.session_id).unwrap());
    assert_eq!(resolve(Some(&root), &remembered.token, NOW), None);
    let text = std::fs::read_to_string(root.join(STORE_FILE)).unwrap();
    assert!(!text.contains(&hex::encode(Sha256::digest(remembered.token.as_bytes()))));

    assert!(!disconnect(Some(&root), &remembered.session.session_id).unwrap(), "already gone");
    assert!(!disconnect(Some(&root), "unknown").unwrap());
    assert_eq!(sessions(Some(&root), NOW).unwrap(), vec![kept.session.clone()]);
    assert!(resolve(Some(&root), &kept.token, NOW).is_some());
}

#[test]
fn caps_bound_pending_sessions_and_remembered() {
    let root = temp_root("pairing-caps");
    let site = |i: usize| format!("https://site{i}.example.com");
    let grants: Vec<Grant> =
        (0..MAX_PENDING_GRANTS).map(|i| begin(Some(&root), &site(i), false, NOW).unwrap()).collect();
    assert!(matches!(begin(Some(&root), ORIGIN, false, NOW), Err(PairingError::TooManyPending)));
    assert_eq!(pending(Some(&root), NOW).len(), MAX_PENDING_GRANTS);
    // Expired requests free their slots.
    assert!(begin(Some(&root), ORIGIN, false, NOW + GRANT_TTL_S).is_ok());
    assert_eq!(pending(Some(&root), NOW + GRANT_TTL_S).len(), 1);
    drop(grants);

    let fill = |remember: bool, cap: usize, at: u64| {
        for _ in 0..cap {
            let grant = begin(Some(&root), ORIGIN, remember, at).unwrap();
            approve(Some(&root), &grant.grant_id, None, at).unwrap();
        }
        let grant = begin(Some(&root), ORIGIN, remember, at).unwrap();
        approve(Some(&root), &grant.grant_id, None, at)
    };
    let at = NOW + 2 * GRANT_TTL_S;
    assert!(matches!(fill(false, MAX_SESSIONS, at), Err(PairingError::TooManySessions)));
    assert!(matches!(fill(true, MAX_REMEMBERED, at), Err(PairingError::TooManySessions)));
    assert_eq!(sessions(Some(&root), at).unwrap().len(), MAX_SESSIONS + MAX_REMEMBERED);
    assert_eq!(load(&root).unwrap().len(), MAX_REMEMBERED);
}

#[test]
fn remember_needs_a_state_directory_and_the_approver_can_override_it() {
    let grant = begin(None, ORIGIN, true, NOW).unwrap();
    assert!(matches!(approve(None, &grant.grant_id, None, NOW), Err(PairingError::RememberUnavailable)));

    let root = temp_root("pairing-override");
    let asked = begin(Some(&root), ORIGIN, true, NOW).unwrap();
    let downgraded = approve(Some(&root), &asked.grant_id, Some(false), NOW).unwrap();
    assert!(!downgraded.session.remembered);
    assert!(!root.join(STORE_FILE).exists());
    let plain = begin(Some(&root), ORIGIN, false, NOW).unwrap();
    assert!(approve(Some(&root), &plain.grant_id, Some(true), NOW).unwrap().session.remembered);
}

#[test]
fn one_origin_holds_at_most_two_pending_requests() {
    let root = temp_root("pairing-origin-cap");
    const OTHER: &str = "https://other.example.com";
    let first = begin(Some(&root), ORIGIN, false, NOW).unwrap();
    for _ in 1..MAX_PENDING_PER_ORIGIN {
        begin(Some(&root), ORIGIN, false, NOW).unwrap();
    }
    assert!(matches!(begin(Some(&root), ORIGIN, false, NOW), Err(PairingError::TooManyPending)));
    // Another origin is unaffected, and the first origin's cap is still global-cap independent.
    assert!(begin(Some(&root), OTHER, false, NOW).is_ok());
    assert_eq!(pending(Some(&root), NOW).len(), MAX_PENDING_PER_ORIGIN + 1);
    // An approved or expired request frees its slot.
    approve(Some(&root), &first.grant_id, None, NOW).unwrap();
    assert!(begin(Some(&root), ORIGIN, false, NOW).is_ok());
    assert!(matches!(begin(Some(&root), ORIGIN, false, NOW), Err(PairingError::TooManyPending)));
    assert!(begin(Some(&root), ORIGIN, false, NOW + GRANT_TTL_S).is_ok());
}

#[test]
fn remembered_connection_ends_after_thirty_days() {
    let root = temp_root("pairing-remembered-ttl");
    let approved = paired(&root, true);
    let end = NOW + REMEMBERED_SESSION_TTL_S;
    assert_eq!(REMEMBERED_SESSION_TTL_S, 30 * 24 * 60 * 60);
    assert_eq!(approved.session.expires_at, Some(end));
    // Valid through the last second, also after a restart drops in-memory state.
    memory().remove(root.as_path());
    assert_eq!(resolve(Some(&root), &approved.token, end - 1), Some(approved.session.clone()));
    assert_eq!(sessions(Some(&root), end - 1).unwrap(), vec![approved.session]);
    // Rejected and no longer listed once the thirty days are over.
    assert_eq!(resolve(Some(&root), &approved.token, end), None);
    assert!(sessions(Some(&root), end).unwrap().is_empty());
    assert_eq!(load(&root).unwrap().len(), 1, "reading never rewrites the store");
    // The next remembered approval drops the expired row from disk.
    let grant = begin(Some(&root), ORIGIN, true, end).unwrap();
    let fresh = approve(Some(&root), &grant.grant_id, None, end).unwrap();
    let rows = load(&root).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].token_sha256, hex::encode(Sha256::digest(fresh.token.as_bytes())));
}

#[test]
fn remembered_cache_tracks_peer_replacement_and_removal() {
    let root = temp_root("pairing-peer");
    let approved = paired(&root, true);
    let resolve_now = || resolve(Some(&root), &approved.token, NOW);
    assert!(resolve_now().is_some());
    let path = store_path(&root);
    let original = std::fs::read(&path).unwrap();
    storage::atomic_private(&path, br#"{"schema_version":1,"remembered":[]}"#).unwrap();
    assert!(resolve_now().is_none());
    storage::atomic_private(&path, &original).unwrap();
    assert!(resolve_now().is_some());
    std::fs::remove_file(&path).unwrap();
    assert!(resolve_now().is_none());
}
