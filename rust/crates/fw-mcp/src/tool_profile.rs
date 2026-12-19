//! Role-scoped MCP tool profiles.
//!
//! A profile narrows the tool catalog one fw-mcp process lists and accepts. `implementation`
//! is the full catalog. `research` and `review` keep only tools whose descriptor declares
//! `annotations.readOnlyHint == true`, minus the device, preview and HTML render families.
//! `review` also keeps the read-only pull-request tools; `research` drops every
//! pull-request tool. A descriptor without the annotation counts as not read-only.
//!
//! The profile comes from `--tool-profile <name>` or, without the flag, from
//! [`TOOL_PROFILE_ENV`]. The daemon runner sets that variable for delegated workers.
#![forbid(unsafe_code)]

use crate::tools::pr_tools;
use fw_contract::tool_profile as names;
use serde_json::Value;

/// Env var naming the profile. The flag wins over it.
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

    /// Whether this profile lists and accepts the tool with this descriptor.
    pub fn allows(self, descriptor: &Value) -> bool {
        if self == Self::Implementation {
            return true;
        }
        let Some(name) = descriptor["name"].as_str() else {
            return false;
        };
        if descriptor["annotations"]["readOnlyHint"] != Value::Bool(true)
            || LEAN_EXCLUDED_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        {
            return false;
        }
        self == Self::Review || !pr_tools::is_pr_tool(name)
    }

    /// The catalog this profile exposes, in catalog order.
    pub fn filter(self, catalog: Vec<Value>) -> Vec<Value> {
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
            tool(pr_tools::PR_LIST, read_only_annotations()),
            tool(pr_tools::CI_RERUN, append_only_annotations()),
            json!({"name": "unannotated"}),
            json!({"annotations": read_only_annotations()}),
        ];
        assert_eq!(ToolProfile::Implementation.filter(catalog.clone()), catalog);
        assert_eq!(names(ToolProfile::Research, &catalog), ["usage_status", "task_status"]);
        assert_eq!(
            names(ToolProfile::Review, &catalog),
            ["usage_status", "task_status", pr_tools::PR_LIST]
        );
    }

    #[test]
    fn server_lists_and_accepts_only_the_profile_catalog() {
        use crate::protocol::{McpServer, ServerConfig};

        let dir = std::env::temp_dir().join(format!("fw-mcp-profile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let listed = |profile: ToolProfile| {
            let mut config = ServerConfig::new(dir.clone());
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
}
