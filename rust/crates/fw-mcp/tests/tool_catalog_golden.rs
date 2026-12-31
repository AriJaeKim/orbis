//! Golden tests verifying default `DeferredProxy` startup frame <= 2,000 B,
//! 100% tool discoverability via `tool_search`, proxy dispatch via `tool_call`,
//! empty `"required": []` omission, `pr_watch`/`pr_unwatch` deduplication,
//! and `--eager-tools` CLI opt-out.

use fw_mcp::protocol::{McpServer, ServerConfig, ERR_INVALID_PARAMS};
use fw_mcp::tool_exposure::ToolExposureMode;
use fw_mcp::tools::list_tools_with_context;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_STARTUP_TOOLS_LIST_BYTES: usize = 2_000;

struct FullFixture(PathBuf);

impl FullFixture {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fw-mcp-catalog-golden-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("daemon")).unwrap();
        fs::write(dir.join("collab.md"), "").unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "mcp_manager": {"mcp_tool": true},
                "dispatch_gate": {"mcp_tool": true},
                "pr_watch": {"enabled": true},
                "workflow_rules": {"coach": {
                    "mode": "on",
                    "mcp_tools_enabled": true,
                    "verifiers": ["N"]
                }}
            })
            .to_string(),
        )
        .unwrap();
        Self(dir)
    }

    fn collab(&self) -> PathBuf {
        self.0.join("collab.md")
    }

    fn server(&self, eager: bool) -> McpServer {
        let mut cfg = if eager {
            ServerConfig::eager(self.0.clone())
        } else {
            ServerConfig::new(self.0.clone())
        };
        cfg.collab_file = Some(self.collab());
        cfg.pinned_agent = Some("N".into());
        McpServer::new(cfg)
    }
}

impl Drop for FullFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rpc(server: &mut McpServer, id: i64, method: &str, params: Value) -> Value {
    server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .expect("json-rpc response")
}

fn assert_no_empty_required(node: &Value, path: &str) {
    match node {
        Value::Object(map) => {
            if let Some(req) = map.get("required") {
                assert!(
                    !req.as_array().is_some_and(Vec::is_empty),
                    "found empty required: [] at {path}: {node}"
                );
            }
            for (k, v) in map {
                assert_no_empty_required(v, &format!("{path}.{k}"));
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                assert_no_empty_required(item, &format!("{path}[{idx}]"));
            }
        }
        _ => {}
    }
}

#[test]
fn default_deferred_proxy_startup_frame_is_under_2000_bytes_and_deterministic() {
    let fx = FullFixture::new("startup");
    let mut s1 = fx.server(false);
    let mut s2 = fx.server(false);

    assert_eq!(s1.config().exposure_mode, ToolExposureMode::DeferredProxy);

    let init = rpc(&mut s1, 1, "initialize", json!({"protocolVersion": "2025-06-18"}));
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], false);

    let list1 = rpc(&mut s1, 2, "tools/list", json!({}));
    let list2 = rpc(&mut s2, 2, "tools/list", json!({}));
    let frame1 = serde_json::to_string(&list1).unwrap();
    let frame2 = serde_json::to_string(&list2).unwrap();

    assert_eq!(
        Sha256::digest(frame1.as_bytes()),
        Sha256::digest(frame2.as_bytes()),
        "tools/list must be byte-deterministic across server instances"
    );
    assert!(
        frame1.len() <= MAX_STARTUP_TOOLS_LIST_BYTES,
        "startup DeferredProxy tools/list frame {} B exceeds {} B budget:\n{}",
        frame1.len(),
        MAX_STARTUP_TOOLS_LIST_BYTES,
        frame1
    );

    let names: Vec<&str> = list1["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["task_status", "orchestrator_capabilities", "tool_search", "tool_call"]
    );
    assert_no_empty_required(&list1["result"]["tools"], "startup.tools");
}

#[test]
fn all_catalog_tools_including_preview_snapshot_and_fetch_url_are_discoverable_and_callable() {
    let fx = FullFixture::new("discover");
    let full_catalog = list_tools_with_context(&fx.0, Some(&fx.collab()), Some("N"));
    assert!(full_catalog.len() >= 65, "expected full catalog, got {}", full_catalog.len());

    // Schema hygiene across the entire catalog: no empty required:[], no duplicate pr_watch/pr_unwatch.
    assert_no_empty_required(&Value::Array(full_catalog.clone()), "full_catalog");
    let full_names: Vec<&str> = full_catalog
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(!full_names.contains(&"pr_watch"), "pr_watch must be aliased, not duplicated");
    assert!(!full_names.contains(&"pr_unwatch"), "pr_unwatch must be aliased, not duplicated");
    assert!(full_names.contains(&"watch_pull_request"));
    assert!(full_names.contains(&"unwatch_pull_request"));
    assert!(full_names.contains(&"preview_snapshot"));
    assert!(full_names.contains(&"fetch_url"));

    let mut server = fx.server(false);

    // Every tool in the full catalog is 100% discoverable via tool_search without mutating tools/list.
    let before_list = rpc(&mut server, 1, "tools/list", json!({}));
    for (idx, name) in full_names.iter().enumerate() {
        let search = rpc(
            &mut server,
            100 + idx as i64,
            "tools/call",
            json!({ "name": "tool_search", "arguments": { "query": name } }),
        );
        assert!(search.get("error").is_none(), "tool_search({name}) errored: {search}");
        let body: Value = serde_json::from_str(
            search["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        let found: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(found, [*name], "exact lookup of {name}");
        if *name == "ci_logs" {
            let schema = &body["tools"][0]["inputSchema"];
            assert_eq!(schema["properties"]["view"]["enum"], json!(["full", "diagnostic"]));
            assert_eq!(schema["required"], json!(["id"]));
        }
    }
    let after_list = rpc(&mut server, 999, "tools/list", json!({}));
    assert_eq!(
        before_list["result"], after_list["result"],
        "DeferredProxy tools/list must never mutate after tool_search"
    );

    // Natural-language discovery + proxy dispatch for preview_snapshot, fetch_url, delegate_task,
    // usage_status, and legacy pr_watch / pr_unwatch aliases.
    for (query, expected) in [
        ("snapshot rendered page", "preview_snapshot"),
        ("fetch url github docs", "fetch_url"),
        ("delegate task child agent", "delegate_task"),
    ] {
        let search = rpc(
            &mut server,
            2000,
            "tools/call",
            json!({ "name": "tool_search", "arguments": { "query": query } }),
        );
        let body: Value = serde_json::from_str(
            search["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        assert!(
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == expected),
            "natural query {query:?} did not surface {expected}: {body}"
        );
    }

    // Unknown tool through tool_call is refused; valid hidden tools dispatch via tool_call.
    let unknown_proxy = rpc(
        &mut server,
        2001,
        "tools/call",
        json!({ "name": "tool_call", "arguments": { "name": "nonexistent_tool", "arguments": {} } }),
    );
    assert_eq!(unknown_proxy["error"]["code"], ERR_INVALID_PARAMS);

    for (target, expected_err_or_ok) in [
        ("fetch_url", "url is required"),
        ("preview_snapshot", ""),
        ("pr_watch", "url must be an https pull request URL"),
        ("pr_unwatch", "id must be a watch id"),
    ] {
        let proxied = rpc(
            &mut server,
            2002,
            "tools/call",
            json!({ "name": "tool_call", "arguments": { "name": target, "arguments": {} } }),
        );
        if expected_err_or_ok.is_empty() {
            assert!(
                proxied.get("error").is_none(),
                "tool_call({target}) should reach daemon handler: {proxied}"
            );
        } else {
            let msg = proxied["error"]["message"].as_str().unwrap_or("");
            assert!(
                msg.contains(expected_err_or_ok),
                "tool_call({target}) expected {expected_err_or_ok:?}, got: {proxied}"
            );
        }
    }
}

#[test]
fn cli_defaults_to_deferred_proxy_and_supports_eager_tools_opt_out() {
    let fx = FullFixture::new("cli");
    let run_list = |extra_args: &[&str]| -> (Value, usize) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fw-mcp"));
        cmd.arg("--skill-dir").arg(&fx.0);
        for arg in extra_args {
            cmd.arg(arg);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fw-mcp");
        {
            let stdin = child.stdin.as_mut().unwrap();
            writeln!(
                stdin,
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{}}}}"#
            )
            .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let line = String::from_utf8(out.stdout).unwrap();
        let trimmed = line.trim();
        (serde_json::from_str(trimmed).unwrap(), trimmed.len())
    };

    let (default_frame, default_bytes) = run_list(&[]);
    assert!(
        default_bytes <= MAX_STARTUP_TOOLS_LIST_BYTES,
        "default CLI tools/list {} B exceeded {} B",
        default_bytes,
        MAX_STARTUP_TOOLS_LIST_BYTES
    );
    assert_eq!(default_frame["result"]["tools"].as_array().unwrap().len(), 4);

    let (eager_frame, eager_bytes) = run_list(&["--eager-tools"]);
    assert!(eager_bytes > MAX_STARTUP_TOOLS_LIST_BYTES);
    assert!(eager_frame["result"]["tools"].as_array().unwrap().len() >= 55);
}
