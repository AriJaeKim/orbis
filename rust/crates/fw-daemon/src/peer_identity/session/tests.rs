use super::*;
use crate::peer_identity::keys::HostKeyStore;

#[test]
fn svid_window_crosses_words_and_rejects_duplicates_and_evicted_sequences() {
    let mut w = ReplayWindow::default();
    for seq in [0, 1, 63, 64, 65, 127, 128, 2047, 3, 101] {
        w.record(seq).unwrap();
        assert!(w.record(seq).is_err());
    }
    for seen in [0, 1, 3, 63, 64, 65, 101, 127, 128, 2047] {
        assert!(w.record(seen).is_err());
    }
    w.record(2050).unwrap();
    assert!(w.record(2).is_err()); // unseen, exactly 2048 behind
    assert!(w.record(3).is_err());
    w.record(4).unwrap();
    w.record(u128::MAX).unwrap();
    w.record(u128::MAX - 2047).unwrap();
    assert!(w.record(u128::MAX - 2048).is_err());
    assert!(w.record(u128::MAX).is_err());
}

#[test]
fn svid_lifetime_runs_through_sleep_and_rejects_clock_failure() {
    assert!(fresh(1234, 1234 + 899_999, TTL_MS));
    assert!(!fresh(1234, 1234 + 900_000, TTL_MS));
    assert!(!fresh(1234, 0, TTL_MS));
    assert!(!fresh(1234, 1233, TTL_MS));
    assert!(!fresh(0, 1, TTL_MS));
}

#[test]
fn svid_mint_expiry_revocation_and_lost_ram_fail_closed() {
    let sender = crate::storage::tests::temp_root("svid-sender");
    let root = crate::storage::tests::temp_root("svid-receiver");
    let now = 1_780_000_000;
    let key = HostKeyStore::load_or_create(&sender, "alpha", now).unwrap();
    PeerTrustStore::pin_peer(&root, "alpha", None, key.public_key(), None, now).unwrap();
    let request = CanonicalRequest {
        method: "GET",
        path: "/v1/peers?scope=local",
        raw_body: b"",
    };
    let legacy = key.sign_request(request, "beta", now, [3; 16]).unwrap();
    let verified =
        super::super::verify_incoming_envelope(&root, "beta", &legacy, request, now, 60).unwrap();
    let pair = (root.clone(), "alpha".into());
    let issue = || {
        let id = mint(&root, &verified, now).unwrap();
        key.sign_as(request, "beta", now, [1; 16], &id).unwrap()
    };
    let check = |env: &PeerEnvelope| verify(&root, "beta", env, request, now, 60);
    let expired = issue();
    INBOUND.lock().unwrap().get_mut(&pair).unwrap()[0].minted_ms = 0;
    assert!(matches!(
        check(&expired),
        Err(PeerVerifyError::UnknownSession)
    ));
    let lost = issue();
    INBOUND.lock().unwrap().remove(&pair);
    assert!(matches!(check(&lost), Err(PeerVerifyError::UnknownSession)));
    let old = issue();
    PeerTrustStore::unpin_peer(&root, "alpha").unwrap();
    PeerTrustStore::pin_peer(&root, "alpha", None, key.public_key(), None, now).unwrap();
    assert!(matches!(check(&old), Err(PeerVerifyError::UnknownSession)));
    let revoked = issue();
    PeerTrustStore::revoke_key(&root, "alpha", key.key_id(), now).unwrap();
    assert!(matches!(
        check(&revoked),
        Err(PeerVerifyError::Trust(
            super::super::TrustStoreError::KeyRevoked
        ))
    ));
    assert!(mint(&root, &verified, now).is_none());
}

#[test]
fn outbound_cache_caps_at_max_and_evicts_lru_and_rekey_replaces_in_place() {
    let root = Path::new("/tmp/svid-outbound-cap");
    let mut cache = OutboundCache::default();
    let key_a = "11".repeat(KEY_ID_DIGEST_BYTES);
    let key_b = "22".repeat(KEY_ID_DIGEST_BYTES);
    let make_head = |key: &str, idx: usize| {
        let id = format!("{PREFIX}{key}.{:032x}", idx);
        (format!("HTTP/1.1 200 OK\r\n{HEADER}: {id}\r\n\r\n").into_bytes(), id)
    };
    let now = 10_000;
    for i in 0..MAX_OUTBOUND_SESSIONS {
        let (head, _) = make_head(&key_a, i);
        cache.learn_at(root, &format!("peer-{i}"), 200, &head, now);
    }
    assert_eq!(cache.entries.len(), MAX_OUTBOUND_SESSIONS);

    // Touch peer-0 so peer-1 becomes the least-recently-used entry.
    assert!(cache.next_at(root, "peer-0", &key_a, now + 1).is_some());
    let (head_extra, id_extra) = make_head(&key_a, MAX_OUTBOUND_SESSIONS);
    cache.learn_at(root, "peer-extra", 200, &head_extra, now + 2);
    assert_eq!(cache.entries.len(), MAX_OUTBOUND_SESSIONS);
    assert!(cache.entries.contains_key(&(root.into(), "peer-0".into())));
    assert!(!cache.entries.contains_key(&(root.into(), "peer-1".into())));
    assert_eq!(
        cache.entries.get(&(root.into(), "peer-extra".into())).map(|s| s.id.as_str()),
        Some(id_extra.as_str())
    );

    // Re-keying an existing peer replaces its SVID without evicting any other peer.
    let (rekey_head, rekey_id) = make_head(&key_b, 999);
    cache.learn_at(root, "peer-2", 200, &rekey_head, now + 3);
    assert_eq!(cache.entries.len(), MAX_OUTBOUND_SESSIONS);
    assert!(cache.entries.contains_key(&(root.into(), "peer-0".into())));
    assert_eq!(
        cache.entries.get(&(root.into(), "peer-2".into())).map(|s| s.id.as_str()),
        Some(rekey_id.as_str())
    );
    assert!(cache.next_at(root, "peer-2", &key_a, now + 4).is_none());
    assert!(cache.next_at(root, "peer-2", &key_b, now + 4).is_some());
}

#[test]
fn inbound_mint_evicts_oldest_svid_on_capacity_and_rekey() {
    let sender = crate::storage::tests::temp_root("svid-rekey-sender");
    let root = crate::storage::tests::temp_root("svid-rekey-receiver");
    let now = 1_780_000_000;
    let key = HostKeyStore::load_or_create(&sender, "alpha", now).unwrap();
    PeerTrustStore::pin_peer(&root, "alpha", None, key.public_key(), None, now).unwrap();
    let request = CanonicalRequest {
        method: "GET",
        path: "/v1/peers?scope=local",
        raw_body: b"",
    };
    let signed = key.sign_request(request, "beta", now, [7; 16]).unwrap();
    let verified =
        super::super::verify_incoming_envelope(&root, "beta", &signed, request, now, 60).unwrap();
    let pair = (root.clone(), "alpha".into());
    let base_ms = SystemBootClock.boot_ms();
    assert!(base_ms > MAX_PER_PEER as u64, "boot clock must be initialized");
    let mut ids = Vec::new();
    for i in 0..=MAX_PER_PEER {
        let id = mint(&root, &verified, now).unwrap();
        if i < MAX_PER_PEER {
            let mut sessions = INBOUND.lock().unwrap();
            sessions.get_mut(&pair).unwrap()[i].minted_ms =
                base_ms - (MAX_PER_PEER - i) as u64;
        }
        ids.push(id);
    }
    let oldest_env = key.sign_as(request, "beta", now, [1; 16], &ids[0]).unwrap();
    let newest_env = key.sign_as(request, "beta", now, [2; 16], &ids[MAX_PER_PEER]).unwrap();
    assert!(matches!(
        verify(&root, "beta", &oldest_env, request, now, 60),
        Err(PeerVerifyError::UnknownSession)
    ));
    assert!(verify(&root, "beta", &newest_env, request, now, 60).is_ok());
    assert_eq!(INBOUND.lock().unwrap().get(&pair).unwrap().len(), MAX_PER_PEER);

    // Re-keying rotates out old-key SVIDs and keeps only the new key's SVID.
    let (new_key, _) = HostKeyStore::rotate(&sender, "alpha", now + 1).unwrap();
    PeerTrustStore::rotate_peer_key(&root, "alpha", new_key.public_key(), None, 60, now + 1).unwrap();
    let new_signed = new_key.sign_request(request, "beta", now + 1, [8; 16]).unwrap();
    let new_verified =
        super::super::verify_incoming_envelope(&root, "beta", &new_signed, request, now + 1, 60).unwrap();
    let new_id = mint(&root, &new_verified, now + 1).unwrap();
    let grants = INBOUND.lock().unwrap();
    let peer_grants = grants.get(&pair).unwrap();
    assert_eq!(peer_grants.len(), 1);
    assert_eq!(peer_grants[0].id, new_id);
}
