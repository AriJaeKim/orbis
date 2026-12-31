use super::*;

#[test]
fn peer_lease_requires_local_promotion() {
    let dir = crate::storage::tests::TempDir::new("peer-intake");
    let mut db = Ledger::open(dir.path()).unwrap();
    db.propose(serde_json::from_value(json!({"source":"manual", "title":"Audit"})).unwrap())
        .unwrap();
    let record = serde_json::from_value(json!({
        "term":1, "rev":1, "fence":1, "item":digest("orbis", "Audit"),
        "status":"in_progress", "worker":"w", "node":"peer",
        "lease_id":lease_digest("lease"), "ttl_ms":60000
    }))
    .unwrap();
    let lead = Leadership {
        term: 1,
        node_id: "local".into(),
        peers: BTreeMap::new(),
        items: BTreeMap::from([("BL-0001".into(), record)]),
    };
    assert!(!db.write(|tx| adopt(tx, &lead, &Utc::now)).unwrap());
    assert!(
        db.0.prepare(
            "SELECT 1 FROM backlog_items WHERE status='proposed' AND claim_lease_id IS NULL"
        )
        .unwrap()
        .exists([])
        .unwrap()
    );
    assert!(
        !db.0
            .prepare("SELECT 1 FROM replicated_claims")
            .unwrap()
            .exists([])
            .unwrap()
    );
    db.promote("BL-0001", Default::default()).unwrap();
    assert!(db.write(|tx| adopt(tx, &lead, &Utc::now)).unwrap());
    assert!(
        db.0.prepare(
            "SELECT 1 FROM backlog_items WHERE status='in_progress' AND claim_lease_id IS NOT NULL"
        )
        .unwrap()
        .exists([])
        .unwrap()
    );
}
