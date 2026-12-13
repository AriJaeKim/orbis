use super::*;

#[test]
fn evidence_gated_close_deserializes_python_ledger_and_enforces_gate_entry() {
    let fx = GateFixture::new("fw-dispatch-evidence-gate");
    let now = sample_now();

    let loaded = fx.store.load().expect("load python-written gated ledger");
    assert!(loaded.evidence_gated_close);
    assert_eq!(loaded.rows.len(), 2);

    // Upsert cannot transition an evidence-gated PR row to Done.
    assert_eq!(
        fx.store.upsert(
            UpsertDispatchRequest {
                id: "pr-1482".into(),
                state: Some(DispatchState::Done),
                ..Default::default()
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput(
            "evidence_gated_close_requires_gate_entry"
        ))
    );

    // Upsert cannot drop PR evidence requirement once gated.
    assert_eq!(
        fx.store.upsert(
            UpsertDispatchRequest {
                id: "pr-1482".into(),
                pr: Some(None),
                dod_profile: Some(None),
                ..Default::default()
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput(
            "cannot_drop_pr_evidence_requirement"
        ))
    );

    // Close without gate_entry fails on PR-backed row.
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: None,
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("missing_gate_entry"))
    );

    // Non-PR row without fw_pr closes as Done without gate_entry.
    let closed_note = fx
        .store
        .close(
            CloseDispatchRequest {
                id: "note-1".into(),
                cancelled: false,
                next_check: None,
                gate_entry: None,
            },
            now,
        )
        .expect("non-PR row closes without gate_entry");
    assert_eq!(closed_note.state, DispatchState::Done);

    // Provision a bound CORE gate queue entry under `<state_root>/<receipt_subdir>`,
    // using a custom slot name mapped to `core` via `workflow_rules.slots`.
    let receipt_path = fx.receipts_dir.join("core-1482.json");
    let receipt_str = receipt_path.to_string_lossy().to_string();
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &receipt_path,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core_custom",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: &receipt_str,
    });

    // Wrong entry ID is rejected.
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(99),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_entry_not_found"))
    );

    // Valid bound CORE entry allows closing as Done and preserves `evidence_gated_close: true`.
    let closed_pr = fx
        .store
        .close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: Some(Some("merged".into())),
                gate_entry: Some(77),
            },
            now,
        )
        .expect("close with bound gate_entry");
    assert_eq!(closed_pr.state, DispatchState::Done);
    assert!(fx.store.load().unwrap().evidence_gated_close);
}

#[test]
fn evidence_gated_close_refuses_wrong_github_repo() {
    let fx = GateFixture::new("fw-dispatch-wrong-repo");
    let now = sample_now();
    let receipt_path = fx.receipts_dir.join("core-1482.json");
    let receipt_str = receipt_path.to_string_lossy().to_string();

    // Queue entry repo differs from configured workflow_rules.gate_queue.github_repo.
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &receipt_path,
        entry_repo: "OtherOrg/other-repo",
        slot: "core",
        sidecar_repo: "OtherOrg/other-repo",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: &receipt_str,
    });
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"))
    );

    // Ledger row repo differs from configured github_repo even when queue entry matches row.
    fx.write_ledger("OtherOrg/other-repo");
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"))
    );
}

#[test]
fn evidence_gated_close_refuses_wrong_mapped_suite() {
    let fx = GateFixture::new("fw-dispatch-wrong-suite");
    let now = sample_now();
    let receipt_path = fx.receipts_dir.join("gui-1482.json");
    let receipt_str = receipt_path.to_string_lossy().to_string();

    // Map slot `core` -> `gui` in workflow_rules.slots: even though slot is named "core",
    // its resolved suite is "gui", not "core", so close must be refused.
    fx.write_config(json!({
        "evidence_gated_close": true,
        "workflow_rules": {
            "state_dir": null,
            "state_subdir": "gates",
            "slots": { "core": "gui" },
            "gate_queue": {
                "github_repo": "AriJaeKim/fleet-watch",
                "queue_file": "queue.json",
                "receipt_subdir": "receipts"
            }
        }
    }));
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &receipt_path,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "gui",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: &receipt_str,
    });
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"))
    );
}

#[test]
fn evidence_gated_close_refuses_out_of_tree_and_relative_receipt_paths() {
    let fx = GateFixture::new("fw-dispatch-receipt-containment");
    let now = sample_now();

    // 1. Out-of-tree absolute path (sibling outside `<state_root>/<receipt_subdir>`).
    let outside_receipt = fx.dir.join("outside-receipt.json");
    let outside_str = outside_receipt.to_string_lossy().to_string();
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &outside_receipt,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: &outside_str,
    });
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
    );

    // 2. Parent traversal (`..`) from receipts_dir to outside file.
    let traversal_str = fx
        .receipts_dir
        .join("..")
        .join("..")
        .join("..")
        .join("outside-receipt.json")
        .to_string_lossy()
        .to_string();
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &outside_receipt,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: &traversal_str,
    });
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
    );

    // 3. Relative path (must never resolve against daemon CWD).
    let valid_receipt = fx.receipts_dir.join("core-1482.json");
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &valid_receipt,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: "receipts/core-1482.json",
    });
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
    );
}

#[test]
fn evidence_gated_close_refuses_mismatched_base_and_merge_commits() {
    let fx = GateFixture::new("fw-dispatch-commit-mismatch");
    let now = sample_now();
    let receipt_path = fx.receipts_dir.join("core-1482.json");
    let receipt_str = receipt_path.to_string_lossy().to_string();
    let other_sha = "2222222222222222222222222222222222222222";

    // Mismatched `tested_base` between queue entry and sidecar.
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &receipt_path,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: other_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: &receipt_str,
    });
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
    );

    // Mismatched `tested_merge` between queue entry and sidecar.
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &receipt_path,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: other_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: &receipt_str,
    });
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
    );

    // Mismatched `tested_merge` vs receipt `head`.
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &receipt_path,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: other_sha,
        queue_receipt_str: &receipt_str,
    });
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
    );
}

#[test]
fn evidence_gated_close_refuses_missing_or_malformed_gate_queue_config() {
    let fx = GateFixture::new("fw-dispatch-missing-config");
    let now = sample_now();
    let receipt_path = fx.receipts_dir.join("core-1482.json");
    let receipt_str = receipt_path.to_string_lossy().to_string();
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &receipt_path,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: &receipt_str,
    });

    // Missing `workflow_rules.gate_queue` section fails closed (never falls back to defaults).
    fx.write_config(json!({
        "evidence_gated_close": true,
        "workflow_rules": {
            "state_subdir": "gates",
            "slots": { "core": "core" }
        }
    }));
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput(
            "gate_queue_config_invalid"
        ))
    );

    // Missing `skill_dir` on store also fails closed when ledger is marked gated.
    let unattached = DispatchLedgerStore::new(&fx.dir);
    assert_eq!(
        unattached.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput(
            "gate_queue_config_invalid"
        ))
    );
}

#[test]
fn evidence_gated_close_refuses_relative_and_traversal_state_dir() {
    let fx = GateFixture::new("fw-dispatch-relative-state-dir");
    let now = sample_now();
    let receipt_path = fx.receipts_dir.join("core-1482.json");
    let receipt_str = receipt_path.to_string_lossy().to_string();
    fx.write_bound_evidence(&BoundEvidenceSpec {
        receipt_path: &receipt_path,
        entry_repo: "AriJaeKim/fleet-watch",
        slot: "core",
        sidecar_repo: "AriJaeKim/fleet-watch",
        sidecar_suite: "core",
        entry_base: fx.base_sha,
        entry_merge: fx.merge_sha,
        sidecar_base: fx.base_sha,
        sidecar_merge: fx.merge_sha,
        receipt_head: fx.merge_sha,
        queue_receipt_str: &receipt_str,
    });

    // Relative state_dir must be rejected (never resolved relative to daemon CWD).
    fx.write_config(json!({
        "evidence_gated_close": true,
        "workflow_rules": {
            "state_dir": "relative/gates",
            "state_subdir": "gates",
            "slots": { "core": "core" },
            "gate_queue": {
                "github_repo": "AriJaeKim/fleet-watch",
                "queue_file": "queue.json",
                "receipt_subdir": "receipts"
            }
        }
    }));
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput(
            "gate_queue_config_invalid"
        ))
    );

    // Absolute state_dir containing `..` traversal must also be rejected.
    let traversal_state_dir = fx
        .state_root
        .join("..")
        .join("gates")
        .to_string_lossy()
        .to_string();
    fx.write_config(json!({
        "evidence_gated_close": true,
        "workflow_rules": {
            "state_dir": traversal_state_dir,
            "state_subdir": "gates",
            "slots": { "core": "core" },
            "gate_queue": {
                "github_repo": "AriJaeKim/fleet-watch",
                "queue_file": "queue.json",
                "receipt_subdir": "receipts"
            }
        }
    }));
    assert_eq!(
        fx.store.close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        ),
        Err(DispatchLedgerError::InvalidInput(
            "gate_queue_config_invalid"
        ))
    );
}
