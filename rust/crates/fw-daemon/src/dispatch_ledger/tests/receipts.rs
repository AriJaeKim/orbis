use super::*;

#[test]
fn evidence_gated_close_validates_selected_suites_core_lane_and_module_totals() {
    let fx = GateFixture::new("fw-dispatch-receipt-totals");
    let now = sample_now();
    let receipt_path = fx.receipts_dir.join("core-1482.json");
    let receipt_str = receipt_path.to_string_lossy().to_string();
    let write_custom_receipt = |receipt_json: Value| {
        let receipt_bytes = serde_json::to_vec(&receipt_json).unwrap();
        std::fs::write(&receipt_path, &receipt_bytes).unwrap();
        let receipt_sha = hex::encode(Sha256::digest(&receipt_bytes));
        let mut sidecar_os = receipt_path.as_os_str().to_os_string();
        sidecar_os.push(GATE_SIDECAR_SUFFIX);
        std::fs::write(
            PathBuf::from(sidecar_os),
            serde_json::to_vec(&json!({
                "status": "complete",
                "receipt_status": "passed",
                "dirty": false,
                "error": null,
                "head": fx.merge_sha,
                "schema_version": 1,
                "repo": "AriJaeKim/fleet-watch",
                "pr": 1482,
                "pr_head": fx.pr_head,
                "tested_base": fx.base_sha,
                "tested_merge": fx.merge_sha,
                "slot": "core",
                "required_suite_scope": { "suites": ["core"], "complete": true },
                "receipt_sha256": receipt_sha
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            fx.state_root.join("queue.json"),
            serde_json::to_vec(&json!({
                "entries": [{
                    "id": 77,
                    "pr": 1482,
                    "repo": "AriJaeKim/fleet-watch",
                    "head": fx.pr_head,
                    "slot": "core",
                    "state": "passed",
                    "bound_run": true,
                    "sidecar_schema_version": 1,
                    "base": fx.base_sha,
                    "merge": fx.merge_sha,
                    "receipt": receipt_str
                }]
            }))
            .unwrap(),
        )
        .unwrap();
    };

    // 1. Missing `selected_suites` must be rejected.
    write_custom_receipt(json!({
        "head": fx.merge_sha,
        "status": "passed",
        "dirty": false,
        "suites": { "core": { "ran": 10, "failed": 0, "skipped": 0 } },
        "new_bytecode_caches": [],
        "new_bytecode_files": [],
        "bytecode_scan_error": null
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
        Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
    );

    // 2. Unknown `core_lane` must be rejected.
    write_custom_receipt(json!({
        "head": fx.merge_sha,
        "status": "passed",
        "dirty": false,
        "selected_suites": ["core"],
        "core_lane": "unknown_lane",
        "suites": { "core": { "ran": 10, "failed": 0, "skipped": 0 } },
        "modules": [
            { "suite": "core", "name": "unittest discovery", "status": "passed", "ran": 10, "failed": 0, "skipped": 0 }
        ],
        "new_bytecode_caches": [],
        "new_bytecode_files": [],
        "bytecode_scan_error": null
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
        Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
    );

    // 3. Mismatched `modules[]` totals vs `suites.core` must be rejected.
    write_custom_receipt(json!({
        "head": fx.merge_sha,
        "status": "passed",
        "dirty": false,
        "selected_suites": ["core"],
        "core_lane": "full_core",
        "suites": { "core": { "ran": 10, "failed": 0, "skipped": 0 } },
        "modules": [
            { "suite": "core", "name": "unittest discovery", "status": "passed", "ran": 7, "failed": 0, "skipped": 0 }
        ],
        "new_bytecode_caches": [],
        "new_bytecode_files": [],
        "bytecode_scan_error": null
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
        Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
    );
}

#[test]
fn evidence_gated_close_validates_fast_core_sidecar_scope_and_changed_path_count() {
    let fx = GateFixture::new("fw-dispatch-fast-core");
    let now = sample_now();
    let receipt_path = fx.receipts_dir.join("core-fast-1482.json");
    let receipt_str = receipt_path.to_string_lossy().to_string();

    let write_fast_pair = |changed_path_count: u64, sidecar_scope: Option<Value>| {
        let receipt_bytes = serde_json::to_vec(&json!({
            "head": fx.merge_sha,
            "status": "passed",
            "dirty": false,
            "selected_suites": ["core"],
            "core_lane": "fast_rust",
            "changed_path_count": changed_path_count,
            "core_pr_base": fx.base_sha,
            "core_pr_head": fx.pr_head,
            "suites": { "core": { "ran": 12, "failed": 0, "skipped": 0 } },
            "modules": [
                { "suite": "core", "name": "cargo clippy", "status": "passed", "ran": 1, "failed": 0, "skipped": 0 },
                { "suite": "core", "name": "cargo test", "status": "passed", "ran": 11, "failed": 0, "skipped": 0 }
            ],
            "new_bytecode_caches": [],
            "new_bytecode_files": [],
            "bytecode_scan_error": null
        }))
        .unwrap();
        std::fs::write(&receipt_path, &receipt_bytes).unwrap();
        let receipt_sha = hex::encode(Sha256::digest(&receipt_bytes));
        let mut sidecar = json!({
            "status": "complete",
            "receipt_status": "passed",
            "dirty": false,
            "error": null,
            "head": fx.merge_sha,
            "schema_version": 1,
            "repo": "AriJaeKim/fleet-watch",
            "pr": 1482,
            "pr_head": fx.pr_head,
            "tested_base": fx.base_sha,
            "tested_merge": fx.merge_sha,
            "slot": "core",
            "required_suite_scope": { "suites": ["core"], "complete": true },
            "receipt_sha256": receipt_sha
        });
        if let Some(scope) = sidecar_scope {
            sidecar
                .as_object_mut()
                .unwrap()
                .insert("suite_scope".into(), scope);
        }
        let mut sidecar_os = receipt_path.as_os_str().to_os_string();
        sidecar_os.push(GATE_SIDECAR_SUFFIX);
        std::fs::write(
            PathBuf::from(sidecar_os),
            serde_json::to_vec(&sidecar).unwrap(),
        )
        .unwrap();
        std::fs::write(
            fx.state_root.join("queue.json"),
            serde_json::to_vec(&json!({
                "entries": [{
                    "id": 77,
                    "pr": 1482,
                    "repo": "AriJaeKim/fleet-watch",
                    "head": fx.pr_head,
                    "slot": "core",
                    "state": "passed",
                    "bound_run": true,
                    "sidecar_schema_version": 1,
                    "base": fx.base_sha,
                    "merge": fx.merge_sha,
                    "receipt": receipt_str
                }]
            }))
            .unwrap(),
        )
        .unwrap();
    };

    // 1. `changed_path_count == 0` must be rejected.
    write_fast_pair(
        0,
        Some(json!({
            "kind": "fast_core",
            "selected_suites": ["core"],
            "module_counts": { "core": 2 },
            "changed_gui": false,
            "core_lane": "fast_rust",
            "changed_path_count": 0,
            "core_pr_base": fx.base_sha,
            "core_pr_head": fx.pr_head
        })),
    );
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

    // 2. Missing sidecar `suite_scope` must be rejected for fast_core.
    write_fast_pair(3, None);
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

    // 3. Mismatched sidecar `suite_scope` (different core_lane) must be rejected.
    write_fast_pair(
        3,
        Some(json!({
            "kind": "fast_core",
            "selected_suites": ["core"],
            "module_counts": { "core": 2 },
            "changed_gui": false,
            "core_lane": "fast_docs",
            "changed_path_count": 3,
            "core_pr_base": fx.base_sha,
            "core_pr_head": fx.pr_head
        })),
    );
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

    // 4. Matching fast_core receipt + sidecar `suite_scope` + `changed_path_count > 0` passes.
    write_fast_pair(
        3,
        Some(json!({
            "kind": "fast_core",
            "selected_suites": ["core"],
            "module_counts": { "core": 2 },
            "changed_gui": false,
            "core_lane": "fast_rust",
            "changed_path_count": 3,
            "core_pr_base": fx.base_sha,
            "core_pr_head": fx.pr_head
        })),
    );
    let closed = fx
        .store
        .close(
            CloseDispatchRequest {
                id: "pr-1482".into(),
                cancelled: false,
                next_check: None,
                gate_entry: Some(77),
            },
            now,
        )
        .expect("matching fast_core bound receipt passes");
    assert_eq!(closed.state, DispatchState::Done);
}
