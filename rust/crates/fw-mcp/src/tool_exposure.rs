//! Deferred MCP tool exposure and tool-search result budgeting.
//!
//! A deferring client starts with a few core tools. `tool_search` finds more by keyword; in
//! `Deferred` mode the matches are then listed to that session from now on, while in
//! `DeferredProxy` mode the full tools stay hidden behind `tool_call` and the inline search
//! payload is kept under a byte budget so clients that cap inline results (~10 KB) never truncate
//! JSON schemas. Pure in-memory state; the caller announces `tools/list_changed`.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! (`apps/server/src/mcp/McpToolExposure.ts`).
#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap, VecDeque};

use serde_json::{json, Value};

pub const TOOL_SEARCH: &str = "tool_search";
pub const TOOL_CALL: &str = "tool_call";

/// Tools a deferring client lists before it searches.
const DIRECT_TOOLS: [&str; 4] = [
    "orchestrator_capabilities",
    "delegate_task",
    "task_status",
    TOOL_SEARCH,
];
/// Search term that also surfaces the scheduling tool in proxy mode.
const SCHEDULE_TOOL: &str = "schedule_task";
const REMINDER_TERMS: [&str; 3] = ["remind", "reminder", "reminders"];

/// Most tools one search returns.
pub const MAX_RESULTS: usize = 10;
/// Inline search payload budget; comfortably under the ~10 KB client cap.
pub const MAX_PROXY_SCHEMA_BYTES: usize = 8_000;
/// Sessions remembered; ended sessions are never reported, so only the newest are kept.
pub const MAX_SESSIONS: usize = 256;
/// Description characters kept when a lone tool exceeds the budget.
pub const TRUNCATED_DESCRIPTION_CHARS: usize = 200;
const TRUNCATION_NOTE: &str = " (Truncated: exceeds response budget.)";

const SCORE_EXACT_NAME: u32 = 100;
const SCORE_NAME_CONTAINS: u32 = 3;
const SCORE_DESCRIPTION_CONTAINS: u32 = 1;

/// How the client discovers tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolExposureMode {
    /// Searched tools are listed to the session afterwards.
    #[default]
    Deferred,
    /// Tools are never listed; they are invoked through `tool_call`.
    DeferredProxy,
}

/// A tool as returned from search.
#[derive(Debug, Clone, PartialEq)]
pub struct ListedTool {
    pub name: String,
    pub description: String,
    pub input_schema: Option<Value>,
}

impl ListedTool {
    fn to_json(&self) -> Value {
        let mut value = json!({ "name": self.name, "description": self.description });
        if let Some(schema) = &self.input_schema {
            value["inputSchema"] = schema.clone();
        }
        value
    }
}

/// A tool the server can expose.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchableTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// Disabled tools are never found.
    pub enabled: bool,
}

/// Result of a search.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchOutcome {
    pub tools: Vec<ListedTool>,
    /// True when the session's tool list grew and `tools/list_changed` should be announced.
    pub list_changed: bool,
}

fn score(tool: &SearchableTool, terms: &[String]) -> u32 {
    let name = tool.name.to_lowercase();
    let description = tool.description.to_lowercase();
    terms
        .iter()
        .map(|term| {
            if *term == name {
                SCORE_EXACT_NAME
            } else if name.contains(term.as_str()) {
                SCORE_NAME_CONTAINS
            } else if description.contains(term.as_str()) {
                SCORE_DESCRIPTION_CONTAINS
            } else {
                0
            }
        })
        .sum()
}

/// Serialized size of `{"tools": [...]}`; unserializable values count as unbounded.
fn payload_bytes(tools: &[Value]) -> usize {
    serde_json::to_string(&json!({ "tools": tools })).map_or(usize::MAX, |s| s.len())
}

/// Per-session loaded-tool state plus search.
#[derive(Debug, Default)]
pub struct ToolExposure {
    loaded: HashMap<String, BTreeSet<String>>,
    /// Session ids oldest-first.
    order: VecDeque<String>,
}

impl ToolExposure {
    pub fn new() -> Self {
        Self::default()
    }

    fn load(&mut self, session: &str, names: impl IntoIterator<Item = String>) {
        let mut listed = self.loaded.remove(session).unwrap_or_default();
        self.order.retain(|s| s != session);
        listed.extend(names);
        self.loaded.insert(session.to_string(), listed);
        self.order.push_back(session.to_string());
        while self.loaded.len() > MAX_SESSIONS {
            match self.order.pop_front() {
                Some(oldest) => {
                    self.loaded.remove(&oldest);
                }
                None => break,
            }
        }
    }

    /// Find tools for `query`; in `Deferred` mode list them to the session from now on.
    pub fn search(
        &mut self,
        session: &str,
        query: &str,
        mode: ToolExposureMode,
        tools: &[SearchableTool],
    ) -> SearchOutcome {
        let proxy = mode == ToolExposureMode::DeferredProxy;
        let mut terms: Vec<String> = query
            .to_lowercase()
            .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect();
        if proxy && terms.iter().any(|t| REMINDER_TERMS.contains(&t.as_str())) {
            terms.push(SCHEDULE_TOOL.to_string());
        }
        let mut matches: Vec<(&SearchableTool, u32)> = tools
            .iter()
            .filter(|t| t.name != TOOL_SEARCH && t.name != TOOL_CALL && t.enabled)
            .map(|t| (t, score(t, &terms)))
            .filter(|(_, s)| *s > 0)
            .collect();
        matches.sort_by_key(|m| std::cmp::Reverse(m.1));
        matches.truncate(MAX_RESULTS);
        if proxy {
            return SearchOutcome {
                tools: budgeted(matches.iter().map(|(t, _)| *t)),
                list_changed: false,
            };
        }
        let list_changed = !matches.is_empty();
        if list_changed {
            self.load(session, matches.iter().map(|(t, _)| t.name.clone()));
        }
        SearchOutcome {
            tools: matches
                .iter()
                .map(|(t, _)| ListedTool {
                    name: t.name.clone(),
                    description: t.description.clone(),
                    input_schema: None,
                })
                .collect(),
            list_changed,
        }
    }

    /// Whether `tool` is visible to `session` in `mode`.
    pub fn is_listed(&self, session: &str, tool: &str, mode: ToolExposureMode) -> bool {
        let direct = DIRECT_TOOLS.contains(&tool);
        match mode {
            ToolExposureMode::DeferredProxy => direct || tool == TOOL_CALL,
            ToolExposureMode::Deferred => {
                direct || self.loaded.get(session).is_some_and(|l| l.contains(tool))
            }
        }
    }
}

/// Fit results into the byte budget: full schema, else compact, else stop (never empty).
fn budgeted<'a>(found: impl Iterator<Item = &'a SearchableTool>) -> Vec<ListedTool> {
    let mut results: Vec<ListedTool> = Vec::new();
    let mut rendered: Vec<Value> = Vec::new();
    for tool in found {
        let full = ListedTool {
            name: tool.name.clone(),
            description: tool.description.clone(),
            input_schema: Some(tool.input_schema.clone()),
        };
        let compact = ListedTool {
            input_schema: None,
            ..full.clone()
        };
        let mut fitted = false;
        for candidate in [full, compact] {
            rendered.push(candidate.to_json());
            if payload_bytes(&rendered) <= MAX_PROXY_SCHEMA_BYTES {
                results.push(candidate);
                fitted = true;
                break;
            }
            rendered.pop();
        }
        if fitted {
            continue;
        }
        if results.is_empty() {
            let truncated: String = tool
                .description
                .chars()
                .take(TRUNCATED_DESCRIPTION_CHARS)
                .collect();
            results.push(ListedTool {
                name: tool.name.clone(),
                description: format!("{truncated}{TRUNCATION_NOTE}"),
                input_schema: None,
            });
        }
        break;
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, description: &str, schema_pad: usize) -> SearchableTool {
        SearchableTool {
            name: name.into(),
            description: description.into(),
            input_schema: json!({ "type": "object", "pad": "x".repeat(schema_pad) }),
            enabled: true,
        }
    }

    fn names(outcome: &SearchOutcome) -> Vec<&str> {
        outcome.tools.iter().map(|t| t.name.as_str()).collect()
    }

    fn catalog() -> Vec<SearchableTool> {
        vec![
            tool("orchestrator_capabilities", "Describe providers", 0),
            tool("delegate_task", "Delegate work to a child agent", 0),
            tool("task_status", "Status of a delegated task", 0),
            tool("task_list", "List delegated tasks", 0),
            tool("schedule_task", "Schedule a prompt to run later", 0),
            tool("usage_status", "Show provider usage", 0),
            tool(TOOL_SEARCH, "Search tools", 0),
            tool(TOOL_CALL, "Call a tool", 0),
        ]
    }

    #[test]
    fn starts_with_core_tools_only() {
        let exposure = ToolExposure::new();
        for name in [
            "orchestrator_capabilities",
            "delegate_task",
            "task_status",
            TOOL_SEARCH,
        ] {
            assert!(exposure.is_listed("s", name, ToolExposureMode::Deferred));
        }
        assert!(!exposure.is_listed("s", "usage_status", ToolExposureMode::Deferred));
        assert!(!exposure.is_listed("s", TOOL_CALL, ToolExposureMode::Deferred));
    }

    #[test]
    fn deferred_search_lists_tools_per_session() {
        let mut exposure = ToolExposure::new();
        let out = exposure.search("a", "usage", ToolExposureMode::Deferred, &catalog());
        assert_eq!(names(&out), ["usage_status"]);
        assert!(out.list_changed);
        assert!(out.tools[0].input_schema.is_none());
        assert!(exposure.is_listed("a", "usage_status", ToolExposureMode::Deferred));
        assert!(!exposure.is_listed("b", "usage_status", ToolExposureMode::Deferred));
    }

    #[test]
    fn empty_search_does_not_announce_or_load() {
        let mut exposure = ToolExposure::new();
        let out = exposure.search("a", "zzz", ToolExposureMode::Deferred, &catalog());
        assert!(out.tools.is_empty() && !out.list_changed);
        let out = exposure.search("a", "  !! ", ToolExposureMode::Deferred, &catalog());
        assert!(out.tools.is_empty() && !out.list_changed);
    }

    #[test]
    fn search_ranks_exact_name_over_substring_over_description() {
        let tools = vec![
            tool("alpha", "mentions task_list somewhere", 0),
            tool("my_task_list_helper", "x", 0),
            tool("task_list", "x", 0),
        ];
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "task_list", ToolExposureMode::Deferred, &tools);
        assert_eq!(names(&out), ["task_list", "my_task_list_helper", "alpha"]);
    }

    #[test]
    fn search_excludes_search_call_and_disabled_tools() {
        let mut tools = catalog();
        tools
            .iter_mut()
            .find(|t| t.name == "usage_status")
            .unwrap()
            .enabled = false;
        let mut exposure = ToolExposure::new();
        let out = exposure.search(
            "s",
            "tool usage call search",
            ToolExposureMode::Deferred,
            &tools,
        );
        assert!(!names(&out).contains(&TOOL_SEARCH));
        assert!(!names(&out).contains(&TOOL_CALL));
        assert!(!names(&out).contains(&"usage_status"));
    }

    #[test]
    fn query_is_case_insensitive_and_tokenized() {
        let mut exposure = ToolExposure::new();
        let out = exposure.search(
            "s",
            "USAGE,delegate_task!",
            ToolExposureMode::Deferred,
            &catalog(),
        );
        assert_eq!(names(&out), ["delegate_task", "usage_status"]);
    }

    #[test]
    fn results_capped_at_max() {
        let tools: Vec<_> = (0..MAX_RESULTS + 5)
            .map(|i| tool(&format!("widget_{i}"), "w", 0))
            .collect();
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "widget", ToolExposureMode::Deferred, &tools);
        assert_eq!(out.tools.len(), MAX_RESULTS);
    }

    #[test]
    fn proxy_search_never_lists_tools_and_includes_schema() {
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "usage", ToolExposureMode::DeferredProxy, &catalog());
        assert!(!out.list_changed);
        assert!(out.tools[0].input_schema.is_some());
        assert!(!exposure.is_listed("s", "usage_status", ToolExposureMode::Deferred));
        assert!(exposure.is_listed("s", TOOL_CALL, ToolExposureMode::DeferredProxy));
        assert!(exposure.is_listed("s", TOOL_SEARCH, ToolExposureMode::DeferredProxy));
        assert!(!exposure.is_listed("s", "usage_status", ToolExposureMode::DeferredProxy));
    }

    #[test]
    fn reminder_query_surfaces_schedule_task_in_proxy_mode_only() {
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "reminder", ToolExposureMode::DeferredProxy, &catalog());
        assert!(names(&out).contains(&"schedule_task"));
        let out = exposure.search("s", "reminder", ToolExposureMode::Deferred, &catalog());
        assert!(!names(&out).contains(&"schedule_task"));
    }

    #[test]
    fn proxy_payload_stays_under_budget_by_dropping_schemas() {
        let tools: Vec<_> = (0..MAX_RESULTS)
            .map(|i| tool(&format!("big_{i}"), "big tool", 3_000))
            .collect();
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "big", ToolExposureMode::DeferredProxy, &tools);
        let rendered: Vec<Value> = out.tools.iter().map(ListedTool::to_json).collect();
        assert!(payload_bytes(&rendered) <= MAX_PROXY_SCHEMA_BYTES);
        assert!(!out.tools.is_empty());
        assert!(out.tools[0].input_schema.is_some());
        assert!(out.tools.iter().any(|t| t.input_schema.is_none()));
    }

    #[test]
    fn proxy_oversized_first_tool_is_truncated_not_dropped() {
        let long = "d".repeat(MAX_PROXY_SCHEMA_BYTES * 2);
        let tools = vec![tool("huge", &long, 0), tool("huge_two", "huge", 0)];
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "huge", ToolExposureMode::DeferredProxy, &tools);
        assert_eq!(out.tools.len(), 1);
        assert!(out.tools[0].description.ends_with(TRUNCATION_NOTE));
        assert_eq!(
            out.tools[0].description.chars().count(),
            TRUNCATED_DESCRIPTION_CHARS + TRUNCATION_NOTE.chars().count()
        );
        assert!(out.tools[0].input_schema.is_none());
    }

    #[test]
    fn proxy_stops_at_first_tool_that_cannot_fit() {
        let big = "d".repeat(MAX_PROXY_SCHEMA_BYTES);
        let tools = vec![
            tool("fit_a", "small", 0),
            tool("fit_b", &big, 0),
            tool("fit_c", "small", 0),
        ];
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "fit", ToolExposureMode::DeferredProxy, &tools);
        assert_eq!(names(&out), ["fit_a"]);
    }

    #[test]
    fn truncation_respects_multibyte_characters() {
        let long = "é".repeat(MAX_PROXY_SCHEMA_BYTES);
        let tools = vec![tool("accent", &long, 0)];
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "accent", ToolExposureMode::DeferredProxy, &tools);
        assert!(out.tools[0]
            .description
            .starts_with(&"é".repeat(TRUNCATED_DESCRIPTION_CHARS)));
    }

    #[test]
    fn session_state_is_bounded_keeping_newest() {
        let mut exposure = ToolExposure::new();
        let tools = catalog();
        for i in 0..MAX_SESSIONS + 3 {
            exposure.search(
                &format!("s{i}"),
                "usage",
                ToolExposureMode::Deferred,
                &tools,
            );
        }
        assert_eq!(exposure.loaded.len(), MAX_SESSIONS);
        assert!(!exposure.is_listed("s0", "usage_status", ToolExposureMode::Deferred));
        assert!(exposure.is_listed(
            &format!("s{}", MAX_SESSIONS + 2),
            "usage_status",
            ToolExposureMode::Deferred
        ));
    }

    #[test]
    fn touching_a_session_refreshes_its_recency() {
        let mut exposure = ToolExposure::new();
        let tools = catalog();
        exposure.search("old", "usage", ToolExposureMode::Deferred, &tools);
        for i in 0..MAX_SESSIONS - 1 {
            exposure.search(
                &format!("s{i}"),
                "usage",
                ToolExposureMode::Deferred,
                &tools,
            );
        }
        exposure.search("old", "delegate", ToolExposureMode::Deferred, &tools);
        exposure.search("extra", "usage", ToolExposureMode::Deferred, &tools);
        assert!(exposure.is_listed("old", "usage_status", ToolExposureMode::Deferred));
        assert!(!exposure.is_listed("s0", "usage_status", ToolExposureMode::Deferred));
    }

    #[test]
    fn loaded_tools_accumulate_across_searches() {
        let mut exposure = ToolExposure::new();
        exposure.search("s", "usage", ToolExposureMode::Deferred, &catalog());
        exposure.search("s", "schedule", ToolExposureMode::Deferred, &catalog());
        assert!(exposure.is_listed("s", "usage_status", ToolExposureMode::Deferred));
        assert!(exposure.is_listed("s", "schedule_task", ToolExposureMode::Deferred));
    }
}
