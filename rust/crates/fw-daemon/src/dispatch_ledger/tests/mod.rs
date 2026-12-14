//! Shared clock and bound gate evidence fixtures.

use super::*;
use crate::storage::tests::temp_root;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

mod evidence;
mod ledger;
mod receipts;
mod route;

fn sample_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
}

struct GateFixture {
    dir: PathBuf,
    skill_dir: PathBuf,
    state_root: PathBuf,
    receipts_dir: PathBuf,
    store: DispatchLedgerStore,
    pr_head: &'static str,
    base_sha: &'static str,
    merge_sha: &'static str,
}

struct BoundEvidenceSpec<'a> {
    receipt_path: &'a Path,
    entry_repo: &'a str,
    slot: &'a str,
    sidecar_repo: &'a str,
    sidecar_suite: &'a str,
    entry_base: &'a str,
    entry_merge: &'a str,
    sidecar_base: &'a str,
    sidecar_merge: &'a str,
    receipt_head: &'a str,
    queue_receipt_str: &'a str,
}

impl GateFixture {
    fn new(prefix: &str) -> Self {
        let dir = temp_root(prefix);
        let skill_dir = dir.join("skill");
        let state_root = skill_dir.join("daemon").join("gates");
        let receipts_dir = state_root.join("receipts");
        std::fs::create_dir_all(&receipts_dir).unwrap();

        let pr_head = "0123456789abcdef0123456789abcdef01234567";
        let base_sha = "1111111111111111111111111111111111111111";
        let merge_sha = "fedcba9876543210fedcba9876543210fedcba98";

        let store = DispatchLedgerStore::new(&dir).with_skill_dir(skill_dir.clone());
        let fixture = Self {
            dir,
            skill_dir,
            state_root,
            receipts_dir,
            store,
            pr_head,
            base_sha,
            merge_sha,
        };
        fixture.write_config(json!({
            "evidence_gated_close": true,
            "workflow_rules": {
                "state_dir": null,
                "state_subdir": "gates",
                "slots": { "core": "core", "gui": "gui", "core_custom": "core" },
                "gate_queue": {
                    "github_repo": "AriJaeKim/fleet-watch",
                    "queue_file": "queue.json",
                    "receipt_subdir": "receipts"
                }
            }
        }));
        fixture.write_ledger("AriJaeKim/fleet-watch");
        fixture
    }

    fn write_config(&self, value: Value) {
        std::fs::write(
            self.skill_dir.join("config.json"),
            serde_json::to_vec_pretty(&value).unwrap(),
        )
        .unwrap();
    }

    fn write_ledger(&self, repo: &str) {
        let py_ledger = json!({
            "schema": 1,
            "updated_at": "2026-12-10T10:00:00Z",
            "evidence_gated_close": true,
            "rows": {
                "pr-1482": {
                    "id": "pr-1482",
                    "owner": "neon",
                    "task": "Fix PR #1482 audit findings",
                    "repo": repo,
                    "pr": 1482,
                    "head_sha": self.pr_head,
                    "state": "awaiting_core",
                    "next_check": null,
                    "thread_id": null,
                    "dod_profile": "fw_pr",
                    "created_at": "2026-12-10T09:00:00Z",
                    "updated_at": "2026-12-10T10:00:00Z"
                },
                "note-1": {
                    "id": "note-1",
                    "owner": "neon",
                    "task": "Non-PR research note",
                    "repo": null,
                    "pr": null,
                    "head_sha": null,
                    "state": "in_flight",
                    "next_check": null,
                    "thread_id": null,
                    "dod_profile": "research_spec",
                    "created_at": "2026-12-10T09:00:00Z",
                    "updated_at": "2026-12-10T10:00:00Z"
                }
            }
        });
        std::fs::write(
            self.store.path(),
            serde_json::to_vec_pretty(&py_ledger).unwrap(),
        )
        .unwrap();
    }

    fn write_bound_evidence(&self, spec: &BoundEvidenceSpec<'_>) {
        if let Some(parent) = spec.receipt_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let receipt_bytes = serde_json::to_vec(&json!({
            "head": spec.receipt_head,
            "status": "passed",
            "dirty": false,
            "selected_suites": [spec.sidecar_suite],
            "suites": {
                spec.sidecar_suite: { "ran": 10, "failed": 0, "skipped": 0 }
            },
            "modules": [
                {
                    "suite": spec.sidecar_suite,
                    "name": "unittest discovery",
                    "status": "passed",
                    "ran": 10,
                    "failed": 0,
                    "skipped": 0
                }
            ],
            "new_bytecode_caches": [],
            "new_bytecode_files": [],
            "bytecode_scan_error": null
        }))
        .unwrap();
        std::fs::write(spec.receipt_path, &receipt_bytes).unwrap();
        let receipt_sha = hex::encode(Sha256::digest(&receipt_bytes));
        let mut sidecar_os = spec.receipt_path.as_os_str().to_os_string();
        sidecar_os.push(GATE_SIDECAR_SUFFIX);
        let sidecar_path = PathBuf::from(sidecar_os);
        std::fs::write(
            &sidecar_path,
            serde_json::to_vec(&json!({
                "status": "complete",
                "receipt_status": "passed",
                "dirty": false,
                "error": null,
                "head": spec.receipt_head,
                "schema_version": 1,
                "repo": spec.sidecar_repo,
                "pr": 1482,
                "pr_head": self.pr_head,
                "tested_base": spec.sidecar_base,
                "tested_merge": spec.sidecar_merge,
                "slot": spec.slot,
                "required_suite_scope": {
                    "suites": [spec.sidecar_suite],
                    "complete": true
                },
                "receipt_sha256": receipt_sha
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            self.state_root.join("queue.json"),
            serde_json::to_vec(&json!({
                "entries": [
                    {
                        "id": 77,
                        "pr": 1482,
                        "repo": spec.entry_repo,
                        "head": self.pr_head,
                        "slot": spec.slot,
                        "state": "passed",
                        "bound_run": true,
                        "sidecar_schema_version": 1,
                        "base": spec.entry_base,
                        "merge": spec.entry_merge,
                        "receipt": spec.queue_receipt_str
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
    }
}

impl Drop for GateFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
