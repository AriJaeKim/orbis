//! Deferred MCP tool exposure and tool-search result budgeting.
//!
//! Proxy clients start with discovery and invocation only. In
//! `Deferred` mode the matches are then listed to that session from now on, while in
//! `DeferredProxy` mode discovery returns signatures or requested schemas. Known names
//! remain callable directly in either mode. Only legacy discovery changes the list.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! (apps/server/src/mcp/McpToolExposure.ts).
//! Ranking inspired by earendil-works/pi (packages/codemode/src/ranking.ts) and
//! NousResearch/hermes-agent (tools/deferral.py), both MIT. See NOTICE.
#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap, VecDeque};

use serde_json::{json, Value};

mod ranking;
use ranking::rank_tools;
#[cfg(test)]
use fw_core::bm25::stem_english;

pub const TOOL_SEARCH: &str = "tool_search";
pub const TOOL_CALL: &str = "tool_call";

/// Compact MCP descriptor for `tool_search` in `mode`.
pub fn tool_search_descriptor(mode: ToolExposureMode) -> Value {
    let description = if mode == ToolExposureMode::DeferredProxy {
        "Find signatures by keyword. Exact name or detail=full gives schemas."
    } else {
        "Find additional tools by keyword and add them to this session's tool list."
    };
    json!({
        "name": TOOL_SEARCH,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "detail": { "type": "string", "enum": ["signature", "full"] }
            },
            "required": ["query"],
            "additionalProperties": false
        }
    })
}

/// Validate and unwrap a `DeferredProxy` `tool_call` payload (`{"name": ..., "arguments"?: {...}}`).
pub fn unwrap_proxy_call(
    args: &mut serde_json::Map<String, Value>,
) -> Result<String, &'static str> {
    if args.keys().any(|k| k != "name" && k != "arguments") {
        return Err("unknown tool_call argument");
    }
    let target = args
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && *s != TOOL_SEARCH && *s != TOOL_CALL)
        .map(str::to_owned)
        .ok_or("unknown tool")?;
    *args = match args.remove("arguments") {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(m)) => m,
        Some(_) => return Err("arguments must be an object"),
    };
    Ok(target)
}

/// Compact MCP descriptor for `tool_call` in `DeferredProxy` mode.
pub fn tool_call_descriptor() -> Value {
    json!({
        "name": TOOL_CALL,
        "description": "Call any enabled tool by name.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "arguments": { "type": "object" }
            },
            "required": ["name"],
            "additionalProperties": false
        }
    })
}

/// Tools a legacy `Deferred` client lists before it searches.
const DIRECT_TOOLS: [&str; 4] = [
    "orchestrator_capabilities",
    "delegate_task",
    "task_status",
    TOOL_SEARCH,
];
/// Most tools one search returns.
pub const MAX_RESULTS: usize = 10;
/// Inline search payload budget; comfortably under the ~10 KB client cap.
pub const MAX_PROXY_SCHEMA_BYTES: usize = 8_000;
/// Sessions remembered; ended sessions are never reported, so only the newest are kept.
pub const MAX_SESSIONS: usize = 256;
/// Description characters kept when a lone tool exceeds the budget.
pub const TRUNCATED_DESCRIPTION_CHARS: usize = 200;
const TRUNCATION_NOTE: &str = " (Truncated: exceeds response budget.)";

/// How the client discovers tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolExposureMode {
    /// Default: list only search and invocation. Known tools remain callable directly.
    #[default]
    DeferredProxy,
    /// Legacy opt-in (`--defer-tools`): searched tools are listed to the session afterwards.
    Deferred,
    /// Opt-out (`--eager-tools`): all enabled tools are listed upfront.
    Eager,
}

/// A tool as returned from search.
#[derive(Debug, Clone, PartialEq)]
pub struct ListedTool {
    pub name: String,
    pub description: String,
    pub input_schema: Option<Value>,
    /// Required and optional parameter types from the sanitized descriptor.
    pub signature: Option<Value>,
}

impl ListedTool {
    pub(crate) fn to_json(&self) -> Value {
        let mut value = self.signature.clone().unwrap_or_else(|| json!({}));
        value["name"] = json!(self.name);
        value["description"] = json!(self.description);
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
    pub omitted_count: usize,
    /// A full schema was requested but at least one returned match was downgraded.
    pub schema_omitted: bool,
    /// True when the session's tool list grew and `tools/list_changed` should be announced.
    pub list_changed: bool,
}

/// Budget for the escaped text and optional structured copy, excluding the envelope.
#[derive(Clone, Copy)]
pub(crate) struct SearchBudget {
    pub dual: bool,
    pub bytes: usize,
}

impl SearchBudget {
    fn cost(self, value: &Value) -> usize {
        let inner = value.to_string();
        // The outer quotes belong to the frame, not to each array element.
        let raw = if self.dual { inner.len() } else { 0 };
        Value::String(inner).to_string().len() - 2 + raw
    }
}

impl SearchOutcome {
    pub(crate) fn payload(&self) -> Value {
        let mut payload = search_metadata(self.omitted_count, self.schema_omitted);
        payload["tools"] = Value::Array(self.tools.iter().map(ListedTool::to_json).collect());
        payload
    }
}

fn search_metadata(omitted: usize, downgraded: bool) -> Value {
    json!({"tools": [], "omitted_count": omitted, "schema_omitted": downgraded})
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
        self.search_with_detail(
            session,
            query,
            mode,
            tools,
            None,
            SearchBudget {
                dual: false,
                bytes: MAX_PROXY_SCHEMA_BYTES,
            },
        )
    }

    pub(crate) fn search_with_detail(
        &mut self,
        session: &str,
        query: &str,
        mode: ToolExposureMode,
        tools: &[SearchableTool],
        detail: Option<&str>,
        budget: SearchBudget,
    ) -> SearchOutcome {
        let proxy = mode == ToolExposureMode::DeferredProxy;
        let (ranked, total) = rank_tools(tools, query, proxy);
        let exact = ranked.first().is_some_and(|tool| tool.name.eq_ignore_ascii_case(query.trim()));
        let full = detail.map_or(proxy && exact, |value| value == "full");
        let mut outcome = budgeted(&ranked, total, full, budget);
        if !proxy && mode != ToolExposureMode::Eager && !outcome.tools.is_empty() {
            outcome.list_changed = outcome
                .tools
                .iter()
                .any(|tool| !self.is_listed(session, &tool.name, mode));
            self.load(session, outcome.tools.iter().map(|tool| tool.name.clone()));
        }
        outcome
    }

    /// Whether `tool` is visible to `session` in `mode`.
    pub fn is_listed(&self, session: &str, tool: &str, mode: ToolExposureMode) -> bool {
        match mode {
            ToolExposureMode::Eager => true,
            ToolExposureMode::DeferredProxy => matches!(tool, TOOL_SEARCH | TOOL_CALL),
            ToolExposureMode::Deferred => {
                DIRECT_TOOLS.contains(&tool)
                    || self.loaded.get(session).is_some_and(|l| l.contains(tool))
            }
        }
    }
}

fn signature(tool: &SearchableTool) -> ListedTool {
    let schema = &tool.input_schema;
    let mut types = json!({"required": {}, "optional": {}});
    if let Some(properties) = schema["properties"].as_object() {
        for (name, parameter) in properties {
            let required = schema["required"].as_array()
                .is_some_and(|names| names.iter().any(|key| key == name));
            let group = if required { "required" } else { "optional" };
            types[group][name] = parameter.get("type").cloned().unwrap_or_else(|| json!("any"));
        }
    }
    let first = tool.description.lines().next().unwrap_or_default();
    let summary = first.split_once(". ").map_or(first, |(sentence, _)| sentence);
    ListedTool {
        name: tool.name.clone(),
        description: summary.chars().take(120).collect(),
        input_schema: None,
        signature: Some(types),
    }
}

/// Prefer requested schemas, then signatures, preserving rank order.
fn budgeted(
    found: &[&SearchableTool],
    total: usize,
    include_schema: bool,
    budget: SearchBudget,
) -> SearchOutcome {
    // Reserve the largest possible count and boolean before selecting matches.
    let mut bytes = budget.cost(&search_metadata(total, false));
    let limit = budget.bytes.min(MAX_PROXY_SCHEMA_BYTES);
    let mut results = Vec::new();
    for &tool in found {
        let full = include_schema.then(|| ListedTool {
            name: tool.name.clone(),
            description: tool.description.clone(),
            input_schema: Some(tool.input_schema.clone()),
            signature: None,
        });
        let fallback = || ListedTool {
            name: tool.name.clone(),
            description: format!(
                "{}{TRUNCATION_NOTE}",
                tool.description
                    .chars()
                    .take(TRUNCATED_DESCRIPTION_CHARS)
                    .collect::<String>()
            ),
            input_schema: None,
            signature: None,
        };
        let separator = usize::from(!results.is_empty()) * (1 + usize::from(budget.dual));
        let mut candidates = full
            .into_iter()
            .chain(std::iter::once_with(|| signature(tool)))
            .chain(std::iter::once_with(fallback).take(usize::from(results.is_empty())));
        let Some(candidate) = candidates.find(|candidate| {
            let next = bytes + separator + budget.cost(&candidate.to_json());
            if next > limit {
                return false;
            }
            bytes = next;
            true
        }) else {
            break;
        };
        let truncated = candidate.input_schema.is_none() && candidate.signature.is_none();
        results.push(candidate);
        if truncated {
            break;
        }
    }
    SearchOutcome {
        omitted_count: total - results.len(),
        schema_omitted: include_schema && results.iter().any(|tool| tool.input_schema.is_none()),
        tools: results,
        list_changed: false,
    }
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
    fn default_exposure_mode_is_deferred_proxy_with_lean_direct_tools() {
        assert_eq!(ToolExposureMode::default(), ToolExposureMode::DeferredProxy);
        let exposure = ToolExposure::new();
        for name in [TOOL_SEARCH, TOOL_CALL] {
            assert!(exposure.is_listed("s", name, ToolExposureMode::DeferredProxy), "{name}");
        }
        assert!(!exposure.is_listed("s", "delegate_task", ToolExposureMode::DeferredProxy));
        assert!(!exposure.is_listed("s", "usage_status", ToolExposureMode::DeferredProxy));
    }

    #[test]
    fn starts_with_core_tools_only() {
        let exposure = ToolExposure::new();
        for name in ["orchestrator_capabilities", "delegate_task", "task_status", TOOL_SEARCH] {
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
        for query in ["", "  !! ", "___"] {
            let out = exposure.search("a", query, ToolExposureMode::Deferred, &catalog());
            assert!(out.tools.is_empty() && !out.list_changed);
        }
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
        let proxy = ToolExposureMode::DeferredProxy;
        let out = exposure.search("s", " TASK_LIST ", proxy, &tools);
        assert_eq!(names(&out), ["task_list"]);
        assert_eq!(out.tools[0].input_schema.as_ref(), Some(&tools[2].input_schema));
        assert!(exposure.search("s", "task", proxy, &tools).tools.len() > 1);
    }

    #[test]
    fn english_forms_match_words_and_identifier_parts() {
        let catalog = [
            tool("catalog_search", "Look up an entry", 0),
            tool("cron", "Schedule a reminder", 0),
            tool("notify_client", "Send an alert", 0),
            tool("alerts", "Send a notification", 0),
            tool("observe", "Policy deployment and connection status", 0),
            tool("api", "Run it as is", 0),
        ];
        let mut exposure = ToolExposure::new();
        for (query, expected) in [
            ("searching", vec!["catalog_search"]),
            ("searched", vec!["catalog_search"]),
            ("schedules", vec!["cron"]),
            ("notifications", vec!["notify_client", "alerts"]),
            ("notify", vec!["notify_client", "alerts"]),
            ("deploy connect", vec!["observe"]),
            ("api", vec!["api"]),
        ] {
            let out = exposure.search("s", query, ToolExposureMode::Deferred, &catalog);
            assert_eq!(names(&out), expected, "{query}");
        }
        for word in ["is", "as", "go", "sing", "status"] {
            assert_eq!(stem_english(word), word);
        }
    }

    #[test]
    fn bm25_values_rare_terms_and_normalizes_description_length() {
        let catalog = [
            tool("alpha", "common common common", 0),
            tool("beta", "zircon permits work", 0),
            tool("gamma", "common supports work", 0),
            tool("delta", "common helps work", 0),
            tool(
                "epsilon",
                "zircon permits work with a much longer description",
                0,
            ),
            tool("eta", "common enables work", 0),
            tool("theta", "common makes work", 0),
        ];
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "common zircon", ToolExposureMode::Deferred, &catalog);
        assert_eq!(&names(&out)[..2], ["beta", "epsilon"]);
    }

    #[test]
    fn exact_then_prefix_win_and_equal_scores_break_by_name() {
        let catalog = [
            tool("search_z", "Find records", 0),
            tool("aux", "search search search", 0),
            tool("search_a", "Find records", 0),
            tool("search", "Find records", 0),
        ];
        let out = ToolExposure::new().search("s", " search ", ToolExposureMode::Deferred, &catalog);
        assert_eq!(names(&out), ["search", "search_a", "search_z", "aux"]);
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
        for name in ["usage_status", TOOL_SEARCH, TOOL_CALL] {
            assert!(!names(&exposure.search("s", name, ToolExposureMode::DeferredProxy, &tools)).contains(&name));
        }
        let out = exposure.search(
            "s", "tool usage call search",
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
        assert_eq!(out.payload()["omitted_count"], 5);
        assert_eq!(out.payload()["schema_omitted"], false);
    }

    #[test]
    fn proxy_search_never_lists_tools_and_returns_signatures() {
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "usage", ToolExposureMode::DeferredProxy, &catalog());
        assert!(!out.list_changed);
        assert!(out.tools[0].input_schema.is_none());
        assert!(out.tools[0].signature.is_some());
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
        let out = exposure.search_with_detail(
            "s",
            "big",
            ToolExposureMode::DeferredProxy,
            &tools,
            Some("full"),
            SearchBudget {
                dual: false,
                bytes: MAX_PROXY_SCHEMA_BYTES,
            },
        );
        let rendered: Vec<Value> = out.tools.iter().map(ListedTool::to_json).collect();
        assert!(out.payload()["schema_omitted"].as_bool().unwrap());
        assert!(
            serde_json::to_string(&out.payload().to_string())
                .unwrap()
                .len()
                <= MAX_PROXY_SCHEMA_BYTES
        );
        // Verify even heavily quoted schemas stay under the 10 KB inline JSON-RPC frame cap.
        let inner = serde_json::to_string(&json!({ "tools": rendered })).unwrap();
        let wrapped = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "content": [{ "type": "text", "text": inner }],
                "isError": false
            }
        }))
        .unwrap();
        assert!(wrapped.len() < 10_000, "escaped frame {} B must stay < 10_000 B", wrapped.len());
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
        assert_eq!(out.tools[0].description, "d".repeat(120));
        assert!(out.tools[0].signature.is_some());
        assert!(out.tools[0].input_schema.is_none());
    }

    #[test]
    fn proxy_summarizes_long_descriptions_without_losing_later_matches() {
        let big = "d".repeat(MAX_PROXY_SCHEMA_BYTES);
        let tools = vec![
            tool("fit_a", "small", 0),
            tool("fit_b", &big, 0),
            tool("fit_c", "small", 0),
        ];
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "fit", ToolExposureMode::DeferredProxy, &tools);
        assert_eq!(names(&out), ["fit_a", "fit_b", "fit_c"]);
    }

    #[test]
    fn truncation_respects_multibyte_characters() {
        let long = "é".repeat(MAX_PROXY_SCHEMA_BYTES);
        let tools = vec![tool("accent", &long, 0)];
        let mut exposure = ToolExposure::new();
        let out = exposure.search("s", "accent", ToolExposureMode::DeferredProxy, &tools);
        assert!(out.tools[0]
            .description
            .starts_with(&"é".repeat(120)));
    }

    #[test]
    fn session_state_is_bounded_keeping_newest() {
        let mut exposure = ToolExposure::new();
        let tools = catalog();
        for i in 0..MAX_SESSIONS + 3 {
            exposure.search(&format!("s{i}"), "usage", ToolExposureMode::Deferred, &tools);
        }
        assert_eq!(exposure.loaded.len(), MAX_SESSIONS);
        assert!(!exposure.is_listed("s0", "usage_status", ToolExposureMode::Deferred));
        assert!(exposure.is_listed(&format!("s{}", MAX_SESSIONS + 2), "usage_status", ToolExposureMode::Deferred));
    }

    #[test]
    fn touching_a_session_refreshes_its_recency() {
        let mut exposure = ToolExposure::new();
        let tools = catalog();
        exposure.search("old", "usage", ToolExposureMode::Deferred, &tools);
        for i in 0..MAX_SESSIONS - 1 {
            exposure.search(&format!("s{i}"), "usage", ToolExposureMode::Deferred, &tools);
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

    #[test]
    fn natural_language_short_words_do_not_outrank_bm25_matches() {
        let mut tools: Vec<SearchableTool> = (1..=12)
            .map(|idx| SearchableTool {
                name: format!("thread_action_{idx:02}"),
                description: "Perform an unrelated thread operation.".to_string(),
                input_schema: json!({"type": "object"}),
                enabled: true,
            })
            .collect();
        tools.push(SearchableTool {
            name: "notify_client".to_string(),
            description: "Send a notification to the client.".to_string(),
            input_schema: json!({"type": "object"}),
            enabled: true,
        });
        let (ranked, _) = rank_tools(&tools, "send a notification", false);
        assert_eq!(ranked.first().map(|t| t.name.as_str()), Some("notify_client"));

        let repo_tools = vec![
            SearchableTool {
                name: "pr_link".to_string(),
                description: "Attach a pull request URL.".to_string(),
                input_schema: json!({"type": "object"}),
                enabled: true,
            },
            SearchableTool {
                name: "fs_read".to_string(),
                description: "List files in the repo.".to_string(),
                input_schema: json!({"type": "object"}),
                enabled: true,
            },
        ];
        let (ranked_repo, _) = rank_tools(&repo_tools, "list files in repo", false);
        assert_eq!(ranked_repo.first().map(|t| t.name.as_str()), Some("fs_read"));
    }
}
