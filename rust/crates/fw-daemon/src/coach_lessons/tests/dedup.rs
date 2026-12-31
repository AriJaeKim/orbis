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
