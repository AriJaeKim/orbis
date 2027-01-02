//! Role-scoped MCP tool profiles.
//!
//! A profile narrows the tool catalog one fw-mcp process lists and accepts. `implementation`
//! is the full catalog. `research` and `review` keep only tools whose descriptor declares
//! `annotations.readOnlyHint == true` (plus `message_ack`, which completes `message_poll`),
//! minus the device, preview and HTML render families.
//! `review` also keeps the read-only pull-request tools; `research` drops every
//! pull-request tool. A descriptor without the annotation counts as not read-only.
//!
//! The profile is the stricter of `--tool-profile <name>` and [`TOOL_PROFILE_ENV`]. The
//! daemon runner sets that variable for the CLIs it starts, so a flag saved in a client's
//! MCP config can narrow the catalog but never widen it. A read-only, supervised or
//! unrecognized `FW_PERMISSION_MODE` always means `research`.
#![forbid(unsafe_code)]

use crate::tools::{permission_gate, pr_tools};
use fw_contract::tool_profile as names;
use serde_json::{Map, Value};

/// Env var naming the profile. The stricter of this and the flag applies.
pub const TOOL_PROFILE_ENV: &str = names::TOOL_PROFILE_ENV;

/// Tool-name prefixes no lean profile exposes, read-only or not.
const LEAN_EXCLUDED_PREFIXES: [&str; 3] = ["device_", "preview_", "html_"];

/// Catalog scope for one fw-mcp process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolProfile {
    /// Full catalog.
    #[default]
    Implementation,
    /// Read-only tools without the pull-request, device, preview and render families.
    Research,
    /// Research plus the read-only pull-request tools.
    Review,
}

impl ToolProfile {
    /// Every accepted name, for usage and error text.
    pub const NAMES: [&'static str; 3] = names::NAMES;

    /// Exact, case-sensitive profile name.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            names::IMPLEMENTATION => Some(Self::Implementation),
            names::RESEARCH => Some(Self::Research),
            names::REVIEW => Some(Self::Review),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Implementation => names::IMPLEMENTATION,
            Self::Research => names::RESEARCH,
            Self::Review => names::REVIEW,
        }
    }

    /// Profile for a raw [`TOOL_PROFILE_ENV`] value. Unset or blank is the full catalog.
    /// An unrecognized value selects `research`, the narrowest profile, and returns the
    /// warning to print: a typo must not widen a worker's tools.
    pub fn from_env_value(raw: Option<&str>) -> (Self, Option<String>) {
        let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
            return (Self::Implementation, None);
        };
        match Self::parse(value) {
            Some(profile) => (profile, None),
            None => (
                Self::Research,
                Some(format!(
                    "{TOOL_PROFILE_ENV} is not one of {}; using research",
                    Self::NAMES.join(", ")
                )),
            ),
        }
    }

    fn strictness(self) -> u8 {
        match self {
            Self::Implementation => 0,
            Self::Review => 1,
            Self::Research => 2,
        }
    }

    /// The profile a server must use: the stricter of the `--tool-profile` flag and the
    /// [`TOOL_PROFILE_ENV`] value, narrowed to `research` when the caller's permission mode
    /// allows only reading. Also returns the warning for an unrecognized env value.
    pub fn resolve(
        flag: Option<Self>,
        env_profile: Option<&str>,
        permission_mode: Option<&str>,
    ) -> (Self, Option<String>) {
        let (from_env, warning) = Self::from_env_value(env_profile);
        let limit = if permission_gate::read_only_catalog(permission_mode) {
            Self::Research
        } else {
            Self::Implementation
        };
        let profile = [flag.unwrap_or_default(), from_env, limit]
            .into_iter()
            .max_by_key(|profile| profile.strictness())
            .unwrap_or(Self::Research);
        (profile, warning)
    }

    /// Whether this profile lists and accepts the tool with this descriptor.
    pub fn allows(self, descriptor: &Value) -> bool {
        self.allows_with(descriptor, permission_gate::open_to_limited_callers(descriptor))
    }

    /// Whether this profile accepts invoking the tool with these specific arguments.
    /// Allows explicit read-only sub-actions on mixed read/write tools.
    pub fn allows_call(self, descriptor: &Value, args: &Map<String, Value>) -> bool {
        self.allows_with(
            descriptor,
            permission_gate::open_to_limited_callers_for_call(descriptor, args),
        )
    }

    fn allows_with(self, descriptor: &Value, open_to_limited: bool) -> bool {
        if self == Self::Implementation {
            return true;
        }
        let Some(name) = descriptor["name"].as_str() else {
            return false;
        };
        if !open_to_limited
            || LEAN_EXCLUDED_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        {
            return false;
        }
        self == Self::Review || !pr_tools::is_pr_tool(name)
    }

    /// The catalog this profile exposes, in catalog order.
    #[cfg(test)]
    fn filter(self, catalog: Vec<Value>) -> Vec<Value> {
        catalog.into_iter().filter(|tool| self.allows(tool)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{append_only_annotations, read_only_annotations};
    use serde_json::json;

    fn tool(name: &str, annotations: Value) -> Value {
        json!({"name": name, "annotations": annotations})
    }

    fn names(profile: ToolProfile, catalog: &[Value]) -> Vec<String> {
        profile
            .filter(catalog.to_vec())
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn lean_profiles_keep_only_read_only_tools_and_review_adds_read_only_pr_tools() {
        let catalog = vec![
            tool("usage_status", read_only_annotations()),
            tool("delegate_task", append_only_annotations()),
            tool("task_status", read_only_annotations()),
            tool("device_list", read_only_annotations()),
            tool("preview_status", read_only_annotations()),
            tool("html_preview", read_only_annotations()),
            tool("message_ack", append_only_annotations()),
            tool(pr_tools::PR_LIST, read_only_annotations()),
            tool(pr_tools::CI_RERUN, append_only_annotations()),
            json!({"name": "unannotated"}),
            json!({"annotations": read_only_annotations()}),
        ];
        assert_eq!(ToolProfile::Implementation.filter(catalog.clone()), catalog);
        assert_eq!(
            names(ToolProfile::Research, &catalog),
            ["usage_status", "task_status", "message_ack"]
        );
        assert_eq!(
            names(ToolProfile::Review, &catalog),
            ["usage_status", "task_status", "message_ack", pr_tools::PR_LIST]
        );
    }

    #[test]
    fn server_lists_and_accepts_only_the_profile_catalog() {
        use crate::protocol::{McpServer, ServerConfig};

        let dir = std::env::temp_dir().join(format!("fw-mcp-profile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let listed = |profile: ToolProfile| {
            let mut config = ServerConfig::eager(dir.clone());
            config.tool_profile = profile;
            let mut server = McpServer::new(config);
            let frame = server
                .handle_value(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
                .unwrap();
            let names: Vec<String> = frame["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["name"].as_str().unwrap().to_owned())
                .collect();
            let call = |server: &mut McpServer, name: &str| {
                server
                    .handle_value(json!({
                        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                        "params": {"name": name, "arguments": {}}
                    }))
                    .unwrap()
            };
            let write = call(&mut server, "delegate_task");
            let read = call(&mut server, "usage_status");
            (names, write, read)
        };

        let (full, full_write, _) = listed(ToolProfile::Implementation);
        let (research, research_write, research_read) = listed(ToolProfile::Research);
        let (review, _, _) = listed(ToolProfile::Review);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(full.iter().any(|name| name == "delegate_task"));
        assert!(research.len() < full.len());
        for name in ["delegate_task", "task_cancel", "device_list", "preview_status"] {
            assert!(!research.iter().any(|listed| listed == name), "{name}");
            assert!(!review.iter().any(|listed| listed == name), "{name}");
        }
        for name in ["usage_status", "task_status", "rag_search"] {
            assert!(research.iter().any(|listed| listed == name), "{name}");
        }
        assert!(research.iter().all(|name| full.contains(name)));
        // The full profile reaches argument validation; a lean one never dispatches.
        assert_ne!(full_write["error"]["message"], "unknown tool");
        assert_eq!(research_write["error"]["message"], "unknown tool");
        assert!(research_read.get("error").is_none(), "{research_read}");
    }

    #[test]
    fn names_round_trip_and_parsing_is_exact() {
        for name in ToolProfile::NAMES {
            assert_eq!(ToolProfile::parse(name).unwrap().as_str(), name);
        }
        for bad in ["", "Research", " review", "full", "read_only"] {
            assert_eq!(ToolProfile::parse(bad), None);
        }
    }

    #[test]
    fn env_value_defaults_to_full_and_an_unknown_value_narrows() {
        assert_eq!(ToolProfile::from_env_value(None), (ToolProfile::Implementation, None));
        assert_eq!(ToolProfile::from_env_value(Some("  ")), (ToolProfile::Implementation, None));
        assert_eq!(ToolProfile::from_env_value(Some(" review ")), (ToolProfile::Review, None));
        let (profile, warning) = ToolProfile::from_env_value(Some("reveiw"));
        assert_eq!(profile, ToolProfile::Research);
        assert!(warning.unwrap().contains(TOOL_PROFILE_ENV));
    }

    #[test]
    fn a_flag_narrows_but_never_widens_the_injected_limits() {
        use ToolProfile::{Implementation, Research, Review};
        let profile = |flag, env, mode| ToolProfile::resolve(flag, env, mode).0;

        // A saved `--tool-profile implementation` cannot undo either injected limit.
        for flag in [None, Some(Implementation), Some(Review), Some(Research)] {
            assert_eq!(profile(flag, Some("research"), None), Research, "{flag:?}");
            for mode in ["read_only", "supervised", " Supervised ", "unknown", "", "  "] {
                assert_eq!(profile(flag, None, Some(mode)), Research, "{flag:?} {mode:?}");
                assert_eq!(
                    profile(flag, Some("implementation"), Some(mode)),
                    Research,
                    "{flag:?} {mode:?}"
                );
            }
        }
        assert_eq!(profile(Some(Implementation), Some("review"), None), Review);
        assert_eq!(profile(Some(Research), Some("review"), None), Research);

        // The flag still narrows, and the other modes leave the profile alone.
        for mode in [None, Some("auto_accept_edits"), Some("auto"), Some("full_access")] {
            assert_eq!(profile(None, None, mode), Implementation, "{mode:?}");
            assert_eq!(profile(Some(Review), Some("implementation"), mode), Review, "{mode:?}");
            assert_eq!(profile(Some(Research), None, mode), Research, "{mode:?}");
        }
        let (typo, warning) = ToolProfile::resolve(Some(Implementation), Some("reveiw"), None);
        assert_eq!(typo, Research);
        assert!(warning.is_some());
    }
}
