use super::*;
use crate::protocol::{McpServer, ServerConfig};
use crate::tool_profile::ToolProfile;
use crate::tools::{call_tool_with_context, list_tools_with_context};
use serde_json::Map;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const LIMITED: [&str; 7] =
    ["read_only", "supervised", "auto_accept_edits", "auto", "unknown", "", "  "];

/// Tools that change state. The list is explicit so a wrong `readOnlyHint` fails here too.
const MUTATING: [&str; 43] = [
    "backlog_claim", "backlog_claim_next", "backlog_complete", "backlog_heartbeat", "backlog_release",
    "blackboard_ack", "blackboard_post",
    "ci_rerun", "collab_post", "create_threads", "delegate_task", "device_action",
    "device_screenshot", "dispatch_t3", "environment_link", "html_render", "lesson_propose",
    "lesson_verify", "link_pull_request", "mcp_server_update", "message_send",
    "preview_open", "preview_screenshot", "project_memory_delete",
    "project_memory_upsert", "request_secret", "schedule_delete", "schedule_notepad",
    "schedule_task", "task_cancel", "theme_set", "thread_bookmark", "thread_interrupt",
    "thread_launch", "thread_organize", "thread_restore", "thread_send", "thread_steer",
    "unlink_pull_request", "unwatch_pull_request", "watch_pull_request", "worktree_create",
    "worktree_remove",
];

struct FullCatalog(PathBuf);

impl FullCatalog {
    /// A skill directory with every optional tool family switched on.
    fn new() -> Self {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fw-mcp-gate-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("collab.md"), "").unwrap();
        let config = json!({
            "mcp_manager": {"mcp_tool": true},
            "dispatch_gate": {"mcp_tool": true},
            "pr_watch": {"enabled": true},
            "workflow_rules": {"coach": {
                "mode": "on", "mcp_tools_enabled": true, "verifiers": ["N"]
            }}
        });
        fs::write(dir.join("config.json"), config.to_string()).unwrap();
        Self(dir)
    }

    fn collab(&self) -> PathBuf {
        self.0.join("collab.md")
    }

    fn tools(&self) -> Vec<Value> {
        list_tools_with_context(&self.0, Some(&self.collab()), Some("N"))
    }

    fn call(&self, name: &str, mode: Option<&str>) -> Result<ToolOutput, super::super::BadArguments> {
        call_tool_with_context(
            name, &Map::new(), &self.0, None, Some(&self.collab()), Some("N"), 0.0, mode, 1024,
        )
    }

    fn server(&self, profile: ToolProfile, mode: Option<&str>) -> McpServer {
        let mut config = ServerConfig::eager(self.0.clone());
        config.collab_file = Some(self.collab());
        config.pinned_agent = Some("N".into());
        config.tool_profile = profile;
        config.permission_mode = mode.map(str::to_owned);
        McpServer::new(config)
    }
}

impl Drop for FullCatalog {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn name(tool: &Value) -> &str {
    tool["name"].as_str().unwrap()
}

fn payload(frame: &Value) -> Value {
    serde_json::from_str(frame["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn listed(server: &mut McpServer) -> Vec<String> {
    let frame = server
        .handle_value(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .unwrap();
    frame["result"]["tools"].as_array().unwrap().iter().map(|tool| name(tool).to_owned()).collect()
}

#[test]
fn every_tool_without_a_read_only_hint_is_refused_to_limited_callers() {
    let fixture = FullCatalog::new();
    let catalog = fixture.tools();
    let mut refused = Vec::new();
    for tool in &catalog {
        let name = name(tool);
        let open = tool["annotations"]["readOnlyHint"] == json!(true)
            || LIMITED_CALLER_ALLOWLIST.contains(&name);
        assert_eq!(open_to_limited_callers(tool), open, "{name}");
        if open {
            continue;
        }
        refused.push(name.to_owned());
        for mode in LIMITED {
            // Empty arguments are invalid for most tools: the gate must answer first.
            let out = fixture.call(name, Some(mode)).unwrap_or_else(|_| panic!("{name} {mode:?}"));
            assert!(out.is_error, "{name} {mode:?}");
            assert_eq!(out.payload["ok"], false, "{name} {mode:?}");
            assert_eq!(out.payload["reason"], "tool_requires_full_access", "{name} {mode:?}");
            assert_eq!(out.payload["tool"], *name, "{name} {mode:?}");
            assert_eq!(out.payload["caller_permission_mode"], mode.trim(), "{name} {mode:?}");
        }
    }
    refused.sort();
    assert_eq!(refused, MUTATING);
    // Legacy aliases omitted from tools/list remain mutating and refused to limited callers.
    for alias in ["pr_watch", "pr_unwatch"] {
        for mode in LIMITED {
            let out = fixture.call(alias, Some(mode)).unwrap_or_else(|_| panic!("{alias} {mode:?}"));
            assert!(out.is_error, "{alias} {mode:?}");
            assert_eq!(out.payload["reason"], "tool_requires_full_access", "{alias} {mode:?}");
        }
    }
}

#[test]
fn notepad_mutations_are_refused_while_get_passes_the_gate() {
    let fixture = FullCatalog::new();
    let get = json!({"id": "sch-1", "action": "get"});
    let mutations = [
        json!({"id": "sch-1", "action": "set", "key": "k", "value": "v"}),
        json!({"id": "sch-1", "action": "delete", "key": "k"}),
        json!({"id": "sch-1"}),
        json!({"id": "sch-1", "action": " get "}),
    ];
    for mode in LIMITED {
        let get_out = call_tool_with_context(
            "schedule_notepad", get.as_object().unwrap(), &fixture.0, None,
            Some(&fixture.collab()), Some("N"), 0.0, Some(mode), 1024,
        )
        .unwrap_or_else(|_| panic!("get {mode:?}"));
        assert_ne!(get_out.payload["reason"], "tool_requires_full_access", "{mode:?}");
        assert_ne!(
            get_out.payload["reason"], "schedule_creation_requires_full_access",
            "{mode:?}"
        );
        for args in &mutations {
            let out = call_tool_with_context(
                "schedule_notepad", args.as_object().unwrap(), &fixture.0, None,
                Some(&fixture.collab()), Some("N"), 0.0, Some(mode), 1024,
            )
            .unwrap_or_else(|_| panic!("{args} {mode:?}"));
            assert!(out.is_error, "{args} {mode:?}");
            assert_eq!(out.payload["reason"], "tool_requires_full_access", "{args} {mode:?}");
        }
    }
}

#[test]
fn mixed_tool_read_only_sub_actions_pass_while_mutations_stay_denied() {
    let fixture = FullCatalog::new();
    let server = "fw";
    let allowed = [
        ("mcp_server_update", json!({"action": "list"})),
        ("mcp_server_update", json!({"action": "list", "targets": ["codex"]})),
        ("theme_set", json!({"action": "get"})),
        ("thread_bookmark", json!({"id": "thr-1", "action": "get"})),
        ("thread_steer", json!({"id": "thr-1", "action": "get"})),
        ("thread_steer", json!({"id": "thr-1", "action": "get", "drain": false})),
    ];
    let denied = [
        ("mcp_server_update", json!({"action": "upsert", "name": server, "command": "fw-mcp", "targets": ["codex"]})),
        ("mcp_server_update", json!({"action": "toggle", "name": server, "enabled": false})),
        ("mcp_server_update", json!({"action": "remove", "name": server})),
        ("mcp_server_update", json!({})),
        ("theme_set", json!({"action": "set", "theme_preset": "obsidian"})),
        ("theme_set", json!({"action": "reset"})),
        ("theme_set", json!({})),
        ("theme_set", json!({"theme_preset": "obsidian"})),
        ("thread_bookmark", json!({"id": "thr-1", "action": "save", "summary": "checkpoint"})),
        ("thread_bookmark", json!({"id": "thr-1"})),
        ("thread_steer", json!({"id": "thr-1", "action": "get", "drain": true})),
        ("thread_steer", json!({"id": "thr-1", "action": "get", "drain": "true"})),
        ("thread_steer", json!({"id": "thr-1", "action": "send", "message": "focus"})),
        ("thread_steer", json!({"id": "thr-1", "action": "ack", "ack_ids": ["steer_abc_1"]})),
        ("thread_steer", json!({"id": "thr-1"})),
    ];
    for mode in LIMITED {
        for (tool, args) in &allowed {
            let out = call_tool_with_context(
                tool, args.as_object().unwrap(), &fixture.0, None,
                Some(&fixture.collab()), Some("N"), 0.0, Some(mode), 1024,
            )
            .unwrap_or_else(|_| panic!("{tool} {args} {mode:?}"));
            assert_ne!(out.payload["reason"], "tool_requires_full_access", "{tool} {args} {mode:?}");
        }
        for (tool, args) in &denied {
            let out = call_tool_with_context(
                tool, args.as_object().unwrap(), &fixture.0, None,
                Some(&fixture.collab()), Some("N"), 0.0, Some(mode), 1024,
            )
            .unwrap_or_else(|_| panic!("{tool} {args} {mode:?}"));
            assert!(out.is_error, "{tool} {args} {mode:?}");
            assert_eq!(out.payload["reason"], "tool_requires_full_access", "{tool} {args} {mode:?}");
        }
    }
}

#[test]
fn read_only_tools_and_message_ack_stay_open_to_limited_callers() {
    let fixture = FullCatalog::new();
    for tool in ["message_ack", "message_poll", "thread_read", "task_status", "worktree_list"] {
        for mode in LIMITED {
            if let Ok(out) = fixture.call(tool, Some(mode)) {
                assert_ne!(out.payload["reason"], "tool_requires_full_access", "{tool} {mode:?}");
            }
        }
    }
    // An unknown or disabled tool has no descriptor, so it never reaches a handler.
    assert_eq!(fixture.call("not_a_tool", Some("auto")).unwrap_err().0, "unknown tool");
    fs::write(fixture.0.join("config.json"), "{}").unwrap();
    for disabled in ["pr_watch", "ci_rerun", "lesson_propose"] {
        assert_eq!(fixture.call(disabled, Some("auto")).unwrap_err().0, "unknown tool", "{disabled}");
    }
}

#[test]
fn full_access_and_unset_modes_pass_the_gate() {
    let fixture = FullCatalog::new();
    for mode in [None, Some("full_access"), Some(" FULL_ACCESS ")] {
        assert_eq!(limited(mode), None, "{mode:?}");
        assert!(!read_only_catalog(mode), "{mode:?}");
        // Empty arguments reach the tool's own validation.
        for tool in ["worktree_create", "thread_send", "project_memory_upsert"] {
            assert_ne!(fixture.call(tool, mode).unwrap_err().0, "unknown tool", "{tool} {mode:?}");
        }
    }
}

#[test]
fn blocked_tools_are_hidden_from_read_only_and_supervised_sessions() {
    let fixture = FullCatalog::new();
    let everything: Vec<String> = fixture.tools().iter().map(|tool| name(tool).to_owned()).collect();
    let open: Vec<String> = fixture
        .tools()
        .iter()
        .filter(|tool| open_to_limited_callers(tool))
        .map(|tool| name(tool).to_owned())
        .collect();
    // Not inline below: the feature catalog reads literal tool names in this folder as descriptors.
    let hidden = "worktree_remove";
    for mode in ["read_only", "supervised", "unknown", ""] {
        let mut server = fixture.server(ToolProfile::Implementation, Some(mode));
        assert_eq!(listed(&mut server), open, "{mode:?}");
        // Knowing the name of a hidden tool does not help.
        let frame = server
            .handle_value(json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": hidden, "arguments": {"id": "main"}}
            }))
            .unwrap();
        let answer = &payload(&frame);
        assert_eq!(answer["reason"], "tool_requires_full_access", "{mode:?}: {frame}");
    }
    for mode in [None, Some("full_access"), Some("auto"), Some("auto_accept_edits")] {
        assert_eq!(listed(&mut fixture.server(ToolProfile::Implementation, mode)), everything, "{mode:?}");
    }
    // The research profile the daemon injects keeps message polling usable.
    let research = listed(&mut fixture.server(ToolProfile::Research, Some("supervised")));
    for tool in ["message_poll", "message_ack", "task_status"] {
        assert!(research.iter().any(|listed| listed == tool), "{tool}");
    }
}

#[test]
fn deferred_proxy_tool_call_refuses_mutating_tools_for_read_only_supervised_and_auto() {
    let fixture = FullCatalog::new();
    let proxy = "tool_call";
    let hidden = "worktree_remove";
    let read_tool = "worktree_list";
    for mode in ["read_only", "supervised", "auto"] {
        let mut config = ServerConfig::new(fixture.0.clone());
        config.collab_file = Some(fixture.collab());
        config.pinned_agent = Some("N".into());
        config.tool_profile = ToolProfile::Implementation;
        config.permission_mode = Some(mode.to_owned());
        let mut server = McpServer::new(config);

        let blocked = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": proxy,
                    "arguments": { "name": hidden, "arguments": { "id": "main" } }
                }
            }))
            .unwrap();
        if mode == "auto" {
            assert_eq!(blocked["result"]["isError"], json!(true), "{mode}: {blocked}");
            assert_eq!(
                payload(&blocked)["reason"],
                "tool_requires_full_access",
                "{mode}: {blocked}"
            );
        } else {
            assert_eq!(
                blocked["error"]["code"],
                json!(crate::protocol::ERR_INVALID_PARAMS),
                "{mode}: {blocked}"
            );
            assert_eq!(blocked["error"]["message"], "unknown tool", "{mode}: {blocked}");
        }

        // Read-only tool remains callable through tool_call in all three modes.
        let allowed = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": proxy,
                    "arguments": { "name": read_tool, "arguments": {} }
                }
            }))
            .unwrap();
        assert!(allowed.get("error").is_none(), "{mode}: {allowed}");
        assert_ne!(
            payload(&allowed)["reason"],
            "tool_requires_full_access",
            "{mode}: {allowed}"
        );
    }
}
