use super::*;
use fw_core::simhash::{hamming_distance, simhash64};

const CLAIM: &str = "Check generated schema changes before publishing release artifacts";

fn candidate() -> ProposeLessonRequest {
    ProposeLessonRequest {
        claim: format!("{CLAIM}."),
        category: "engineering".into(),
        nodes: vec!["acme/orbis".into()],
        proposer: "worker".into(),
        title: None,
        op: None,
        note: None,
        expected_seq: None,
    }
}

#[test]
fn standalone_verification_never_promotes_restricted_lessons() {
    let root = crate::storage::tests::TempDir::new("coach-tier");
    let path = root.path().join("coach-lessons.json");
    let mut req = candidate();
    for actor in ["Owner", "O", "operator"] {
        req.proposer = actor.into();
        assert_eq!(
            propose_lesson_in_path(&path, &req),
            Err(CoachWriteError::InvalidInput("invalid_proposer"))
        );
    }
    assert!(!path.exists());
    for (tier, node) in [
        ("L1", "test"),
        ("L2", "test"),
        ("unknown", "Owner"),
        ("L3", "l2-approval"),
    ] {
        let original = json!({"lessons":[{
            "id":"L000001", "state":"proposed", "claim":CLAIM, "tier":tier,
            "proposer":"worker", "nodes":[node]
        }]})
        .to_string();
        fs::write(&path, &original).unwrap();
        let verify = VerifyLessonRequest {
            lesson_id: "L000001".into(),
            verifier: "reviewer".into(),
            supported: true,
            activate: Some(true),
            tier: Some("L3".into()),
            note: None,
        };
        assert_eq!(
            verify_lesson_in_path(&path, &verify),
            Err(CoachWriteError::InvalidStateTransition)
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
}

#[test]
fn stale_fingerprint_cannot_hide_a_mirrored_pending_claim() {
    let root = crate::storage::tests::TempDir::new("coach-stale-hash");
    let path = root.path().join("coach-lessons.json");
    let mut req = candidate();
    req.claim = CLAIM.into();
    let pending =
        json!({"id":"L000007","state":"l2_pending","claim":CLAIM,"category":"engineering"});
    let mut record = pending.clone();
    record["simhash64"] = json!(!simhash64(CLAIM));
    let original = json!({"lessons":[record],"pending_l2":[pending]}).to_string();
    fs::write(&path, &original).unwrap();
    assert_eq!(
        propose_lesson_in_path(&path, &req),
        Err(CoachWriteError::DuplicateLesson)
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    req.claim = "Track the latency of incoming database queries".into();
    propose_lesson_in_path(&path, &req).unwrap();
    let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(disk["lessons"][0]["simhash64"], simhash64(CLAIM));
    assert_eq!(disk["pending_l2"][0], pending);
}

#[test]
fn audit_retention_and_mirrored_pending_dedup_survive_atomic_rewrite() {
    let root = crate::storage::tests::TempDir::new("coach-history");
    let path = root.path().join("coach-lessons.json");
    let pending =
        json!({"id":"L000007","state":"l2_pending","claim":CLAIM,"category":"engineering"});
    let history: Vec<_> = (0..=MAX_AUDIT_LOG_ENTRIES).collect();
    let original =
        json!({"lessons":[pending],"pending_l2":[pending],"audit_log":history}).to_string();
    fs::write(&path, &original).unwrap();
    let mut req = candidate();
    assert_eq!(
        propose_lesson_in_path(&path, &req),
        Err(CoachWriteError::DuplicateLesson)
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    req.category = "other".into();
    let next = propose_lesson_in_path(&path, &req).unwrap();
    assert_eq!(next.lesson.id, "L000008");
    let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        disk["audit_log"].as_array().unwrap().len(),
        MAX_AUDIT_LOG_ENTRIES
    );
    assert_eq!(disk["audit_log"][0], 2);
    assert_eq!(disk["pending_l2"][0], pending);
    let snapshot = load_snapshot_from_path(&path, None).unwrap();
    assert_eq!(snapshot.pending_l2_count, Some(1));
}

#[test]
fn live_legacy_and_pending_claims_reserve_category_or_node() {
    let root = crate::storage::tests::TempDir::new("coach-dedup");
    let path = root.path().join("coach-lessons.json");
    let mut req = candidate();
    assert!((1..=12).contains(&hamming_distance(simhash64(CLAIM), simhash64(&req.claim))));
    for (list, state) in [
        ("lessons", "active"),
        ("lessons", "verified"),
        ("lessons", "proposed"),
        ("lessons", "approved"),
        ("pending_l2", "l2_pending"),
    ] {
        let mut store = json!({"lessons":[]});
        store[list] = json!([{"id":"L000002","state":state,"claim":CLAIM,
            "category":"Engineering","nodes":["acme/orbis"]}]);
        fs::write(&path, store.to_string()).unwrap();
        for (category, node) in [("engineering", "unrelated"), ("review", "acme/orbis")] {
            req.category = category.into();
            req.nodes = vec![node.into()];
            assert_eq!(
                propose_lesson_in_path(&path, &req),
                Err(CoachWriteError::DuplicateLesson)
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), store.to_string());
        }
        req.nodes.clear();
        assert!(propose_lesson_in_path(&path, &req).is_ok());
    }
}

#[test]
fn terminal_claims_release_keys_and_success_backfills_legacy_fingerprints() {
    let root = crate::storage::tests::TempDir::new("coach-hashes");
    let path = root.path().join("coach-lessons.json");
    let req = candidate();
    let legacy = "Test retry budgets under concurrent load";
    let mut lessons =
        vec![json!({"id":"L000001","state":"active","claim":legacy,"category":req.category})];
    for (i, state) in ["rejected", "retired", "rolled_back"].iter().enumerate() {
        lessons.push(json!({"id":format!("L00000{}", i+2),"state":state,"claim":CLAIM,"category":req.category}));
    }
    fs::write(&path, json!({"lessons":lessons}).to_string()).unwrap();
    propose_lesson_in_path(&path, &req).unwrap();
    let store: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(store["lessons"][0]["simhash64"], simhash64(legacy));
    assert_eq!(store["lessons"][4]["simhash64"], simhash64(&req.claim));
    assert_eq!(
        propose_lesson_in_path(&path, &req),
        Err(CoachWriteError::DuplicateLesson)
    );
}
