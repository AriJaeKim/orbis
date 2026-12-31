use fw_mcp::protocol::{ERR_INVALID_PARAMS, McpServer, ServerConfig};
use fw_mcp::tools::lesson_tools::{
    GET_TOOL, LIST_TOOL, MATCH_TOOL, PROPOSE_TOOL, SEARCH_TOOL, STATUS_TOOL, TOOL_NAMES,
    VERIFY_TOOL,
};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "lesson_tools/lifecycle.rs"]
mod lifecycle;
#[path = "lesson_tools/rubric.rs"]
mod rubric;
#[path = "lesson_tools/validation.rs"]
mod validation;

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("fw-mcp-lessons-{label}-{pid}-{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) {
        let target = self.path.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&target, content).expect("write fixture file");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn rpc(server: &mut McpServer, method: &str, params: Value) -> Value {
    server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        }))
        .expect("rpc response")
}

fn call_tool(server: &mut McpServer, name: &str, arguments: Value) -> Value {
    rpc(
        server,
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
}

fn tool_names(server: &mut McpServer) -> Vec<String> {
    rpc(server, "tools/list", json!({}))["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

fn enabled_config(mode: &str, rubric_mode: &str, match_enabled: bool, active_cap: usize) -> Value {
    json!({
        "workflow_rules": {
            "coach": {
                "mode": mode,
                "mcp_tools_enabled": true,
                "rubric_mode": rubric_mode,
                "active_cap_per_category": active_cap,
                "verifiers": ["TC"],
                "providers": {
                    "N": "gemini",
                    "TC": "openai",
                    "G2": "gemini"
                },
                "lesson_match": {
                    "enabled": match_enabled,
                    "limit": 5,
                    "max_chars": 2000,
                    "near_duplicates": 3,
                    "near_duplicate_similarity": 0.5
                }
            }
        }
    })
}

fn server_for(dir: &TempDir, pinned: Option<&str>) -> McpServer {
    let mut cfg = ServerConfig::eager(dir.path.clone());
    cfg.compact.dual_output = true;
    cfg.pinned_agent = pinned.map(ToOwned::to_owned);
    cfg.fixed_now = Some(1_760_000_000.0);
    McpServer::new(cfg)
}

fn passing_rubric(lesson: &Value) -> Value {
    let clause_count = lesson["claim_clauses"]
        .as_array()
        .map_or(1, |a| a.len().max(1));
    let claims: Vec<Value> = (1..=clause_count)
        .map(|idx| json!({ "index": idx, "evidence_ids": ["ev:1"] }))
        .collect();
    json!({
        "schema_version": 1,
        "proposal_id": lesson["id"],
        "proposal_origin_sha256": lesson["proposal_origin_sha256"],
        "expected_proposal_seq": lesson["events"],
        "checks": {
            "origin_identity": {
                "result": "pass",
                "evidence_ids": ["ev:1"],
                "reason_code": "origin_matches",
                "note": "verified"
            },
            "claim_support": {
                "result": "pass",
                "evidence_ids": ["ev:1"],
                "reason_code": "claims_supported",
                "note": "supported",
                "claims": claims
            },
            "policy_scope": {
                "result": "pass",
                "evidence_ids": ["srv:policy"],
                "reason_code": "within_scope",
                "note": "in scope"
            },
            "generalizability": {
                "result": "pass",
                "evidence_ids": ["ev:1"],
                "reason_code": "boundary_supported",
                "boundary": "Rust workspace crates"
            },
            "counterexamples": {
                "result": "pass",
                "evidence_ids": ["ev:1"],
                "reason_code": "none_found",
                "scenario": "core",
                "note": "Before: failed lint\nAfter: clippy passed"
            }
        }
    })
}
