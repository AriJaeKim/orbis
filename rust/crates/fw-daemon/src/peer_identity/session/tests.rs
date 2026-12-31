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
