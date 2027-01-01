use super::{
    BYTES_PER_TOKEN_EST, DeviceTier, INLINE_CONTEXT_SKIP_MAX_WORDS, MAX_RAG_INJECT_BYTES,
    META_CHAT_MAX_WORDS, MIN_RAG_STAGE_TIMEOUT_MS, ModeRagDefaults, ProjectRagOverride,
    RAG_STAGE_TIMEOUT_MS, RagEngineKind, RagPolicyConfig, RagUiMode, THIN_WEARABLE_TOKEN_BUDGET,
    TRIVIAL_PROMPT_MAX_CHARS, TRIVIAL_PROMPT_MAX_WORDS,
    intent::{QueryIntent, classify_query_intent},
};
use crate::thread_rag::extract_substantive_terms;
use serde::{Deserialize, Serialize};

const TRIVIAL_GREETINGS: &[&str] = &[
    "hi",
    "hello",
    "hey",
    "thanks",
    "thank you",
    "thx",
    "ty",
    "ok",
    "okay",
    "yes",
    "no",
    "yep",
    "nope",
    "sure",
    "got it",
    "sounds good",
    "lgtm",
    "ping",
    "good morning",
    "good afternoon",
    "good evening",
    "good night",
    "bye",
    "goodbye",
    "cool",
    "nice",
    "great",
    "awesome",
];

const CODE_KEYWORDS: &[&str] = &[
    "refactor",
    "implement",
    "fix",
    "bug",
    "caller",
    "callers",
    "struct",
    "function",
    "method",
    "compile",
    "clippy",
    "stack trace",
    "panic",
    "module",
    "endpoint",
    "symbol",
    "ast",
    "unittest",
    "unit test",
    "regression",
    "typecheck",
    "cargo",
    "pytest",
    "rust",
    "typescript",
    "python",
];

const DOC_THREAD_KEYWORDS: &[&str] = &[
    "spec",
    "specification",
    "design doc",
    "prior decision",
    "previous decision",
    "earlier thread",
    "last thread",
    "what did we decide",
    "ui",
    "layout",
    "wireframe",
    "readme",
    "roadmap",
    "changelog",
    "meeting",
    "memo",
    "policy",
    "convention",
    "prd",
    "onboarding",
    "marketing copy",
    "ui copy",
    "copywriting",
    "documentation",
];

const RECALL_SEARCH_CUES: &[&str] = &[
    "recall",
    "remember",
    "find in",
    "search for",
    "search our",
    "look up",
    "what did we",
    "did we discuss",
    "from before",
    "last time we",
    "previous thread",
    "prior thread",
];

const META_CONVERSATION_PHRASES: &[&str] = &[
    "this convo",
    "this conversation",
    "this chat",
    "our convo",
    "our conversation",
    "our chat",
    "copy and paste",
    "copy and pastable",
    "copy and pasteable",
    "copy-paste",
    "copy-pastable",
    "copy-pasteable",
    "copy paste",
    "pastable",
    "pasteable",
    "copyable",
    "summarize this",
    "summarize above",
    "reformat this",
    "rewrite this",
    "format this",
    "clean this up",
    "make this shorter",
    "make this concise",
    "make this readable",
    "make it shorter",
    "make it concise",
    "make it readable",
    "plain text",
];

const LOOKUP_CUES: &[&str] = &[
    "rag", "retrieve", "lookup", "look up", "search", "grep", "locate", "find",
    "repo", "repository", "codebase", "source code", "architecture", "debug",
    "traceback", "error", "exception", "stacktrace", "exit code", "crash",
    "timeout", "timed out", "panicked", "segmentation fault", "http status",
    "pull request", "pr", "issue", "backlog", "modules", "orbit visualizer",
    "git", "commit", "code", "implementation", "dependency", "dependencies", "tests",
    "workspace", "this project", "our project", "docs", "file", "files", "logs",
];

const CROSS_REPO_SEARCH_CUES: &[&str] = &[
    "across the repo",
    "other files",
    "callers",
    "references",
    "prior decision",
    "earlier thread",
    "where else",
    "whole repo",
    "codebase",
];

const CODE_FILE_EXTENSIONS: &[&str] = &[
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".java", ".kt", ".swift", ".c", ".cc",
    ".cpp", ".h", ".hpp", ".cs", ".rb", ".sh", ".ps1", ".sql", ".toml",
];

const DOC_FILE_EXTENSIONS: &[&str] = &[".md", ".mdx", ".txt", ".rst", ".adoc", ".html", ".css"];

/// Inputs evaluated by [`DynamicRagRouter::route`].
#[derive(Debug, Clone)]
pub struct RagRouteInput<'a> {
    pub prompt: &'a str,
    pub category: Option<&'a str>,
    pub touched_paths: &'a [String],
    pub project: Option<&'a str>,
    pub mode: Option<&'a str>,
    pub device_tier_override: Option<DeviceTier>,
    pub rag_auto_inject_override: Option<bool>,
    pub has_inline_file_context: bool,
}

impl<'a> RagRouteInput<'a> {
    /// Construct minimal route input for a prompt string.
    #[must_use]
    pub fn for_prompt(prompt: &'a str) -> Self {
        Self {
            prompt,
            category: None,
            touched_paths: &[],
            project: None,
            mode: None,
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        }
    }
}

/// Deterministic routing decision emitted by [`DynamicRagRouter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RagRouteDecision {
    pub engine: RagEngineKind,
    pub token_budget: u32,
    pub max_inject_bytes: usize,
    pub max_hits: usize,
    pub timeout_ms: u64,
    pub metadata_only: bool,
    pub device_tier: DeviceTier,
    pub mode: RagUiMode,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_source_ids: Vec<String>,
}

/// Task-aware, mode-aware, device-aware, and project-aware Dynamic RAG router.
#[derive(Debug, Clone)]
pub struct DynamicRagRouter {
    config: RagPolicyConfig,
}

impl Default for DynamicRagRouter {
    fn default() -> Self {
        Self::new(RagPolicyConfig::default())
    }
}

impl DynamicRagRouter {
    /// Create a router from a validated (or default) [`RagPolicyConfig`].
    #[must_use]
    pub fn new(config: RagPolicyConfig) -> Self {
        Self { config }
    }

    /// Borrow the active [`RagPolicyConfig`].
    #[must_use]
    pub fn config(&self) -> &RagPolicyConfig {
        &self.config
    }

    /// Deterministically select the RAG engine, token/byte budget, and retrieval mode.
    #[must_use]
    pub fn route(&self, input: &RagRouteInput<'_>) -> RagRouteDecision {
        self.route_with_selection(input, None)
    }

    pub(super) fn project_override(&self, input: &RagRouteInput<'_>) -> Option<&ProjectRagOverride> {
        input.project
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|pid| self.config.project_overrides.get(pid))
    }

    pub(super) fn route_with_selection(
        &self,
        input: &RagRouteInput<'_>,
        selection: Option<RagEngineKind>,
    ) -> RagRouteDecision {
        let mode = input
            .mode
            .and_then(RagUiMode::parse)
            .unwrap_or(RagUiMode::Default);
        let project_override = self.project_override(input);

        let device_tier = input
            .device_tier_override
            .or_else(|| project_override.and_then(|o| o.device_tier))
            .unwrap_or(self.config.device_tier);

        let timeout_ms = self
            .config
            .stage_timeout_ms
            .clamp(MIN_RAG_STAGE_TIMEOUT_MS, RAG_STAGE_TIMEOUT_MS);

        let effective_enabled = match input.rag_auto_inject_override {
            Some(flag) => flag,
            None => project_override
                .and_then(|o| o.enabled)
                .unwrap_or(self.config.rag_auto_inject),
        };

        let metadata_only =
            device_tier == DeviceTier::ThinWearable && !self.config.federated_peer_available;

        if !effective_enabled || selection == Some(RagEngineKind::None) {
            return RagRouteDecision {
                engine: RagEngineKind::None,
                token_budget: 0,
                max_inject_bytes: 0,
                max_hits: 0,
                timeout_ms,
                metadata_only,
                device_tier,
                mode,
                reason: "rag_auto_inject_disabled".to_owned(),
                custom_source_ids: Vec::new(),
            };
        }

        let mode_defaults = self.config.defaults_for_mode(mode);
        let mut token_budget = project_override
            .and_then(|o| o.max_tokens)
            .unwrap_or(mode_defaults.max_tokens);
        if device_tier == DeviceTier::ThinWearable {
            token_budget = token_budget.min(THIN_WEARABLE_TOKEN_BUDGET);
        }
        let token_byte_cap = (token_budget as usize).saturating_mul(BYTES_PER_TOKEN_EST);
        let configured_byte_cap = project_override
            .and_then(|o| o.max_inject_bytes)
            .unwrap_or_else(|| {
                mode_defaults
                    .max_inject_bytes
                    .min(self.config.max_inject_bytes)
            });
        let max_inject_bytes = configured_byte_cap
            .min(token_byte_cap)
            .min(MAX_RAG_INJECT_BYTES);
        let max_hits = device_tier.default_max_hits();
        let custom_source_ids = self.resolve_custom_sources(mode_defaults, project_override);

        // A selected project, category or engine is not evidence of a lookup request.
        let trimmed = input.prompt.trim();
        let prompt_lower = trimmed.to_ascii_lowercase();
        let lookup = contains_any_phrase(&prompt_lower, LOOKUP_CUES)
            || has_domain_identifier_cue(trimmed)
            || (contains_any_phrase(&prompt_lower, RECALL_SEARCH_CUES)
                && !extract_substantive_terms(trimmed).is_empty());
        let skip_reason = if input.has_inline_file_context && !lookup
            && should_skip_for_inline_file(&prompt_lower)
        {
            Some("exact_file_provided")
        } else if lookup
            || input
                .touched_paths
                .iter()
                .any(|path| !path.trim().is_empty())
            || has_domain_phrase(&prompt_lower)
        {
            None
        } else if is_trivial_greeting(&prompt_lower) {
            Some("trivial_prompt")
        } else if is_meta_conversation_prompt(&prompt_lower) {
            Some("meta_conversation_prompt")
        } else if is_trivial_prompt(&prompt_lower) {
            Some("trivial_prompt")
        } else {
            Some("casual_chat_no_repo_cue")
        };
        if let Some(reason) = skip_reason {
            return RagRouteDecision {
                engine: RagEngineKind::None,
                token_budget: 0,
                max_inject_bytes: 0,
                max_hits: 0,
                timeout_ms,
                metadata_only,
                device_tier,
                mode,
                reason: reason.to_owned(),
                custom_source_ids: Vec::new(),
            };
        }

        // Explicit off remains off. A thin device with a peer must never run a local
        // content engine with metadata_only=false, even under a project override.
        let project_engine = project_override.and_then(|o| o.forced_engine);
        let (engine, reason) = if project_engine == Some(RagEngineKind::None) {
            (RagEngineKind::None, "project_override")
        } else if device_tier == DeviceTier::ThinWearable && self.config.federated_peer_available {
            (RagEngineKind::Federated, "thin_device_federated")
        } else if let Some(forced) = project_engine {
            (forced, "project_override")
        } else if let Some(selected) = selection {
            (selected, "rag_engine_selection")
        } else if mode_defaults.auto_select {
            select_engine_for_task(
                trimmed,
                &prompt_lower,
                input.category,
                input.touched_paths,
                mode_defaults.default_engine,
            )
        } else {
            (mode_defaults.default_engine, "mode_default")
        };

        let final_reason = if metadata_only && engine.is_active() {
            "thin_device_metadata_only"
        } else {
            reason
        };

        RagRouteDecision {
            engine,
            token_budget: if engine.is_active() { token_budget } else { 0 },
            max_inject_bytes: if engine.is_active() {
                max_inject_bytes
            } else {
                0
            },
            max_hits: if engine.is_active() { max_hits } else { 0 },
            timeout_ms,
            metadata_only,
            device_tier,
            mode,
            reason: final_reason.to_owned(),
            custom_source_ids: if engine.is_active() {
                custom_source_ids
            } else {
                Vec::new()
            },
        }
    }

    fn resolve_custom_sources(
        &self,
        mode_defaults: ModeRagDefaults,
        project_override: Option<&ProjectRagOverride>,
    ) -> Vec<String> {
        if !mode_defaults.allow_custom_sources {
            return Vec::new();
        }
        if let Some(ov) = project_override
            && !ov.custom_source_ids.is_empty()
        {
            return ov
                .custom_source_ids
                .iter()
                .filter(|id| {
                    self.config
                        .custom_sources
                        .iter()
                        .any(|s| s.enabled && s.id == **id)
                })
                .cloned()
                .collect();
        }
        self.config
            .custom_sources
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.id.clone())
            .collect()
    }
}

fn select_engine_for_task(
    prompt: &str,
    prompt_lower: &str,
    category: Option<&str>,
    touched_paths: &[String],
    mode_default: RagEngineKind,
) -> (RagEngineKind, &'static str) {
    let has_code_path = touched_paths.iter().any(|p| is_code_path(p));
    let has_doc_path = !touched_paths.is_empty() && touched_paths.iter().all(|p| is_doc_path(p));

    match classify_query_intent(prompt, category, touched_paths) {
        QueryIntent::Conceptual => (RagEngineKind::Hybrid, "task_conceptual_hybrid"),
        QueryIntent::ErrorDiagnostic => (RagEngineKind::Hybrid, "task_diagnostic_hybrid"),
        QueryIntent::DocThread => (RagEngineKind::DocThread, "task_spec_doc_thread"),
        QueryIntent::CodeAction => (RagEngineKind::SymbolAst, "task_code_symbol_ast"),
        QueryIntent::ExactIdentifier => {
            if has_code_path {
                (RagEngineKind::SymbolAst, "task_code_symbol_ast")
            } else {
                (mode_default, "task_exact_identifier")
            }
        }
        QueryIntent::PathScoped => {
            if has_doc_path {
                (RagEngineKind::DocThread, "task_spec_doc_thread")
            } else if has_code_path {
                (RagEngineKind::SymbolAst, "task_code_symbol_ast")
            } else {
                (mode_default, "task_path_scoped")
            }
        }
        QueryIntent::General => {
            if contains_any_phrase(prompt_lower, RECALL_SEARCH_CUES) {
                (RagEngineKind::Hybrid, "task_recall_hybrid")
            } else {
                (mode_default, "mode_default")
            }
        }
    }
}

fn is_trivial_greeting(prompt_lower: &str) -> bool {
    let normalized = strip_edge_punctuation(prompt_lower);
    normalized.is_empty() || TRIVIAL_GREETINGS.contains(&normalized.as_str())
}

fn is_meta_conversation_prompt(prompt_lower: &str) -> bool {
    let normalized = strip_edge_punctuation(prompt_lower);
    if normalized.is_empty() {
        return true;
    }
    let word_count = normalized.split_whitespace().count();
    word_count <= META_CHAT_MAX_WORDS && contains_any_phrase(&normalized, META_CONVERSATION_PHRASES)
}

fn is_trivial_prompt(prompt_lower: &str) -> bool {
    let normalized = strip_edge_punctuation(prompt_lower);
    if normalized.is_empty() || TRIVIAL_GREETINGS.contains(&normalized.as_str()) {
        return true;
    }
    let word_count = normalized.split_whitespace().count();
    let char_count = normalized.chars().count();
    word_count <= TRIVIAL_PROMPT_MAX_WORDS && char_count <= TRIVIAL_PROMPT_MAX_CHARS
}

fn should_skip_for_inline_file(prompt_lower: &str) -> bool {
    if contains_any_phrase(prompt_lower, CROSS_REPO_SEARCH_CUES) {
        return false;
    }
    let word_count = prompt_lower.split_whitespace().count();
    word_count <= INLINE_CONTEXT_SKIP_MAX_WORDS
}

fn has_domain_phrase(lower: &str) -> bool {
    contains_any_phrase(lower, &["orbis", "fleet watch", "fleet-watch"])
        || contains_any_phrase(lower, CODE_KEYWORDS)
        || contains_any_phrase(lower, DOC_THREAD_KEYWORDS)
        || contains_any_phrase(lower, CROSS_REPO_SEARCH_CUES)
}

/// The outer health/link fast path is conservative about workspace references.
pub(crate) fn has_workspace_cue(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    has_domain_phrase(&lower)
        || contains_any_phrase(&lower, &["project", "our", "we", "my"])
        || contains_any_phrase(&lower, LOOKUP_CUES)
        || contains_any_phrase(&lower, RECALL_SEARCH_CUES)
        || has_domain_identifier_cue(text)
}

fn has_domain_identifier_cue(text: &str) -> bool {
    let mut words = text.split_whitespace().peekable();
    while let Some(raw) = words.next() {
        let token = raw.trim_matches(['"', '\'', '(', ')', '[', ']', ',', ';', '?', '!', '.', ':']);
        if token.contains("://") {
            if is_repo_link(token) {
                return true;
            }
            continue;
        }
        if token.is_empty() {
            continue;
        }
        let lower = token.to_ascii_lowercase();
        let file = lower.split(':').next().unwrap_or_default();
        let numbered = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
        let reference = ["#", "pr-", "pr", "bl-", "bl", "issue-", "e", "ts", "http"]
            .iter()
            .any(|prefix| lower.strip_prefix(prefix).is_some_and(numbered));
        if reference
            || (lower == "http" && words.peek().is_some_and(|s| s.len() == 3 && numbered(s)))
            || token.contains("::")
            || token.trim_matches('_').contains('_')
            || raw.contains("()")
            || token.split_once('.').is_some_and(|(lhs, rhs)| {
                !lhs.is_empty() && rhs.chars().next().is_some_and(char::is_lowercase)
                    && !matches!(rhs, "com" | "org" | "net" | "io")
            })
            || (token.starts_with('`') && token.ends_with('`') && token.len() > 2)
            || super::intent::has_camel_or_pascal_token(token)
            || (token.contains(['/', '\\']) && token.chars().any(char::is_alphabetic))
            || CODE_FILE_EXTENSIONS.iter().chain(DOC_FILE_EXTENSIONS).chain(&[
                ".json", ".yaml", ".yml", ".xml", ".lock", ".ini", ".env", ".log",
            ]).any(|ext| file.ends_with(ext))
            || matches!(token, "ENOENT" | "EACCES" | "ECONNRESET" | "ECONNREFUSED" | "ETIMEDOUT")
        {
            return true;
        }
    }
    false
}

pub(crate) fn is_repo_link(token: &str) -> bool {
    ["/pull/", "/issues/", "/blob/"].iter().any(|part| token.contains(part))
}

fn strip_edge_punctuation(text: &str) -> String {
    let stripped = text.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '!' | '?' | '.' | ',' | ';' | ':' | '"' | '\'')
    });
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_code_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    CODE_FILE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

fn is_doc_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    DOC_FILE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

fn contains_any_phrase(haystack_lower: &str, phrases: &[&str]) -> bool {
    phrases
        .iter()
        .any(|phrase| phrase_matches_boundary(haystack_lower, phrase))
}

fn phrase_matches_boundary(haystack_lower: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let needle_len = needle.len();
    let mut start = 0usize;
    while let Some(rel) = haystack_lower[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle_len;
        let before_ok = idx == 0 || !is_word_byte(bytes[idx - 1]);
        let after_ok = end == bytes.len() || !is_word_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod override_tests {
    use super::*;

    fn policy(forced_engine: Option<RagEngineKind>) -> RagPolicyConfig {
        let mut config = RagPolicyConfig {
            rag_auto_inject: true,
            ..Default::default()
        };
        config.project_overrides.insert(
            "demo".into(),
            ProjectRagOverride {
                forced_engine,
                max_tokens: Some(800),
                ..Default::default()
            },
        );
        config
    }

    #[test]
    fn thin_device_enforces_federation_or_metadata_and_respects_off() {
        let input = RagRouteInput {
            project: Some("demo"),
            device_tier_override: Some(DeviceTier::ThinWearable),
            ..RagRouteInput::for_prompt("Explain the architecture of the daemon router")
        };
        let mut config = policy(Some(RagEngineKind::SymbolAst));
        let local = DynamicRagRouter::new(config.clone()).route(&input);
        assert_eq!(local.engine, RagEngineKind::SymbolAst);
        assert!(local.metadata_only);
        config.federated_peer_available = true;
        let router = DynamicRagRouter::new(config);
        let peer = router.route_with_selection(&input, Some(RagEngineKind::Hybrid));
        assert_eq!(peer.engine, RagEngineKind::Federated);
        assert!(!peer.metadata_only);
        assert_eq!(peer.token_budget, THIN_WEARABLE_TOKEN_BUDGET);
        assert_eq!(
            router
                .route_with_selection(&input, Some(RagEngineKind::None))
                .engine,
            RagEngineKind::None
        );
        let mut off = policy(Some(RagEngineKind::None));
        off.federated_peer_available = true;
        assert_eq!(
            DynamicRagRouter::new(off).route(&input).engine,
            RagEngineKind::None
        );
    }

    #[test]
    fn budget_only_override_preserves_intent() {
        let router = DynamicRagRouter::new(policy(None));
        for (prompt, engine) in [
            (
                "Explain the architecture of the daemon router",
                RagEngineKind::Hybrid,
            ),
            (
                "What did we decide in the earlier thread about UI layout spec?",
                RagEngineKind::DocThread,
            ),
        ] {
            let decision = router.route(&RagRouteInput {
                project: Some("demo"),
                ..RagRouteInput::for_prompt(prompt)
            });
            assert_eq!(decision.engine, engine);
            assert_eq!(decision.token_budget, 800);
        }
    }

    #[test]
    fn persisted_external_backend_cannot_replace_project_or_wearable_retrieval() {
        use crate::dynamic_rag::{
            DynamicRagStage, RagPolicyStore, RagRetrievalOutcome, RagRetriever,
        };
        use crate::modular_choices::{ModularChoicesStore, RagEngineUpdate};
        use std::{
            sync::{Arc, Mutex},
            time::Duration,
        };

        #[derive(Default)]
        struct Recorder(Mutex<Vec<(RagEngineKind, bool)>>);
        impl RagRetriever for Recorder {
            fn retrieve(
                &self,
                engine: RagEngineKind,
                _: &str,
                _: Option<&str>,
                _: usize,
                metadata_only: bool,
                _: Duration,
            ) -> RagRetrievalOutcome {
                self.0.lock().unwrap().push((engine, metadata_only));
                RagRetrievalOutcome::Hits(vec![])
            }
        }

        let dir = crate::storage::tests::TempDir::new("rag-project-route");
        let store = RagPolicyStore::new(dir.path());
        let mut config = policy(Some(RagEngineKind::Hybrid));
        let policy_path = store.policy_path();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        ModularChoicesStore::new(dir.path())
            .set_rag_engine(
                &RagEngineUpdate {
                    engine: "external_http".into(),
                    external_url: Some(format!("http://{}/query", listener.local_addr().unwrap())),
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        let recorder = Arc::new(Recorder::default());
        let stage = DynamicRagStage::with_policy_store(store, Some(recorder.clone()));
        for (project, tier, peer) in [
            (Some("demo"), DeviceTier::Desktop, true),
            (None, DeviceTier::ThinWearable, true),
            (None, DeviceTier::ThinWearable, false),
        ] {
            config.federated_peer_available = peer;
            std::fs::write(&policy_path, serde_json::to_vec(&config).unwrap()).unwrap();
            let input = RagRouteInput {
                project,
                device_tier_override: Some(tier),
                ..RagRouteInput::for_prompt("Explain the architecture of the daemon router")
            };
            let _ = stage.execute(&input, input.prompt);
        }
        assert_eq!(
            *recorder.0.lock().unwrap(),
            [
                (RagEngineKind::Hybrid, false),
                (RagEngineKind::Federated, false),
                (RagEngineKind::Hybrid, true),
            ]
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
