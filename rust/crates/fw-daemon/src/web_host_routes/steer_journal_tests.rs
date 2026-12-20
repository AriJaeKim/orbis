use super::*;
use crate::storage::tests::temp_root;

fn item(id: &str, target: &str) -> PromptSteerItem {
    PromptSteerItem {
        id: id.to_owned(),
        target_id: target.to_owned(),
        request_id: None,
        message: "hello".to_owned(),
        status: "waiting".to_owned(),
        created_at: "2026-12-18T00:00:00+00:00".to_owned(),
    }
}

#[test]
fn snapshot_round_trips_and_missing_file_is_empty() {
    let journal = SteerJournal::new(temp_root("steer-journal-roundtrip"));
    assert!(journal.load().unwrap().is_empty());
    let targets = vec![SteerTargetSnapshot {
        target_id: "prompt_a".to_owned(),
        pending: vec![item("steer_1", "prompt_a")],
        delivered: vec![item("steer_2", "prompt_a")],
    }];
    let guard = journal.begin().unwrap();
    journal.save(&guard, &targets).unwrap();
    assert_eq!(journal.load().unwrap(), targets);
}

#[test]
fn invalid_snapshots_disable_writes() {
    for targets in [
        vec![SteerTargetSnapshot {
            target_id: "prompt_a".to_owned(),
            pending: vec![PromptSteerItem {
                request_id: Some("bad request".to_owned()),
                ..item("steer_1", "prompt_a")
            }],
            delivered: Vec::new(),
        }],
        // Item filed under another target.
        vec![SteerTargetSnapshot {
            target_id: "prompt_a".to_owned(),
            pending: vec![item("steer_1", "prompt_b")],
            delivered: Vec::new(),
        }],
        // Duplicate ID across pending and delivered.
        vec![SteerTargetSnapshot {
            target_id: "prompt_a".to_owned(),
            pending: vec![item("steer_1", "prompt_a")],
            delivered: vec![item("steer_1", "prompt_a")],
        }],
    ] {
        let root = temp_root("steer-journal-invalid");
        let journal = SteerJournal::new(root);
        let guard = journal.begin().unwrap();
        assert!(journal.save(&guard, &targets).is_err());
        let corrupt = serde_json::to_vec(&SteerQueueFile {
            schema_version: STEER_QUEUE_SCHEMA_VERSION,
            targets,
        }).unwrap();
        std::fs::write(journal.path(), &corrupt).unwrap();
        assert!(journal.load().is_err());
        assert!(journal.save(&guard, &[]).is_err());
        assert_eq!(std::fs::read(journal.path()).unwrap(), corrupt);
    }
}
