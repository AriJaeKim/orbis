use super::*;
use super::super::model::DELEGATES_DIR;
use fw_contract::delegation_contract::{
    CapabilityGrant, DELEGATION_CONTRACT_VERSION, ExecutionRole, MAX_DELEGATION_DEPTH,
    ReceiptStatus, ResultReceipt, TaskPacket,
};
use serde_json::json;

fn packet() -> TaskPacket {
    serde_json::from_value(json!({
        "version": DELEGATION_CONTRACT_VERSION,
        "task_id": "task-7",
        "objective": "Fix the parser",
        "scope": {"project": "fleet-watch", "write_paths": ["rust/crates/fw-core"]},
    }))
    .unwrap()
}

fn receipt(status: ReceiptStatus, blockers: Vec<String>) -> ResultReceipt {
    ResultReceipt {
        version: DELEGATION_CONTRACT_VERSION,
        task_id: "task-7".into(),
        attempt: 1,
        status,
        head_sha: None,
        changed_paths: vec!["rust/crates/fw-core/src/lib.rs".into()],
        checks: vec![],
        evidence_refs: vec![],
        unverified: vec![],
        blockers,
        summary: "parser fixed".into(),
        provider: Some("forged".into()),
        model: None,
        effort: None,
        duration_ms: None,
    }
}

fn legacy_file(root: &std::path::Path, id: &str, extra: serde_json::Value) {
    let mut delegate = json!({
        "id": id, "parent_thread_id": "parent-1", "provider": "codex",
        "model": "gpt-5.3-codex", "worktree": null, "state": "completed",
        "summary": "done", "updated_at": "2026-12-06T10:00:00+00:00",
    });
    delegate.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let envelope = json!({
        "pending_delivery": true, "schema_version": STORE_SCHEMA_VERSION, "delegate": delegate,
    });
    let path = root.join(SESSIONS_DIR).join(DELEGATES_DIR).join(format!("{id}.json"));
    std::fs::write(path, serde_json::to_vec(&envelope).unwrap()).unwrap();
}

#[test]
fn legacy_delegate_records_load_as_depth_one_workers() {
    let root = temp_root("fw-delegates-legacy-lineage");
    let store = ThreadStore::open(&root).unwrap();
    new_thread(&store, "parent-1");
    legacy_file(&root, "del-legacy", json!({}));
    let run = store.get_delegate("del-legacy").unwrap();
    assert_eq!(run.execution_role, ExecutionRole::Worker);
    assert_eq!(run.delegation_depth, MAX_DELEGATION_DEPTH);
    assert_eq!(run.capability_grant, CapabilityGrant::WORKER_DEFAULT);
    assert!(run.task_packet.is_none() && run.result_receipt.is_none());
    assert!(store.delivery_pending("del-legacy").unwrap());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tampered_lineage_fails_closed_on_read() {
    let root = temp_root("fw-delegates-tampered-lineage");
    let store = ThreadStore::open(&root).unwrap();
    new_thread(&store, "parent-1");
    for (id, extra) in [
        ("del-orch", json!({"execution_role": "orchestrator"})),
        ("del-deep", json!({"delegation_depth": 2})),
        ("del-root", json!({"delegation_depth": 0})),
        ("del-merge", json!({"capability_grant": {"read": true, "merge": true}})),
        ("del-publish", json!({"capability_grant": {"publish": true}})),
        ("del-fanout", json!({"capability_grant": {"delegate": true}})),
    ] {
        legacy_file(&root, id, extra);
        assert!(
            matches!(store.get_delegate(id), Err(StoreError::Corrupt(_))),
            "{id} must fail closed"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn lineage_packet_and_receipt_survive_restart() {
    let root = temp_root("fw-delegates-lineage-restart");
    let t1 = fixed_time("2026-12-06T10:00:00Z");
    let t2 = fixed_time("2026-12-06T10:05:00Z");
    {
        let store = ThreadStore::open(&root).unwrap();
        new_thread(&store, "parent-1");
        let input = |id: &str| NewDelegate {
            id: Some(id.into()),
            parent_thread_id: "parent-1".into(),
            provider: "codex".into(),
            model: "gpt-5.3-codex".into(),
            worktree: None,
        };
        let lineage = DelegateLineage {
            prompt_fingerprint: None,
            seat_id: Some("seat-a".into()),
            root_task_id: Some("task-7".into()),
            parent_run_id: None,
            delegation_depth: MAX_DELEGATION_DEPTH,
            capability_grant: CapabilityGrant::WORKER_DEFAULT,
            task_packet: Some(packet()),
            checkpoint: None,
        };
        // Invalid lineage is refused before anything is written.
        let deep = DelegateLineage { delegation_depth: MAX_DELEGATION_DEPTH + 1, ..lineage.clone() };
        assert!(store.create_delegate_with_lineage(input("del-deep"), Some(deep), t1).is_err());
        let merge = DelegateLineage {
            capability_grant: CapabilityGrant { merge: true, ..CapabilityGrant::WORKER_DEFAULT },
            ..lineage.clone()
        };
        assert!(store.create_delegate_with_lineage(input("del-merge"), Some(merge), t1).is_err());
        let narrowed = DelegateLineage {
            capability_grant: CapabilityGrant { edit: false, ..CapabilityGrant::WORKER_DEFAULT },
            ..lineage.clone()
        };
        assert!(store.create_delegate_with_lineage(input("del-grant"), Some(narrowed), t1).is_err());
        for id in ["del-deep", "del-merge", "del-grant"] {
            assert!(store.get_delegate(id).is_err(), "{id} must not be persisted");
        }
        // The first write already carries the lineage; nothing rewrites it later.
        let created = store.create_delegate_with_lineage(input("del-7"), Some(lineage), t1).unwrap();
        assert_eq!(store.get_delegate("del-7").unwrap(), created);
        assert_eq!(created.root_task_id.as_deref(), Some("task-7"));
        let rootless = DelegateLineage {
            prompt_fingerprint: None,
            seat_id: None,
            root_task_id: None,
            parent_run_id: None,
            delegation_depth: MAX_DELEGATION_DEPTH,
            capability_grant: CapabilityGrant::WORKER_DEFAULT,
            task_packet: None,
            checkpoint: None,
        };
        let own = store.create_delegate_with_lineage(input("del-8"), Some(rootless), t1).unwrap();
        assert_eq!(own.root_task_id.as_deref(), Some("del-8"), "root falls back to the run id");
        // A blocked receipt needs blockers; a path outside write_paths is refused.
        assert!(store.attach_result_receipt("del-7", receipt(ReceiptStatus::Blocked, vec![]), t2).is_err());
        let mut outside = receipt(ReceiptStatus::Completed, vec![]);
        outside.changed_paths = vec!["web/index.html".into()];
        assert!(store.attach_result_receipt("del-7", outside, t2).is_err());
        store
            .attach_result_receipt("del-7", receipt(ReceiptStatus::Completed, vec![]), t2)
            .unwrap();
    }
    let reopened = ThreadStore::open(&root).unwrap();
    let run = reopened.get_delegate("del-7").unwrap();
    assert_eq!(run.execution_role, ExecutionRole::Worker);
    assert_eq!(run.seat_id.as_deref(), Some("seat-a"));
    assert_eq!(run.root_task_id.as_deref(), Some("task-7"));
    assert_eq!(run.task_packet, Some(packet()));
    let stored = run.result_receipt.expect("receipt persisted");
    assert_eq!(stored.provider.as_deref(), Some("codex"), "host fills provider");
    assert_eq!(stored.model.as_deref(), Some("gpt-5.3-codex"));
    let _ = std::fs::remove_dir_all(&root);
}
