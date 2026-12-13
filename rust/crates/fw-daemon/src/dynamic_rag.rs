//! Dynamic RAG Router and KV-cache-safe pre-execution RAG stage for `fw-daemon`.
//!
//! Selects the retrieval engine and token/byte budget dynamically based on:
//! - Task intent & `AutoPolicy` classification (code/refactor -> `SymbolAst`,
//!   specs/UI/prior decisions -> `DocThread`, conceptual/fuzzy -> `Hybrid`,
//!   trivial chat or inline file already provided -> `None`).
//! - User UI mode (`Default`/`Vibe` auto-selected; `Engineer`/`Complex` directly
//!   editable & custom-creatable) and device tier (`Desktop` vs `ThinWearable`).
//! - Optional per-project overrides persisted atomically at `<state_dir>/rag-policy.json`
//!   with fail-closed validation.
//!
//! KV-Cache Safety invariant: retrieved context is NEVER mutated into or prepended
//! before the static system prompt prefix. It is attached strictly at the user-turn
//! tail boundary, capped at [`MAX_RAG_INJECT_BYTES`] (`6144` bytes) and bounded by
//! [`RAG_STAGE_TIMEOUT_MS`] (`1500` ms), failing open cleanly when no index is
//! available.
#![forbid(unsafe_code)]

use crate::{
    auto_policy::{
        CATEGORY_CODING_REFACTORING, CATEGORY_GENERAL_CHAT, CATEGORY_HIGH_RISK_SENSITIVE,
        CATEGORY_RESEARCH_ANALYSIS, CATEGORY_REVIEW_QA, CATEGORY_TESTING_VERIFICATION,
        CATEGORY_WRITING_COMMS,
    },
    feature_requests::validate_project_id,
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    live_routes::RagBackend,
    personal_rag,
    modular_choices::validate_external_rag_url,
    native_harness::{ChatMessage, ChatRole},
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
    thread_rag::{
        MIN_SUBSTANTIVE_TERM_CHARS, ThreadRagQuery, extract_substantive_terms, is_rag_stopword,
        search_records,
    },
    threads::ThreadStore,
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    redact::scrub_for_export,
    secrets,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

/// Canonical v1 route path for reading and updating the Dynamic RAG policy.
pub const DYNAMIC_RAG_POLICY_PATH: &str = "/v1/rag/policy";
/// Legacy web-UI alias for [`DYNAMIC_RAG_POLICY_PATH`].
pub const LEGACY_DYNAMIC_RAG_POLICY_PATH: &str = "/api/rag/policy";
/// Persisted filename inside `<state_dir>` for Dynamic RAG policy.
pub const DYNAMIC_RAG_POLICY_FILE_NAME: &str = "rag-policy.json";
/// On-disk schema version for `rag-policy.json`.
pub const DYNAMIC_RAG_POLICY_SCHEMA_VERSION: u8 = 1;

/// Upper bound on `PUT /v1/rag/policy` request bodies (32 KiB).
pub const MAX_RAG_POLICY_BODY_BYTES: usize = 32 * 1024;
/// Upper bound on persisted `rag-policy.json` file size (256 KiB).
pub const MAX_RAG_POLICY_FILE_BYTES: usize = 256 * 1024;

/// Hard upper bound on retrieved RAG bytes attached to the user-turn tail (6 KiB).
pub const MAX_RAG_INJECT_BYTES: usize = 6_144;
/// Minimum configurable byte budget for RAG injection.
pub const MIN_RAG_INJECT_BYTES: usize = 256;
/// Hard upper bound on pre-execution RAG stage wall-clock timeout (1500 ms).
pub const RAG_STAGE_TIMEOUT_MS: u64 = 1_500;
/// Minimum configurable RAG stage timeout (50 ms).
pub const MIN_RAG_STAGE_TIMEOUT_MS: u64 = 50;
/// Hard wall-clock budget (ms) for the whole vector stage: query embedding, shard scan and
/// preview lookup. A slow or offline embedder is abandoned after this and lexical results stand.
pub const VECTOR_STAGE_TIMEOUT_MS: u64 = 250;

/// Default token budget for desktop / power-user prompts.
pub const DESKTOP_TOKEN_BUDGET: u32 = 1_500;
/// Default token budget for Vibe mode prompts.
pub const VIBE_TOKEN_BUDGET: u32 = 1_024;
/// Default byte budget for Vibe mode prompts.
pub const VIBE_MAX_INJECT_BYTES: usize = 4_096;
/// Tight token budget cap for thin / wearable / low-RAM devices.
pub const THIN_WEARABLE_TOKEN_BUDGET: u32 = 512;
/// Minimum configurable token budget.
pub const MIN_TOKEN_BUDGET: u32 = 64;
/// Maximum configurable token budget.
pub const MAX_TOKEN_BUDGET: u32 = 4_096;
/// Conservative UTF-8 byte-to-token multiplier used to derive byte caps from token budgets.
pub const BYTES_PER_TOKEN_EST: usize = 4;

/// Maximum per-project override entries allowed in [`RagPolicyConfig`].
pub const MAX_PROJECT_OVERRIDES: usize = 64;
/// Maximum custom RAG source definitions allowed in [`RagPolicyConfig`].
pub const MAX_CUSTOM_SOURCES: usize = 32;
/// Maximum byte length of a custom source or collection identifier.
pub const MAX_SOURCE_ID_LEN: usize = 64;
/// Maximum byte length of a custom source display label.
pub const MAX_SOURCE_LABEL_LEN: usize = 128;

/// Default maximum retrieved hits merged in a Desktop pre-execution RAG stage.
pub const MAX_RAG_HITS_PER_STAGE: usize = 8;
/// Maximum retrieved hits for Thin/Wearable metadata-only mode.
pub const THIN_DEVICE_MAX_HITS: usize = 3;
/// Maximum extracted search terms forwarded to a local index probe.
pub const MAX_QUERY_TERMS: usize = 12;
/// Minimum term length (in bytes) when extracting probe terms from a prompt.
pub const MIN_TERM_LEN: usize = 2;
/// Maximum snippet bytes retained per individual retrieved hit before total cap truncation.
pub const MAX_SNIPPET_BYTES_PER_HIT: usize = 1_024;
/// Maximum delegate records loaded when searching local thread conversation RAG.
pub const MAX_THREAD_RAG_DELEGATES: usize = 200;
/// Maximum provenance source labels recorded in a single [`RagTraceRecord`].
pub const MAX_TRACE_SOURCES: usize = 8;

/// Word-count ceiling for classifying short general chat prompts as trivial.
pub const TRIVIAL_PROMPT_MAX_WORDS: usize = 4;
/// Character-count ceiling for classifying short general chat prompts as trivial.
pub const TRIVIAL_PROMPT_MAX_CHARS: usize = 32;
/// Word-count ceiling for classifying meta-conversation instructions as self-contained.
pub const META_CHAT_MAX_WORDS: usize = 16;
/// Word-count ceiling for skipping RAG when inline file context is already provided.
pub const INLINE_CONTEXT_SKIP_MAX_WORDS: usize = 24;

/// Opening delimiter for KV-cache-safe RAG context appended at the user-turn tail.
pub const RAG_TAIL_MARKER_BEGIN: &str = "\n\n[Fleet Watch Retrieved Context — User-Turn Tail]\n";
/// Closing delimiter for KV-cache-safe RAG context appended at the user-turn tail.
pub const RAG_TAIL_MARKER_END: &str = "[/Fleet Watch Retrieved Context]";
/// Trace event `kind` emitted for pre-execution RAG stages.
pub const RAG_TRACE_EVENT_KIND: &str = "rag";

const HTTP_OK: u16 = 200;
const HTTP_BAD_REQUEST: u16 = 400;
const HTTP_METHOD_NOT_ALLOWED: u16 = 405;
const HTTP_PAYLOAD_TOO_LARGE: u16 = 413;
const HTTP_SERVICE_UNAVAILABLE: u16 = 503;
const RAG_STAGE_WORKER_THREAD_NAME: &str = "fw-rag-stage";
const ZERO_SCORE: f64 = 0.0;
const SCORE_FALLBACK_PROBE: f64 = 1.0;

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

const CONCEPTUAL_KEYWORDS: &[&str] = &[
    "how does",
    "explain",
    "architecture",
    "compare",
    "investigate",
    "research",
    "overview",
    "concept",
    "why does",
    "where is",
    "across the repo",
    "summarize",
    "tradeoff",
    "tradeoffs",
    "brainstorm",
];

const CROSS_REPO_SEARCH_CUES: &[&str] = &[
    "across",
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

const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "about", "what", "when", "where",
    "which", "have", "does", "should", "could", "would", "please", "help", "can", "you", "are",
    "was", "were", "will", "just", "only", "also", "then", "than", "your", "our", "their",
];

fn default_true() -> bool {
    true
}

fn default_max_inject_bytes() -> usize {
    MAX_RAG_INJECT_BYTES
}

fn default_stage_timeout_ms() -> u64 {
    RAG_STAGE_TIMEOUT_MS
}

/// Retrieval engine selected by [`DynamicRagRouter`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RagEngineKind {
    /// Symbol / AST + Callers RAG (`symbols.sqlite3`).
    SymbolAst,
    /// Documentation + Thread Conversation RAG (`docs.sqlite3` + `thread_rag`).
    DocThread,
    /// Hybrid FTS5 + Embeddings / Thread RRF retrieval.
    #[default]
    Hybrid,
    /// Federated Tailscale Peer RAG (preferred for thin/wearable devices when peer available).
    Federated,
    /// Local Markdown outline, explicitly bound to a collection.
    TreeIndex,
    /// Skip retrieval completely (zero extra tokens/latency).
    None,
}

impl RagEngineKind {
    /// All supported engine kinds in canonical order.
    pub const ALL: [Self; 6] = [
        Self::SymbolAst,
        Self::DocThread,
        Self::Hybrid,
        Self::Federated,
        Self::TreeIndex,
        Self::None,
    ];

    /// Canonical lowercase snake_case wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SymbolAst => "symbol_ast",
            Self::DocThread => "doc_thread",
            Self::Hybrid => "hybrid",
            Self::Federated => "federated",
            Self::TreeIndex => "tree_index",
            Self::None => "none",
        }
    }

    /// Parse a canonical lowercase snake_case wire string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "symbol_ast" => Some(Self::SymbolAst),
            "doc_thread" => Some(Self::DocThread),
            "hybrid" => Some(Self::Hybrid),
            "federated" => Some(Self::Federated),
            "tree_index" => Some(Self::TreeIndex),
            "none" | "off" => Some(Self::None),
            _ => None,
        }
    }

    /// Returns `true` when this engine performs retrieval.
    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Device hardware profile governing local vs federated RAG and token budgets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceTier {
    /// Desktop / power user: full local hybrid up to [`DESKTOP_TOKEN_BUDGET`].
    #[default]
    Desktop,
    /// Thin client / wearable / low-RAM device: federated peer or tight metadata-only (`<= 512` tokens).
    ThinWearable,
}

impl DeviceTier {
    /// Canonical lowercase snake_case representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::ThinWearable => "thin_wearable",
        }
    }

    /// Parse accepted device tier identifiers (`desktop`, `thin_wearable`, `thin`, `wearable`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "desktop" | "power" | "workstation" => Some(Self::Desktop),
            "thin_wearable" | "thin" | "wearable" | "low_ram" => Some(Self::ThinWearable),
            _ => None,
        }
    }

    /// Default token budget for this device tier.
    #[must_use]
    pub const fn default_token_budget(self) -> u32 {
        match self {
            Self::Desktop => DESKTOP_TOKEN_BUDGET,
            Self::ThinWearable => THIN_WEARABLE_TOKEN_BUDGET,
        }
    }

    /// Default maximum retrieved hits for this device tier.
    #[must_use]
    pub const fn default_max_hits(self) -> usize {
        match self {
            Self::Desktop => MAX_RAG_HITS_PER_STAGE,
            Self::ThinWearable => THIN_DEVICE_MAX_HITS,
        }
    }
}

/// UI complexity mode controlling auto-selection vs editable/custom-creatable RAG sources.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RagUiMode {
    #[default]
    Default,
    Vibe,
    Engineer,
    Complex,
}

impl RagUiMode {
    /// Canonical lowercase wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Vibe => "vibe",
            Self::Engineer => "engineer",
            Self::Complex => "complex",
        }
    }

    /// Parse a UI mode string (`default`, `vibe`, `engineer`, `complex`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" => Some(Self::Default),
            "vibe" => Some(Self::Vibe),
            "engineer" => Some(Self::Engineer),
            "complex" => Some(Self::Complex),
            _ => None,
        }
    }

    /// Built-in default RAG profile for this mode.
    #[must_use]
    pub const fn default_profile(self) -> ModeRagDefaults {
        match self {
            Self::Default => ModeRagDefaults {
                auto_select: true,
                allow_custom_sources: false,
                default_engine: RagEngineKind::Hybrid,
                max_tokens: DESKTOP_TOKEN_BUDGET,
                max_inject_bytes: MAX_RAG_INJECT_BYTES,
            },
            Self::Vibe => ModeRagDefaults {
                auto_select: true,
                allow_custom_sources: false,
                default_engine: RagEngineKind::DocThread,
                max_tokens: VIBE_TOKEN_BUDGET,
                max_inject_bytes: VIBE_MAX_INJECT_BYTES,
            },
            Self::Engineer => ModeRagDefaults {
                auto_select: true,
                allow_custom_sources: true,
                default_engine: RagEngineKind::SymbolAst,
                max_tokens: DESKTOP_TOKEN_BUDGET,
                max_inject_bytes: MAX_RAG_INJECT_BYTES,
            },
            Self::Complex => ModeRagDefaults {
                auto_select: true,
                allow_custom_sources: true,
                default_engine: RagEngineKind::Hybrid,
                max_tokens: DESKTOP_TOKEN_BUDGET,
                max_inject_bytes: MAX_RAG_INJECT_BYTES,
            },
        }
    }
}

/// Per-mode Dynamic RAG routing defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeRagDefaults {
    pub auto_select: bool,
    pub allow_custom_sources: bool,
    pub default_engine: RagEngineKind,
    pub max_tokens: u32,
    pub max_inject_bytes: usize,
}

impl ModeRagDefaults {
    fn validate(&self) -> Result<(), RagPolicyError> {
        if !(MIN_TOKEN_BUDGET..=MAX_TOKEN_BUDGET).contains(&self.max_tokens) {
            return Err(RagPolicyError::InvalidInput("invalid_mode_max_tokens"));
        }
        if !(MIN_RAG_INJECT_BYTES..=MAX_RAG_INJECT_BYTES).contains(&self.max_inject_bytes) {
            return Err(RagPolicyError::InvalidInput("invalid_mode_max_inject_bytes"));
        }
        Ok(())
    }
}

/// User-defined custom RAG source / collection (used in `Engineer` and `Complex` modes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomRagSource {
    pub id: String,
    pub label: String,
    pub engine: RagEngineKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
}

impl CustomRagSource {
    fn validate(&self) -> Result<(), RagPolicyError> {
        if !validate_slug_id(&self.id) {
            return Err(RagPolicyError::InvalidInput("invalid_source_id"));
        }
        if !validate_label(&self.label) {
            return Err(RagPolicyError::InvalidInput("invalid_source_label"));
        }
        if !self.engine.is_active() {
            return Err(RagPolicyError::InvalidInput("invalid_source_engine"));
        }
        if let Some(ref collection) = self.collection
            && !validate_slug_id(collection)
        {
            return Err(RagPolicyError::InvalidInput("invalid_source_collection"));
        }
        if let Some(ref url) = self.endpoint_url
            && !validate_external_rag_url(url)
        {
            return Err(RagPolicyError::InvalidInput("invalid_source_endpoint_url"));
        }
        Ok(())
    }
}

/// Optional per-project Dynamic RAG override.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectRagOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_engine: Option<RagEngineKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inject_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_tier: Option<DeviceTier>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_source_ids: Vec<String>,
}

impl ProjectRagOverride {
    fn validate(&self, known_sources: &BTreeSet<&str>) -> Result<(), RagPolicyError> {
        if let Some(tokens) = self.max_tokens
            && !(MIN_TOKEN_BUDGET..=MAX_TOKEN_BUDGET).contains(&tokens)
        {
            return Err(RagPolicyError::InvalidInput("invalid_project_max_tokens"));
        }
        if let Some(bytes) = self.max_inject_bytes
            && !(MIN_RAG_INJECT_BYTES..=MAX_RAG_INJECT_BYTES).contains(&bytes)
        {
            return Err(RagPolicyError::InvalidInput(
                "invalid_project_max_inject_bytes",
            ));
        }
        if self.custom_source_ids.len() > MAX_CUSTOM_SOURCES {
            return Err(RagPolicyError::InvalidInput("too_many_project_sources"));
        }
        let mut seen = BTreeSet::new();
        for sid in &self.custom_source_ids {
            if !validate_slug_id(sid) {
                return Err(RagPolicyError::InvalidInput("invalid_project_source_id"));
            }
            if !seen.insert(sid.as_str()) {
                return Err(RagPolicyError::InvalidInput("duplicate_project_source_id"));
            }
            if !known_sources.contains(sid.as_str()) {
                return Err(RagPolicyError::InvalidInput("unknown_project_source_id"));
            }
        }
        Ok(())
    }
}

/// Default per-mode Dynamic RAG configuration map.
#[must_use]
pub fn default_mode_defaults() -> BTreeMap<String, ModeRagDefaults> {
    let mut map = BTreeMap::new();
    for mode in [
        RagUiMode::Default,
        RagUiMode::Vibe,
        RagUiMode::Engineer,
        RagUiMode::Complex,
    ] {
        map.insert(mode.as_str().to_owned(), mode.default_profile());
    }
    map
}

/// Editable, custom-creatable JSON policy controlling [`DynamicRagRouter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagPolicyConfig {
    pub schema_version: u8,
    #[serde(default = "default_true")]
    pub rag_auto_inject: bool,
    #[serde(default)]
    pub device_tier: DeviceTier,
    #[serde(default = "default_max_inject_bytes")]
    pub max_inject_bytes: usize,
    #[serde(default = "default_stage_timeout_ms")]
    pub stage_timeout_ms: u64,
    #[serde(default)]
    pub federated_peer_available: bool,
    #[serde(default = "default_mode_defaults")]
    pub mode_defaults: BTreeMap<String, ModeRagDefaults>,
    #[serde(default)]
    pub project_overrides: BTreeMap<String, ProjectRagOverride>,
    #[serde(default)]
    pub custom_sources: Vec<CustomRagSource>,
    #[serde(default)]
    pub pc_indexing_enabled: bool,
    #[serde(default = "personal_rag::default_roots")]
    pub pc_roots: Vec<String>,
    #[serde(default)]
    pub excluded_paths: Vec<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for RagPolicyConfig {
    fn default() -> Self {
        Self {
            schema_version: DYNAMIC_RAG_POLICY_SCHEMA_VERSION,
            rag_auto_inject: true,
            device_tier: DeviceTier::Desktop,
            max_inject_bytes: MAX_RAG_INJECT_BYTES,
            stage_timeout_ms: RAG_STAGE_TIMEOUT_MS,
            federated_peer_available: false,
            mode_defaults: default_mode_defaults(),
            project_overrides: BTreeMap::new(),
            custom_sources: Vec::new(),
            pc_indexing_enabled: false,
            pc_roots: personal_rag::default_roots(),
            excluded_paths: Vec::new(),
            updated_at_ms: 0,
        }
    }
}

impl RagPolicyConfig {
    /// Fail-closed validation of all policy invariants and hard caps.
    pub fn validate(&self) -> Result<(), RagPolicyError> {
        if self.schema_version != DYNAMIC_RAG_POLICY_SCHEMA_VERSION {
            return Err(RagPolicyError::InvalidInput("invalid_schema_version"));
        }
        if !(MIN_RAG_INJECT_BYTES..=MAX_RAG_INJECT_BYTES).contains(&self.max_inject_bytes) {
            return Err(RagPolicyError::InvalidInput("invalid_max_inject_bytes"));
        }
        if !(MIN_RAG_STAGE_TIMEOUT_MS..=RAG_STAGE_TIMEOUT_MS).contains(&self.stage_timeout_ms) {
            return Err(RagPolicyError::InvalidInput("invalid_stage_timeout_ms"));
        }
        for (mode_key, defaults) in &self.mode_defaults {
            if RagUiMode::parse(mode_key).is_none_or(|m| m.as_str() != mode_key) {
                return Err(RagPolicyError::InvalidInput("invalid_mode_key"));
            }
            defaults.validate()?;
        }
        if self.custom_sources.len() > MAX_CUSTOM_SOURCES {
            return Err(RagPolicyError::InvalidInput("too_many_custom_sources"));
        }
        personal_rag::validate_paths(&self.pc_roots, &self.excluded_paths)?;
        let mut source_ids = BTreeSet::new();
        for src in &self.custom_sources {
            src.validate()?;
            if !source_ids.insert(src.id.as_str()) {
                return Err(RagPolicyError::InvalidInput("duplicate_source_id"));
            }
        }
        if self.project_overrides.len() > MAX_PROJECT_OVERRIDES {
            return Err(RagPolicyError::InvalidInput("too_many_project_overrides"));
        }
        for (project_id, override_cfg) in &self.project_overrides {
            if !validate_rag_project_id(project_id) {
                return Err(RagPolicyError::InvalidInput("invalid_project_id"));
            }
            override_cfg.validate(&source_ids)?;
        }
        Ok(())
    }

    /// Strict JSON deserialization with fail-closed validation.
    pub fn from_json_bytes(raw: &[u8]) -> Result<Self, RagPolicyError> {
        if raw.len() > MAX_RAG_POLICY_FILE_BYTES {
            return Err(RagPolicyError::InvalidInput("policy_too_large"));
        }
        let limits = Limits {
            max_bytes: MAX_RAG_POLICY_FILE_BYTES,
            ..Limits::default()
        };
        let value =
            parse_strict(raw, limits).map_err(|_| RagPolicyError::InvalidInput("invalid_json"))?;
        let cfg: Self = serde_json::from_value(value)
            .map_err(|_| RagPolicyError::InvalidInput("invalid_policy_schema"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Resolve mode defaults for `mode`, falling back to built-in defaults if omitted.
    #[must_use]
    pub fn defaults_for_mode(&self, mode: RagUiMode) -> ModeRagDefaults {
        self.mode_defaults
            .get(mode.as_str())
            .copied()
            .unwrap_or_else(|| mode.default_profile())
    }
}

/// Request payload for `PUT /v1/rag/policy`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagPolicyUpdate {
    #[serde(default)]
    pub schema_version: Option<u8>,
    #[serde(default = "default_true")]
    pub rag_auto_inject: bool,
    #[serde(default)]
    pub device_tier: DeviceTier,
    #[serde(default = "default_max_inject_bytes")]
    pub max_inject_bytes: usize,
    #[serde(default = "default_stage_timeout_ms")]
    pub stage_timeout_ms: u64,
    #[serde(default)]
    pub federated_peer_available: bool,
    #[serde(default = "default_mode_defaults")]
    pub mode_defaults: BTreeMap<String, ModeRagDefaults>,
    #[serde(default)]
    pub project_overrides: BTreeMap<String, ProjectRagOverride>,
    #[serde(default)]
    pub custom_sources: Vec<CustomRagSource>,
    #[serde(default)]
    pub pc_indexing_enabled: Option<bool>,
    #[serde(default)]
    pub pc_roots: Option<Vec<String>>,
    #[serde(default)]
    pub excluded_paths: Option<Vec<String>>,
    #[serde(default)]
    pub updated_at_ms: Option<i64>,
}

/// Fail-closed errors from [`RagPolicyConfig`] validation or [`RagPolicyStore`] persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RagPolicyError {
    StoreUnavailable,
    InvalidInput(&'static str),
}

impl fmt::Display for RagPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StoreUnavailable => f.write_str("rag policy store unavailable"),
            Self::InvalidInput(code) => write!(f, "invalid rag policy input: {code}"),
        }
    }
}

impl std::error::Error for RagPolicyError {}

/// Atomic, fail-closed persistent store for `<state_dir>/rag-policy.json`.
#[derive(Debug, Clone)]
pub struct RagPolicyStore {
    state_dir: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl RagPolicyStore {
    /// Construct a store rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    /// Return the configured state directory.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Return the resolved `<state_dir>/rag-policy.json` path.
    #[must_use]
    pub fn policy_path(&self) -> PathBuf {
        self.state_dir.join(DYNAMIC_RAG_POLICY_FILE_NAME)
    }

    fn load_unlocked(&self) -> Result<RagPolicyConfig, RagPolicyError> {
        verify_dir_no_reparse(&self.state_dir).map_err(|_| RagPolicyError::StoreUnavailable)?;
        let path = self.policy_path();
        if !regular_exists_no_follow(&path).map_err(|_| RagPolicyError::StoreUnavailable)? {
            return Ok(RagPolicyConfig::default());
        }
        let bytes = read(&path, MAX_RAG_POLICY_FILE_BYTES)
            .map_err(|_| RagPolicyError::StoreUnavailable)?;
        RagPolicyConfig::from_json_bytes(&bytes).map_err(|_| RagPolicyError::StoreUnavailable)
    }

    /// Load persisted Dynamic RAG policy, or defaults when absent.
    /// Fails closed on corrupt JSON, schema errors, or symlink/reparse redirection.
    pub fn load(&self) -> Result<RagPolicyConfig, RagPolicyError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_unlocked()
    }

    /// Validate and atomically persist an updated Dynamic RAG policy.
    /// Never overwrites a corrupt or redirected existing store.
    pub fn replace(
        &self,
        update: RagPolicyUpdate,
        now_ms: i64,
    ) -> Result<RagPolicyConfig, RagPolicyError> {
        if let Some(ver) = update.schema_version
            && ver != DYNAMIC_RAG_POLICY_SCHEMA_VERSION
        {
            return Err(RagPolicyError::InvalidInput("invalid_schema_version"));
        }
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = self.load_unlocked()?;
        let next = RagPolicyConfig {
            schema_version: DYNAMIC_RAG_POLICY_SCHEMA_VERSION,
            rag_auto_inject: update.rag_auto_inject,
            device_tier: update.device_tier,
            max_inject_bytes: update.max_inject_bytes,
            stage_timeout_ms: update.stage_timeout_ms,
            federated_peer_available: update.federated_peer_available,
            mode_defaults: update.mode_defaults,
            project_overrides: update.project_overrides,
            custom_sources: update.custom_sources,
            pc_indexing_enabled: update
                .pc_indexing_enabled
                .unwrap_or(previous.pc_indexing_enabled),
            pc_roots: update.pc_roots.unwrap_or(previous.pc_roots),
            excluded_paths: update.excluded_paths.unwrap_or(previous.excluded_paths),
            updated_at_ms: update.updated_at_ms.unwrap_or(now_ms),
        };
        self.save_unlocked(next)
    }

    pub(crate) fn replace_sources(
        &self,
        pc_roots: Vec<String>,
        excluded_paths: Vec<String>,
        now_ms: i64,
    ) -> Result<RagPolicyConfig, RagPolicyError> {
        let _guard = self.lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = self.load_unlocked()?;
        personal_rag::validate_source_update(&pc_roots, &excluded_paths)?;
        next.pc_roots = pc_roots;
        next.excluded_paths = excluded_paths;
        next.updated_at_ms = now_ms;
        self.save_unlocked(next)
    }

    fn save_unlocked(&self, next: RagPolicyConfig) -> Result<RagPolicyConfig, RagPolicyError> {
        next.validate()?;
        ensure_dir_no_reparse(&self.state_dir).map_err(|_| RagPolicyError::StoreUnavailable)?;
        let path = self.policy_path();
        let _ = regular_exists_no_follow(&path).map_err(|_| RagPolicyError::StoreUnavailable)?;
        let bytes =
            serde_json::to_vec_pretty(&next).map_err(|_| RagPolicyError::StoreUnavailable)?;
        if bytes.len() > MAX_RAG_POLICY_FILE_BYTES {
            return Err(RagPolicyError::InvalidInput("policy_too_large"));
        }
        atomic(&path, &bytes, None).map_err(|_| RagPolicyError::StoreUnavailable)?;
        Ok(next)
    }
}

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
        let mode = input
            .mode
            .and_then(RagUiMode::parse)
            .unwrap_or(RagUiMode::Default);
        let mode_defaults = self.config.defaults_for_mode(mode);
        let project_override = input
            .project
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|pid| self.config.project_overrides.get(pid));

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

        let mut token_budget = project_override
            .and_then(|o| o.max_tokens)
            .unwrap_or(mode_defaults.max_tokens);
        if device_tier == DeviceTier::ThinWearable {
            token_budget = token_budget.min(THIN_WEARABLE_TOKEN_BUDGET);
        }
        let token_byte_cap = (token_budget as usize).saturating_mul(BYTES_PER_TOKEN_EST);
        let configured_byte_cap = project_override
            .and_then(|o| o.max_inject_bytes)
            .unwrap_or_else(|| mode_defaults.max_inject_bytes.min(self.config.max_inject_bytes));
        let max_inject_bytes = configured_byte_cap
            .min(token_byte_cap)
            .min(MAX_RAG_INJECT_BYTES);
        let max_hits = device_tier.default_max_hits();
        let metadata_only =
            device_tier == DeviceTier::ThinWearable && !self.config.federated_peer_available;

        let custom_source_ids = self.resolve_custom_sources(mode_defaults, project_override);

        if !effective_enabled {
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

        // Self-contained, trivial, and meta-conversation prompts skip retrieval even when
        // a project is attached, unless explicit code/doc/repo/domain or topical recall cues exist.
        let trimmed = input.prompt.trim();
        let prompt_lower = trimmed.to_ascii_lowercase();
        let substantive_terms = extract_substantive_terms(trimmed);
        let has_substantive_topic = !substantive_terms.is_empty();
        let has_recall_cue = contains_any_phrase(&prompt_lower, RECALL_SEARCH_CUES);
        let has_recall_with_topic = has_recall_cue && has_substantive_topic;
        let has_code_or_doc_cue = !input.touched_paths.is_empty()
            || contains_any_phrase(&prompt_lower, CODE_KEYWORDS)
            || contains_any_phrase(&prompt_lower, DOC_THREAD_KEYWORDS)
            || contains_any_phrase(&prompt_lower, CROSS_REPO_SEARCH_CUES)
            || has_domain_identifier_cue(trimmed);
        let is_chat_or_writing_category = matches!(
            input.category,
            None | Some(CATEGORY_GENERAL_CHAT | CATEGORY_WRITING_COMMS)
        );
        let no_domain_cue =
            is_chat_or_writing_category && !has_code_or_doc_cue && !has_recall_with_topic;
        let casual_chat = matches!(input.category, None | Some(CATEGORY_GENERAL_CHAT))
            && input.project.is_none()
            && !has_code_or_doc_cue
            && !has_recall_with_topic
            && !contains_any_phrase(&prompt_lower, CONCEPTUAL_KEYWORDS);
        let skip_reason = if no_domain_cue && is_trivial_greeting(&prompt_lower) {
            Some("trivial_prompt")
        } else if input.has_inline_file_context && should_skip_for_inline_file(&prompt_lower) {
            Some("exact_file_provided")
        } else if no_domain_cue && is_meta_conversation_prompt(&prompt_lower) {
            Some("meta_conversation_prompt")
        } else if no_domain_cue && !has_substantive_topic {
            if is_trivial_prompt(&prompt_lower) {
                Some("trivial_prompt")
            } else {
                Some("meta_conversation_prompt")
            }
        } else if casual_chat && is_trivial_prompt(&prompt_lower) {
            Some("trivial_prompt")
        } else if casual_chat {
            Some("casual_chat_no_repo_cue")
        } else {
            None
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

        // Per-project explicit engine override takes precedence over auto heuristics.
        if let Some(forced) = project_override.and_then(|o| o.forced_engine) {
            let active = forced.is_active();
            return RagRouteDecision {
                engine: forced,
                token_budget: if active { token_budget } else { 0 },
                max_inject_bytes: if active { max_inject_bytes } else { 0 },
                max_hits: if active { max_hits } else { 0 },
                timeout_ms,
                metadata_only,
                device_tier,
                mode,
                reason: "project_override".to_owned(),
                custom_source_ids: if active {
                    custom_source_ids
                } else {
                    Vec::new()
                },
            };
        }

        // Thin / wearable / low-RAM device prefers Federated Tailscale Peer RAG when available.
        if device_tier == DeviceTier::ThinWearable && self.config.federated_peer_available {
            return RagRouteDecision {
                engine: RagEngineKind::Federated,
                token_budget,
                max_inject_bytes,
                max_hits,
                timeout_ms,
                metadata_only: false,
                device_tier,
                mode,
                reason: "thin_device_federated".to_owned(),
                custom_source_ids,
            };
        }

        // Task-aware engine selection when auto_select is enabled; otherwise mode default.
        let (engine, reason) = if mode_defaults.auto_select {
            select_engine_for_task(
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
    prompt_lower: &str,
    category: Option<&str>,
    touched_paths: &[String],
    mode_default: RagEngineKind,
) -> (RagEngineKind, &'static str) {
    let has_code_path = touched_paths.iter().any(|p| is_code_path(p));
    let has_doc_path = !touched_paths.is_empty() && touched_paths.iter().all(|p| is_doc_path(p));

    if has_doc_path && !contains_any_phrase(prompt_lower, CODE_KEYWORDS) {
        return (RagEngineKind::DocThread, "task_spec_doc_thread");
    }

    if has_code_path
        || matches!(
            category,
            Some(
                CATEGORY_CODING_REFACTORING
                    | CATEGORY_REVIEW_QA
                    | CATEGORY_TESTING_VERIFICATION
                    | CATEGORY_HIGH_RISK_SENSITIVE
            )
        )
        || contains_any_phrase(prompt_lower, CODE_KEYWORDS)
    {
        return (RagEngineKind::SymbolAst, "task_code_symbol_ast");
    }

    if matches!(category, Some(CATEGORY_WRITING_COMMS))
        || contains_any_phrase(prompt_lower, DOC_THREAD_KEYWORDS)
    {
        return (RagEngineKind::DocThread, "task_spec_doc_thread");
    }

    if matches!(category, Some(CATEGORY_RESEARCH_ANALYSIS))
        || contains_any_phrase(prompt_lower, CONCEPTUAL_KEYWORDS)
    {
        return (RagEngineKind::Hybrid, "task_conceptual_hybrid");
    }

    if contains_any_phrase(prompt_lower, RECALL_SEARCH_CUES) {
        return (RagEngineKind::Hybrid, "task_recall_hybrid");
    }

    (mode_default, "mode_default")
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
    word_count <= META_CHAT_MAX_WORDS
        && contains_any_phrase(&normalized, META_CONVERSATION_PHRASES)
}

fn is_trivial_prompt(prompt_lower: &str) -> bool {
    let normalized = strip_edge_punctuation(prompt_lower);
    if normalized.is_empty() || TRIVIAL_GREETINGS.contains(&normalized.as_str()) {
        return true;
    }
    let word_count = normalized.split_whitespace().count();
    let char_count = normalized.chars().count();
    word_count <= TRIVIAL_PROMPT_MAX_WORDS
        && char_count <= TRIVIAL_PROMPT_MAX_CHARS
}

fn should_skip_for_inline_file(prompt_lower: &str) -> bool {
    if contains_any_phrase(prompt_lower, CROSS_REPO_SEARCH_CUES) {
        return false;
    }
    let word_count = prompt_lower.split_whitespace().count();
    word_count <= INLINE_CONTEXT_SKIP_MAX_WORDS
}

fn has_domain_identifier_cue(text: &str) -> bool {
    text.contains('_')
        || text.contains('/')
        || text.contains("::")
        || text.contains('#')
        || CODE_FILE_EXTENSIONS
            .iter()
            .chain(DOC_FILE_EXTENSIONS.iter())
            .any(|ext| text.to_ascii_lowercase().contains(ext))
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

pub(crate) fn validate_rag_project_id(id: &str) -> bool {
    if validate_project_id(id).is_err()
        || id.is_empty()
        || id.len() > MAX_SOURCE_ID_LEN
        || id.contains("..")
        || id.contains('/')
        || id.contains('\\')
    {
        return false;
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub(crate) fn validate_slug_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_SOURCE_ID_LEN || id.contains("..") {
        return false;
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return false;
    }
    bytes.iter().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
    })
}

pub(crate) fn validate_label(label: &str) -> bool {
    let trimmed = label.trim();
    !trimmed.is_empty()
        && label.len() <= MAX_SOURCE_LABEL_LEN
        && !label.bytes().any(|b| b.is_ascii_control())
}

/// One retrieved context item returned by a [`RagRetriever`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagHitItem {
    pub source: String,
    pub path_or_id: String,
    pub kind: String,
    pub score: f64,
    pub snippet: String,
}

const RRF_K: f64 = 60.0;
const BM25_WEIGHT: f64 = 1.0;
const VECTOR_WEIGHT: f64 = 1.0;

fn rank_hits(hits: &mut [RagHitItem]) {
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path_or_id.cmp(&b.path_or_id))
    });
}

// Each list contributes once per unique ID. Repeated chunks may improve the
// preview, but neither vote again nor consume another rank.
fn fuse(lexical: Vec<RagHitItem>, vectors: Vec<RagHitItem>) -> Vec<RagHitItem> {
    if vectors.is_empty() {
        return lexical;
    }
    // Move each path into the map and restore it when collecting the winners.
    // Lists are processed consecutively, so only the last voting list matters.
    use std::collections::btree_map::Entry;
    let mut merged: BTreeMap<String, (RagHitItem, Option<usize>)> = BTreeMap::new();
    for (list_id, (list, weight)) in [(lexical, BM25_WEIGHT), (vectors, VECTOR_WEIGHT)]
        .into_iter()
        .enumerate()
    {
        let mut rank = 0usize;
        for mut hit in list {
            let path = std::mem::take(&mut hit.path_or_id);
            let (old, last_vote) = match merged.entry(path) {
                Entry::Vacant(entry) => {
                    hit.score = ZERO_SCORE;
                    entry.insert((hit, None))
                }
                Entry::Occupied(entry) => {
                    let pair = entry.into_mut();
                    let old = &mut pair.0;
                    if hit.snippet.trim().len() > old.snippet.trim().len() {
                        old.snippet = hit.snippet;
                    }
                    if old.source.is_empty() {
                        old.source = hit.source;
                    }
                    if old.kind.is_empty() {
                        old.kind = hit.kind;
                    }
                    pair
                }
            };
            if *last_vote != Some(list_id) {
                rank += 1;
                old.score += weight / (RRF_K + rank as f64);
                *last_vote = Some(list_id);
            }
        }
    }
    let mut hits: Vec<_> = merged
        .into_iter()
        .map(|(path_or_id, (hit, _))| RagHitItem { path_or_id, ..hit })
        .collect();
    rank_hits(&mut hits);
    hits
}

/// A project-scoped compact index and its row-aligned, policy-safe previews.
/// Providers return None when no matching query embedding is available.
pub trait RagVectorProvider: Send + Sync {
    fn query(&self, text: &str, project: Option<&str>, metadata_only: bool)
    -> Option<CompactQuery>;

    /// Ranked vector hits for `text`, or the honest reason none could be produced.
    /// Live providers that stream sharded collections override this; the default
    /// adapts [`RagVectorProvider::query`].
    fn search(
        &self,
        text: &str,
        project: Option<&str>,
        metadata_only: bool,
        top_k: usize,
    ) -> VectorSearch {
        match self.query(text, project, metadata_only) {
            Some(compact) => VectorSearch::Hits(compact.hits(top_k)),
            None => VectorSearch::Fallback(VectorFallbackReason::NoQueryEmbedding),
        }
    }
}

mod receipt;
pub use receipt::{ProjectScope, RetrievalReceipt};

/// Result of one vector-stage search.
#[derive(Debug, Clone, PartialEq)]
pub enum VectorSearch {
    /// Ranked hits without chunk digest verification.
    Hits(Vec<RagHitItem>),
    /// Completed digest lookup, including any unmatched candidates.
    Verified {
        hits: Vec<RagHitItem>,
        stale: usize,
    },
    /// Retrieval stays lexical-only for the stated reason. No semantic score is invented.
    Fallback(VectorFallbackReason),
}

/// Whether the vector stage contributed to this retrieval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VectorMode {
    /// BM25 and vector lists were fused with reciprocal-rank fusion.
    HybridRrf,
    /// Only lexical results are returned; see `vector_fallback_reason`.
    LexicalFallback,
}

/// Why a configured vector stage returned no vector list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VectorFallbackReason {
    /// The provider had no query embedding for this request.
    NoQueryEmbedding,
    /// No local embedder is configured or it reported itself unhealthy.
    EmbedderUnavailable,
    /// No vector collection exists for the requested project.
    NoCollection,
    /// The shard search or preview lookup failed.
    SearchFailed,
    /// The stage exceeded [`VECTOR_STAGE_TIMEOUT_MS`] (or the remaining stage budget).
    StageTimeout,
    /// The provider panicked or its worker thread could not start.
    ProviderFailed,
}

pub struct CompactQuery {
    pub embedding: fw_core::rag_compact::QuantizedVector,
    pub index: Arc<fw_core::rag_compact::QuantizedIndex>,
    pub rows: Arc<[RagHitItem]>,
}

impl CompactQuery {
    fn hits(&self, limit: usize) -> Vec<RagHitItem> {
        if self.index.len() != self.rows.len() {
            return Vec::new();
        }
        let mut hits: Vec<_> = self
            .index
            .search(&self.embedding, limit)
            .unwrap_or_default()
            .into_iter()
            .map(|result| {
                let mut hit = self.rows[result.row].clone();
                hit.score = f64::from(result.score);
                hit
            })
            .collect();
        rank_hits(&mut hits);
        hits
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RagStageTimings {
    #[serde(skip)]
    pub retrieval: RetrievalReceipt,
    /// SQLite FTS5 BM25 stage (also accepted as `fts_ms`).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "fts_ms")]
    pub lexical_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_ms: Option<u64>,
    /// Reciprocal-rank fusion stage (also accepted as `rrf_ms`).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "rrf_ms")]
    pub fusion_ms: Option<u64>,
    /// Wall time of the whole retrieval; recorded only when a vector stage is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_mode: Option<VectorMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_fallback_reason: Option<VectorFallbackReason>,
}

impl RagStageTimings {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Outcome returned by a [`RagRetriever`] implementation.
#[derive(Debug, Clone, PartialEq)]
pub enum RagRetrievalOutcome {
    /// Index was available and returned zero or more hits.
    Hits(Vec<RagHitItem>),
    /// Index is missing, unconfigured, or unreadable (fail-open).
    Unavailable,
    /// Retrieval timed out within the backend (fail-open).
    Timeout,
}

/// Pluggable read-only retrieval backend for [`DynamicRagStage`].
pub trait RagRetriever: Send + Sync {
    fn index_path(&self) -> Option<&Path> {
        None
    }

    fn retrieve(
        &self,
        engine: RagEngineKind,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
        timeout: Duration,
    ) -> RagRetrievalOutcome;

    fn retrieve_timed(
        &self,
        engine: RagEngineKind,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
        timeout: Duration,
    ) -> (RagRetrievalOutcome, RagStageTimings) {
        (
            self.retrieve(engine, query, project, max_hits, metadata_only, timeout),
            RagStageTimings::default(),
        )
    }
}

/// Status string recorded for a pre-execution RAG stage in `PromptTraceStore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RagStageStatus {
    /// Context was retrieved and appended to the user-turn tail.
    Ok,
    /// Router intentionally skipped RAG (e.g., trivial prompt or inline file provided).
    Skipped,
    /// Toggle `rag_auto_inject` was disabled globally, per-project, or per-request.
    Disabled,
    /// No index was available (fail-open; prompt proceeds unmodified).
    Unavailable,
    /// Retrieval exceeded [`RAG_STAGE_TIMEOUT_MS`] (fail-open; prompt proceeds unmodified).
    Timeout,
    /// Index was available and queried, but returned zero matching hits.
    Empty,
}

impl RagStageStatus {
    /// Canonical lowercase status string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Skipped => "skipped",
            Self::Disabled => "disabled",
            Self::Unavailable => "unavailable",
            Self::Timeout => "timeout",
            Self::Empty => "empty",
        }
    }
}

/// Structured trace metadata recorded in `PromptTraceStore` for UI Console & Orbis 3D Trace Orbit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RagTraceRecord {
    #[serde(default)]
    pub retrieval_receipt: RetrievalReceipt,
    pub rag_engine: String,
    pub rag_hits: usize,
    pub rag_latency_ms: u64,
    #[serde(default, skip_serializing_if = "RagStageTimings::is_empty")]
    pub stage_timings: RagStageTimings,
    pub rag_status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rag_sources: Vec<String>,
    #[serde(default)]
    pub injected_bytes: usize,
}

/// Complete output of running [`DynamicRagStage::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RagStageResult {
    /// User-turn prompt with bounded retrieved context appended ONLY at the tail (or unmodified).
    pub prompt: String,
    /// Routing decision produced by [`DynamicRagRouter`].
    pub decision: RagRouteDecision,
    /// Structured trace payload for [`crate::web_host_routes::PromptTraceStore`].
    pub trace: RagTraceRecord,
}

/// Production pure-Rust local retriever combining [`ThreadStore`] conversation RAG
/// and an optional read-only [`RagBackend`] (`symbols.sqlite3` / `docs.sqlite3`).
#[derive(Clone)]
pub struct CompositeLocalRagRetriever {
    thread_state_dir: Option<PathBuf>,
    rag_backend: Option<Arc<dyn RagBackend>>,
    vectors: Option<Arc<dyn RagVectorProvider>>,
    #[cfg(test)]
    vector_stage_timeout: Duration,
    federated: Option<Arc<dyn RagRetriever>>,
}

impl fmt::Debug for CompositeLocalRagRetriever {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompositeLocalRagRetriever")
            .field("thread_state_dir", &self.thread_state_dir)
            .field("has_rag_backend", &self.rag_backend.is_some())
            .field("has_vectors", &self.vectors.is_some())
            .field("has_federated", &self.federated.is_some())
            .finish()
    }
}

impl CompositeLocalRagRetriever {
    /// Construct an empty composite retriever (fails open with `Unavailable` until backends are attached).
    #[must_use]
    pub fn new() -> Self {
        Self {
            thread_state_dir: None,
            rag_backend: None,
            vectors: None,
            #[cfg(test)]
            vector_stage_timeout: Duration::from_millis(VECTOR_STAGE_TIMEOUT_MS),
            federated: None,
        }
    }

    /// Attach `<state_dir>` containing `threads.json` for pure-Rust `DocThread` / `Hybrid` retrieval.
    #[must_use]
    pub fn with_thread_state_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.thread_state_dir = Some(dir.into());
        self
    }

    /// Attach a read-only [`RagBackend`] (`symbols.sqlite3` / `docs.sqlite3`).
    #[must_use]
    pub fn with_rag_backend(mut self, backend: Arc<dyn RagBackend>) -> Self {
        self.rag_backend = Some(backend);
        self
    }

    /// Attach an optional federated peer retriever.
    #[must_use]
    pub fn with_federated(mut self, federated: Arc<dyn RagRetriever>) -> Self {
        self.federated = Some(federated);
        self
    }

    /// Attach a vector provider for hybrid BM25 + vector reciprocal-rank fusion.
    #[must_use]
    pub fn with_vectors(mut self, provider: Arc<dyn RagVectorProvider>) -> Self {
        self.vectors = Some(provider);
        self
    }

    /// Allow recall tests to tolerate scheduling delays on shared runners.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_vector_stage_timeout(mut self, timeout: Duration) -> Self {
        self.vector_stage_timeout = timeout;
        self
    }

    fn query_threads(
        &self,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
    ) -> Option<Vec<RagHitItem>> {
        let dir = self.thread_state_dir.as_deref()?;
        let store = ThreadStore::open(dir).ok()?;
        let threads = store.list_threads().ok()?;
        let delegates = store
            .list_delegates()
            .map(|mut items| {
                items.truncate(MAX_THREAD_RAG_DELEGATES);
                items
            })
            .unwrap_or_default();
        if threads.is_empty() && delegates.is_empty() {
            return None;
        }
        let req = ThreadRagQuery {
            query: query.to_owned(),
            project_id: project.map(str::to_owned),
            thread_id: None,
            role: None,
            limit: Some(max_hits.max(1)),
            include_delegates: Some(true),
        };
        let res = search_records(&threads, &delegates, &req).ok()?;
        let hits = res
            .hits
            .into_iter()
            .map(|h| {
                let snippet = if metadata_only {
                    format!("title={} role={}", h.thread_title, h.role)
                } else {
                    h.snippet
                };
                RagHitItem {
                    source: "thread_rag".to_owned(),
                    path_or_id: format!("thread:{}", h.thread_id),
                    kind: h.kind.to_owned(),
                    score: h.score,
                    snippet,
                }
            })
            .collect();
        Some(hits)
    }

    fn query_index_probe(
        &self,
        query: &str,
        max_hits: usize,
        symbols_only: bool,
        project: Option<&str>,
    ) -> Option<Vec<RagHitItem>> {
        let backend = self.rag_backend.as_deref()?;
        let terms = extract_query_terms(query);
        if terms.is_empty() {
            return Some(Vec::new());
        }
        let report = if let Some(project) = project {
            backend.probe_project(&terms, project, !symbols_only)
        } else if symbols_only {
            backend.probe_symbols_only(&terms)
        } else {
            backend.probe(&terms)
        };
        if !report.available {
            return None;
        }
        let hits = report
            .hits
            .into_iter()
            .filter(|h| project.is_none_or(|id| h.source == id))
            .take(max_hits.max(1))
            .map(|h| RagHitItem {
                source: if h.source.is_empty() {
                    "symbol_index".to_owned()
                } else {
                    h.source
                },
                path_or_id: h.path,
                kind: h.kind,
                score: h.score.unwrap_or(SCORE_FALLBACK_PROBE),
                snippet: format!("lines={} est_tokens={}", h.lines, h.tokens_est),
            })
            .collect();
        Some(hits)
    }
}

impl Default for CompositeLocalRagRetriever {
    fn default() -> Self {
        Self::new()
    }
}

impl RagRetriever for CompositeLocalRagRetriever {
    fn index_path(&self) -> Option<&Path> {
        self.rag_backend.as_deref()?.symbol_rebuild_path()
    }

    fn retrieve(
        &self,
        engine: RagEngineKind,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
        timeout: Duration,
    ) -> RagRetrievalOutcome {
        self.retrieve_timed(engine, query, project, max_hits, metadata_only, timeout)
            .0
    }

    fn retrieve_timed(
        &self,
        engine: RagEngineKind,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
        timeout: Duration,
    ) -> (RagRetrievalOutcome, RagStageTimings) {
        let mut times = RagStageTimings::default();
        let started = Instant::now();
        let outcome = match engine {
            // No collection file is bound to this generic retriever. Never fall back to vectors.
            RagEngineKind::TreeIndex => RagRetrievalOutcome::Unavailable,
            RagEngineKind::None => RagRetrievalOutcome::Hits(Vec::new()),
            RagEngineKind::SymbolAst => {
                match self.query_index_probe(query, max_hits, true, project) {
                    Some(hits) => RagRetrievalOutcome::Hits(hits),
                    None => RagRetrievalOutcome::Unavailable,
                }
            }
            RagEngineKind::DocThread => {
                match self.query_threads(query, project, max_hits, metadata_only) {
                    Some(hits) => RagRetrievalOutcome::Hits(hits),
                    None => RagRetrievalOutcome::Unavailable,
                }
            }
            RagEngineKind::Hybrid => {
                let probe = self.query_index_probe(query, max_hits, false, project);
                let threads = self.query_threads(query, project, max_hits, metadata_only);
                let available = probe.is_some() || threads.is_some();
                let mut hits = probe.unwrap_or_default();
                times.retrieval.indexed_present = !hits.is_empty();
                hits.extend(threads.unwrap_or_default());
                rank_hits(&mut hits);
                if self.rag_backend.is_some() || self.thread_state_dir.is_some() {
                    times.lexical_ms = Some(elapsed_ms(started));
                }
                if let Some(provider) = &self.vectors {
                    let vector_start = Instant::now();
                    #[cfg(not(test))]
                    let cap = Duration::from_millis(VECTOR_STAGE_TIMEOUT_MS);
                    #[cfg(test)]
                    let cap = self.vector_stage_timeout;
                    let budget = cap.min(timeout.saturating_sub(started.elapsed()));
                    let top_k = max_hits.max(1);
                    let result =
                        run_vector_stage(provider, query, project, metadata_only, top_k, budget);
                    if let VectorSearch::Verified { hits, stale } = &result {
                        times.retrieval.stale_excluded_count = *stale;
                        if *stale > 0 || !hits.is_empty() {
                            times.retrieval.embedding_fresh = Some(*stale == 0);
                            times.retrieval.indexed_present = true;
                        }
                    }
                    match result {
                        VectorSearch::Hits(vectors)
                        | VectorSearch::Verified { hits: vectors, .. } => {
                            times.vector_ms = Some(elapsed_ms(vector_start));
                            times.vector_mode = Some(VectorMode::HybridRrf);
                            if !vectors.is_empty() {
                                times.retrieval.indexed_present = true;
                                let fusion_start = Instant::now();
                                hits = fuse(hits, vectors);
                                times.fusion_ms = Some(elapsed_ms(fusion_start));
                            }
                        }
                        VectorSearch::Fallback(reason) => {
                            if reason == VectorFallbackReason::StageTimeout {
                                times.vector_ms = Some(elapsed_ms(vector_start));
                            }
                            times.vector_mode = Some(VectorMode::LexicalFallback);
                            times.vector_fallback_reason = Some(reason);
                        }
                    }
                    times.total_ms = Some(elapsed_ms(started));
                }
                if !available && hits.is_empty() && !times.retrieval.indexed_present {
                    return (RagRetrievalOutcome::Unavailable, times);
                }
                hits.truncate(max_hits.max(1));
                RagRetrievalOutcome::Hits(hits)
            }
            RagEngineKind::Federated => match self.federated.as_deref() {
                Some(peer) => {
                    peer.retrieve(engine, query, project, max_hits, metadata_only, timeout)
                }
                None => RagRetrievalOutcome::Unavailable,
            },
        };
        if (engine == RagEngineKind::SymbolAst && self.rag_backend.is_some())
            || (engine == RagEngineKind::DocThread && self.thread_state_dir.is_some())
        {
            times.lexical_ms = Some(elapsed_ms(started));
        }
        (outcome, times)
    }
}

/// Run one vector search on a worker so a slow embedder or shard scan cannot stall the turn.
fn run_vector_stage(
    provider: &Arc<dyn RagVectorProvider>,
    query: &str,
    project: Option<&str>,
    metadata_only: bool,
    top_k: usize,
    budget: Duration,
) -> VectorSearch {
    if budget.is_zero() {
        return VectorSearch::Fallback(VectorFallbackReason::StageTimeout);
    }
    let (tx, rx) = mpsc::channel();
    let provider = Arc::clone(provider);
    let (query, project) = (query.to_owned(), project.map(str::to_owned));
    let spawned = thread::Builder::new()
        .name(RAG_STAGE_WORKER_THREAD_NAME.to_owned())
        .spawn(move || {
            let _ = tx.send(provider.search(&query, project.as_deref(), metadata_only, top_k));
        });
    if spawned.is_err() {
        return VectorSearch::Fallback(VectorFallbackReason::ProviderFailed);
    }
    match rx.recv_timeout(budget) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            VectorSearch::Fallback(VectorFallbackReason::StageTimeout)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            VectorSearch::Fallback(VectorFallbackReason::ProviderFailed)
        }
    }
}

/// Extract bounded, normalized lowercase search terms from a prompt for index probing.
#[must_use]
pub fn extract_query_terms(prompt: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut terms = Vec::new();
    let mut current = String::new();
    let push_term = |raw: &str, seen: &mut BTreeSet<String>, terms: &mut Vec<String>| {
        let trimmed = raw.trim_matches(|c| c == '_' || c == '-' || c == '.');
        let min_chars = MIN_TERM_LEN.max(MIN_SUBSTANTIVE_TERM_CHARS);
        if trimmed.chars().count() < min_chars
            || STOP_WORDS.contains(&trimmed)
            || is_rag_stopword(trimmed)
        {
            return;
        }
        if (trimmed.contains('-') || trimmed.contains('_'))
            && !trimmed
                .split(['-', '_', '.'])
                .any(|part| {
                    part.chars().count() >= min_chars
                        && !STOP_WORDS.contains(&part)
                        && !is_rag_stopword(part)
                })
        {
            return;
        }
        if terms.len() < MAX_QUERY_TERMS && seen.insert(trimmed.to_owned()) {
            terms.push(trimmed.to_owned());
        }
    };

    for ch in prompt.chars() {
        if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            for lc in ch.to_lowercase() {
                current.push(lc);
            }
        } else if !current.is_empty() {
            push_term(&current, &mut seen, &mut terms);
            current.clear();
            if terms.len() >= MAX_QUERY_TERMS {
                break;
            }
        }
    }
    if !current.is_empty() && terms.len() < MAX_QUERY_TERMS {
        push_term(&current, &mut seen, &mut terms);
    }
    terms
}

/// Policy provider backing [`DynamicRagStage`].
#[derive(Debug, Clone)]
enum PolicySource {
    Static(RagPolicyConfig),
    Store(RagPolicyStore),
}

/// Pre-execution Dynamic RAG pipeline stage wired into `POST /api/prompt` and `POST /api/adhoc`.
#[derive(Clone)]
pub struct DynamicRagStage {
    policy: PolicySource,
    retriever: Option<Arc<dyn RagRetriever>>,
}

impl fmt::Debug for DynamicRagStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicRagStage")
            .field("policy", &self.policy)
            .field("has_retriever", &self.retriever.is_some())
            .finish()
    }
}

impl Default for DynamicRagStage {
    fn default() -> Self {
        Self::with_static_policy(RagPolicyConfig::default(), None)
    }
}

impl DynamicRagStage {
    /// Construct a stage with an in-memory [`RagPolicyConfig`] and optional retriever.
    #[must_use]
    pub fn with_static_policy(
        config: RagPolicyConfig,
        retriever: Option<Arc<dyn RagRetriever>>,
    ) -> Self {
        Self {
            policy: PolicySource::Static(config),
            retriever,
        }
    }

    /// Construct a stage backed by a live persisted [`RagPolicyStore`] and optional retriever.
    #[must_use]
    pub fn with_policy_store(
        store: RagPolicyStore,
        retriever: Option<Arc<dyn RagRetriever>>,
    ) -> Self {
        Self {
            policy: PolicySource::Store(store),
            retriever,
        }
    }

    fn load_policy(&self) -> Result<RagPolicyConfig, RagPolicyError> {
        match &self.policy {
            PolicySource::Static(cfg) => Ok(cfg.clone()),
            PolicySource::Store(store) => store.load(),
        }
    }

    /// Execute the toggleable, KV-cache-safe pre-execution RAG stage.
    ///
    /// Never mutates system prompts or prepends to `user_prompt`. Retrieved context is
    /// redacted, capped at `<= 6144` bytes, bounded by `<= 1500` ms, appended strictly
    /// to the user-turn tail, and fails open cleanly when no index is available.
    #[must_use]
    pub fn execute(&self, input: &RagRouteInput<'_>, user_prompt: &str) -> RagStageResult {
        let started = Instant::now();
        let mut retrieval_receipt = RetrievalReceipt {
            project_scope: if input.project.is_some() {
                ProjectScope::Project
            } else {
                ProjectScope::Unscoped
            },
            ..Default::default()
        };
        let config = match self.load_policy() {
            Ok(cfg) => cfg,
            Err(_) => {
                // Corrupt policy store fails closed for retrieval (zero injection) while
                // failing open for prompt execution so the user turn is never blocked.
                let elapsed = elapsed_ms(started);
                return RagStageResult {
                    prompt: user_prompt.to_owned(),
                    decision: RagRouteDecision {
                        engine: RagEngineKind::None,
                        token_budget: 0,
                        max_inject_bytes: 0,
                        max_hits: 0,
                        timeout_ms: RAG_STAGE_TIMEOUT_MS,
                        metadata_only: false,
                        device_tier: DeviceTier::Desktop,
                        mode: RagUiMode::Default,
                        reason: "policy_unavailable".to_owned(),
                        custom_source_ids: Vec::new(),
                    },
                    trace: RagTraceRecord {
                        retrieval_receipt,
                        rag_engine: RagEngineKind::None.as_str().to_owned(),
                        rag_hits: 0,
                        stage_timings: RagStageTimings::default(),
                        rag_latency_ms: elapsed,
                        rag_status: RagStageStatus::Unavailable.as_str().to_owned(),
                        rag_sources: Vec::new(),
                        injected_bytes: 0,
                    },
                };
            }
        };

        let router = DynamicRagRouter::new(config);
        let decision = router.route(input);

        if !decision.engine.is_active() {
            let status = if decision.reason == "rag_auto_inject_disabled" {
                RagStageStatus::Disabled
            } else {
                RagStageStatus::Skipped
            };
            return RagStageResult {
                prompt: user_prompt.to_owned(),
                trace: RagTraceRecord {
                    retrieval_receipt,
                    rag_engine: decision.engine.as_str().to_owned(),
                    rag_hits: 0,
                    stage_timings: RagStageTimings::default(),
                    rag_latency_ms: elapsed_ms(started),
                    rag_status: status.as_str().to_owned(),
                    rag_sources: Vec::new(),
                    injected_bytes: 0,
                },
                decision,
            };
        }

        let retriever = self.retriever.clone();
        let personal_enabled = input.project.is_none()
            && router.config().pc_indexing_enabled
            && !router.config().pc_roots.is_empty()
            && !decision.metadata_only
            && !matches!(decision.engine, RagEngineKind::Federated | RagEngineKind::TreeIndex);
        if retriever.is_none() && !personal_enabled {
            return RagStageResult {
                prompt: user_prompt.to_owned(),
                trace: RagTraceRecord {
                    retrieval_receipt,
                    rag_engine: decision.engine.as_str().to_owned(),
                    rag_hits: 0,
                    stage_timings: RagStageTimings::default(),
                    rag_latency_ms: elapsed_ms(started),
                    rag_status: RagStageStatus::Unavailable.as_str().to_owned(),
                    rag_sources: Vec::new(),
                    injected_bytes: 0,
                },
                decision,
            };
        };

        let timeout = Duration::from_millis(decision.timeout_ms.min(RAG_STAGE_TIMEOUT_MS));
        let engine = decision.engine;
        let query = input.prompt.to_owned();
        let project = input.project.map(str::to_owned);
        let max_hits = decision.max_hits;
        let metadata_only = decision.metadata_only;

        let policy_dir = match &self.policy {
            PolicySource::Static(_) => None,
            PolicySource::Store(store) => Some(store.state_dir().to_owned()),
        };
        let (outcome, mut stage_timings) = run_retriever_with_timeout(timeout, move |times| {
            let retrieval_started = Instant::now();
            let Ok(visibility) = crate::file_policy::load(policy_dir.as_deref()) else {
                return RagRetrievalOutcome::Unavailable;
            };
            let existing =
                retriever
                    .as_ref()
                    .map_or(RagRetrievalOutcome::Unavailable, |retriever| {
                        let (result, measured) = retriever.retrieve_timed(
                            engine,
                            &query,
                            project.as_deref(),
                            max_hits,
                            metadata_only,
                            timeout,
                        );
                        *times = measured;
                        if engine == RagEngineKind::SymbolAst {
                            times.retrieval.indexed_present =
                                matches!(&result, RagRetrievalOutcome::Hits(h) if !h.is_empty());
                        }
                        result
                    });
            let supplement = || {
                // A filled symbol page needs no synchronous filesystem walk.
                // Keep the configured personal search for explicit file/log requests.
                if !personal_enabled {
                    return existing;
                }
                let implicit_symbols = engine == RagEngineKind::SymbolAst
                    && !query.split(|c: char| !c.is_alphanumeric()).any(|word| {
                        matches!(
                            word.to_ascii_lowercase().as_str(),
                            "personal" | "log" | "logs" | "logging" | "crash" | "crashes" | "txt"
                        )
                    });
                if implicit_symbols
                    && matches!(&existing, RagRetrievalOutcome::Hits(hits) if hits.len() >= max_hits)
                {
                    return existing;
                }
                let remaining = timeout.saturating_sub(retrieval_started.elapsed());
                // Leave time for the worker to return after reaching the scanner's deadline.
                let mut scan_budget = remaining / 2;
                if implicit_symbols {
                    // Supplement sparse code results without spending the full stage budget.
                    const SYMBOL_SUPPLEMENT_BUDGET: Duration = Duration::from_millis(15);
                    scan_budget = scan_budget.min(SYMBOL_SUPPLEMENT_BUDGET);
                }
                let Some(personal) = personal_rag::search(
                    &visibility,
                    router.config(),
                    &query,
                    max_hits,
                    scan_budget,
                ) else {
                    return existing;
                };
                match existing {
                    RagRetrievalOutcome::Hits(mut hits) if !personal.is_empty() => {
                        // Reserve a slot for the best personal match when other sources fill the result.
                        hits.truncate(max_hits.saturating_sub(1));
                        hits.extend(personal);
                        hits.truncate(max_hits);
                        RagRetrievalOutcome::Hits(hits)
                    }
                    RagRetrievalOutcome::Unavailable | RagRetrievalOutcome::Timeout
                        if !personal.is_empty() =>
                    {
                        RagRetrievalOutcome::Hits(personal)
                    }
                    RagRetrievalOutcome::Unavailable => RagRetrievalOutcome::Hits(personal),
                    _ => existing,
                }
            };
            let mut outcome = supplement();
            if let RagRetrievalOutcome::Hits(hits) = &mut outcome {
                let db = retriever.as_ref().and_then(|r| r.index_path());
                if times
                    .retrieval
                    .filter(hits, policy_dir.as_deref(), db, router.config())
                    .is_none()
                {
                    return RagRetrievalOutcome::Unavailable;
                }
            }
            outcome
        });
        stage_timings.retrieval.project_scope = retrieval_receipt.project_scope;
        retrieval_receipt = std::mem::take(&mut stage_timings.retrieval);

        match outcome {
            RagRetrievalOutcome::Unavailable => RagStageResult {
                prompt: user_prompt.to_owned(),
                trace: RagTraceRecord {
                    retrieval_receipt,
                    rag_engine: decision.engine.as_str().to_owned(),
                    rag_hits: 0,
                    stage_timings,
                    rag_latency_ms: elapsed_ms(started),
                    rag_status: RagStageStatus::Unavailable.as_str().to_owned(),
                    rag_sources: Vec::new(),
                    injected_bytes: 0,
                },
                decision,
            },
            RagRetrievalOutcome::Timeout => RagStageResult {
                prompt: user_prompt.to_owned(),
                trace: RagTraceRecord {
                    retrieval_receipt,
                    rag_engine: decision.engine.as_str().to_owned(),
                    rag_hits: 0,
                    stage_timings,
                    rag_latency_ms: elapsed_ms(started),
                    rag_status: RagStageStatus::Timeout.as_str().to_owned(),
                    rag_sources: Vec::new(),
                    injected_bytes: 0,
                },
                decision,
            },
            RagRetrievalOutcome::Hits(hits) => {
                if hits.is_empty() {
                    return RagStageResult {
                        prompt: user_prompt.to_owned(),
                        trace: RagTraceRecord {
                            retrieval_receipt,
                            rag_engine: decision.engine.as_str().to_owned(),
                            rag_hits: 0,
                            stage_timings,
                            rag_latency_ms: elapsed_ms(started),
                            rag_status: RagStageStatus::Empty.as_str().to_owned(),
                            rag_sources: Vec::new(),
                            injected_bytes: 0,
                        },
                        decision,
                    };
                }

                let (formatted_body, injected, sources) = format_hits_for_tail(
                    decision.engine,
                    &hits,
                    decision.max_hits,
                    decision.metadata_only,
                    decision.max_inject_bytes,
                );
                let (attached_prompt, injected_bytes) = attach_rag_context_to_user_tail(
                    user_prompt,
                    &formatted_body,
                    decision.max_inject_bytes,
                );
                retrieval_receipt.injected_count = injected;
                let status = if injected_bytes > 0 {
                    RagStageStatus::Ok
                } else {
                    RagStageStatus::Empty
                };
                RagStageResult {
                    prompt: attached_prompt,
                    trace: RagTraceRecord {
                        retrieval_receipt,
                        rag_engine: decision.engine.as_str().to_owned(),
                        rag_hits: hits.len().min(decision.max_hits),
                        stage_timings,
                        rag_latency_ms: elapsed_ms(started),
                        rag_status: status.as_str().to_owned(),
                        rag_sources: sources,
                        injected_bytes,
                    },
                    decision,
                }
            }
        }
    }
}

fn run_retriever_with_timeout(
    timeout: Duration,
    retrieve: impl FnOnce(&mut RagStageTimings) -> RagRetrievalOutcome + Send + 'static,
) -> (RagRetrievalOutcome, RagStageTimings) {
    let (tx, rx) = mpsc::channel();
    let spawn_res = thread::Builder::new()
        .name(RAG_STAGE_WORKER_THREAD_NAME.to_owned())
        .spawn(move || {
            let mut times = RagStageTimings::default();
            let _ = tx.send((retrieve(&mut times), times));
        });
    if spawn_res.is_err() {
        return (RagRetrievalOutcome::Unavailable, RagStageTimings::default());
    }
    match rx.recv_timeout(timeout) {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            (RagRetrievalOutcome::Timeout, RagStageTimings::default())
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            (RagRetrievalOutcome::Unavailable, RagStageTimings::default())
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

const TAIL_OVERHEAD: usize = RAG_TAIL_MARKER_BEGIN.len() + RAG_TAIL_MARKER_END.len() + 1;

fn format_hits_for_tail(
    engine: RagEngineKind,
    hits: &[RagHitItem],
    max_hits: usize,
    metadata_only: bool,
    max_bytes: usize,
) -> (String, usize, Vec<String>) {
    let body_cap = max_bytes
        .min(MAX_RAG_INJECT_BYTES)
        .saturating_sub(TAIL_OVERHEAD);
    let mut out = String::new();
    out.push_str(&format!("engine={}\n", engine.as_str()));
    let mut sources = Vec::new();
    let mut count = 0usize;

    for hit in hits.iter().take(max_hits.max(1)) {
        let src = sanitize_single_line(&hit.source);
        let loc = sanitize_single_line(&hit.path_or_id);
        let kind = sanitize_single_line(&hit.kind);
        let snippet_raw = if metadata_only {
            String::new()
        } else {
            let scrubbed = scrub_for_export(&hit.snippet, None);
            let redacted = secrets::redact_string(&scrubbed);
            truncate_utf8_bytes(redacted.trim(), MAX_SNIPPET_BYTES_PER_HIT).to_owned()
        };
        let score = if hit.score.is_finite() {
            hit.score
        } else {
            ZERO_SCORE
        };
        let start = out.len();
        if snippet_raw.is_empty() {
            out.push_str(&format!("- [{src}/{kind}] {loc} (score={score:.2})\n"));
        } else {
            out.push_str(&format!(
                "- [{src}/{kind}] {loc} (score={score:.2}): {snippet_raw}\n"
            ));
        }
        // Keep citations whole. A snippet may itself contain list markers.
        if out.trim_end().len() > body_cap {
            out.truncate(start);
            break;
        }
        count += 1;
        if sources.len() < MAX_TRACE_SOURCES {
            let provenance = format!("{src}:{loc}");
            if !sources.contains(&provenance) {
                sources.push(provenance);
            }
        }
    }
    if count == 0 {
        out.clear();
    }
    (out, count, sources)
}

fn sanitize_single_line(raw: &str) -> String {
    let redacted = secrets::redact_string(&scrub_for_export(raw, None));
    redacted
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Truncate `text` to at most `max_bytes` on a valid UTF-8 character boundary.
#[must_use]
pub fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut idx = max_bytes;
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    &text[..idx]
}

/// KV-cache-safe attachment helper: appends bounded, secret-redacted RAG context strictly
/// at the **user-turn tail** of `user_prompt`.
///
/// Guarantees:
/// - `output.starts_with(user_prompt)` (never prepends, never mutates the user's original head).
/// - Appended suffix byte length is strictly `<= min(max_inject_bytes, MAX_RAG_INJECT_BYTES)`.
/// - Returns `(output, injected_bytes)`.
#[must_use]
pub fn attach_rag_context_to_user_tail(
    user_prompt: &str,
    rag_context_body: &str,
    max_inject_bytes: usize,
) -> (String, usize) {
    let cap = max_inject_bytes.min(MAX_RAG_INJECT_BYTES);
    let trimmed = rag_context_body.trim();
    if cap == 0 || trimmed.is_empty() {
        return (user_prompt.to_owned(), 0);
    }

    if cap <= TAIL_OVERHEAD {
        return (user_prompt.to_owned(), 0);
    }
    let body_cap = cap - TAIL_OVERHEAD;
    let scrubbed = secrets::redact_string(&scrub_for_export(trimmed, None));
    let bounded_body = truncate_utf8_bytes(scrubbed.trim(), body_cap);
    if bounded_body.is_empty() {
        return (user_prompt.to_owned(), 0);
    }

    let mut suffix = String::with_capacity(TAIL_OVERHEAD + bounded_body.len());
    suffix.push_str(RAG_TAIL_MARKER_BEGIN);
    suffix.push_str(bounded_body);
    suffix.push('\n');
    suffix.push_str(RAG_TAIL_MARKER_END);

    debug_assert!(suffix.len() <= cap);
    debug_assert!(suffix.len() <= MAX_RAG_INJECT_BYTES);

    let injected_bytes = suffix.len();
    let mut combined = String::with_capacity(user_prompt.len() + injected_bytes);
    combined.push_str(user_prompt);
    combined.push_str(&suffix);
    (combined, injected_bytes)
}

/// KV-cache-safe attachment helper for a chat message sequence: leaves every
/// [`ChatRole::System`] prefix message and prior assistant/user history byte-for-byte
/// untouched and appends bounded RAG context strictly to the tail of the final
/// [`ChatRole::User`] message.
#[must_use]
pub fn attach_rag_context_to_messages(
    messages: &mut [ChatMessage],
    rag_context_body: &str,
    max_inject_bytes: usize,
) -> usize {
    let Some(last_user) = messages
        .iter_mut()
        .rev()
        .find(|m| m.role == ChatRole::User)
    else {
        return 0;
    };
    let (updated, injected) =
        attach_rag_context_to_user_tail(&last_user.content, rag_context_body, max_inject_bytes);
    last_user.content = updated;
    injected
}

/// Handle `GET` / `HEAD` / `PUT /v1/rag/policy` (and `/api/rag/policy`).
pub(crate) fn respond_rag_policy(
    head: &Head<'_>,
    store: Option<&RagPolicyStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(HTTP_SERVICE_UNAVAILABLE, "rag_policy_unavailable");
    };
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(HTTP_BAD_REQUEST, "unknown_query_parameter");
    }
    match head.method {
        "GET" | "HEAD" => match store.load() {
            Ok(policy) => json_response(
                HTTP_OK,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "policy": policy,
                    "limits": {
                        "max_inject_bytes": MAX_RAG_INJECT_BYTES,
                        "stage_timeout_ms": RAG_STAGE_TIMEOUT_MS,
                        "desktop_token_budget": DESKTOP_TOKEN_BUDGET,
                        "thin_wearable_token_budget": THIN_WEARABLE_TOKEN_BUDGET,
                    },
                }),
            ),
            Err(_) => error(HTTP_SERVICE_UNAVAILABLE, "rag_policy_unavailable"),
        },
        "PUT" => {
            if head.body.is_empty() {
                return error(HTTP_BAD_REQUEST, "empty_body");
            }
            if head.body.len() > MAX_RAG_POLICY_BODY_BYTES {
                return error(HTTP_PAYLOAD_TOO_LARGE, "payload_too_large");
            }
            let limits = Limits {
                max_bytes: MAX_RAG_POLICY_BODY_BYTES,
                ..Limits::default()
            };
            let value = match parse_strict(head.body, limits) {
                Ok(v) => v,
                Err(_) => return error(HTTP_BAD_REQUEST, "invalid_json"),
            };
            let update: RagPolicyUpdate = match serde_json::from_value(value) {
                Ok(v) => v,
                Err(_) => return error(HTTP_BAD_REQUEST, "invalid_request"),
            };
            match store.replace(update, now.timestamp_millis()) {
                Ok(policy) => json_response(
                    HTTP_OK,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "policy": policy,
                    }),
                ),
                Err(RagPolicyError::InvalidInput(code)) => error(HTTP_BAD_REQUEST, code),
                Err(RagPolicyError::StoreUnavailable) => {
                    error(HTTP_SERVICE_UNAVAILABLE, "rag_policy_unavailable")
                }
            }
        }
        _ => error_with_allow(
            HTTP_METHOD_NOT_ALLOWED,
            "method_not_allowed",
            Some("GET, HEAD, PUT"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ad_hoc::{AdHocCreateRequest, AdHocStatus, AdHocStore},
        http::Snapshot,
        threads::{NewMessage, NewThread, ThreadStore},
        web_host_routes::{
            PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest,
            WebHostConfig, respond_api_prompt, respond_prompt_trace,
        },
    };
    use std::sync::Mutex as StdMutex;

    fn candidate(id: &str) -> RagHitItem {
        RagHitItem {
            path_or_id: id.into(),
            source: "docs".into(),
            kind: "file".into(),
            score: 99.0,
            snippet: id.into(),
        }
    }

    #[test]
    fn repeated_chunks_vote_once_and_keep_rich_metadata() {
        let mut sparse = candidate("b");
        sparse.kind.clear();
        sparse.source.clear();
        let mut rich = candidate("b");
        rich.snippet = "the most useful preview".into();
        let hits = fuse(
            vec![sparse, rich, candidate("a")],
            vec![candidate("a"), candidate("b"), candidate("b")],
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path_or_id, "a");
        assert_eq!(hits[1].path_or_id, "b");
        assert_eq!(hits[0].score, 1.0 / 61.0 + 1.0 / 62.0);
        assert_eq!(hits[0].score, hits[1].score);
        assert_eq!(hits[1].kind, "file");
        assert_eq!(hits[1].source, "docs");
        assert_eq!(hits[1].snippet, "the most useful preview");
        assert_eq!(fuse(hits.clone(), vec![]), hits);
    }

    struct GoldenIndex;
    impl RagBackend for GoldenIndex {
        fn contents(&self, _: bool) -> crate::live_routes::RagContentsReport {
            unreachable!()
        }
        fn probe(&self, terms: &[String]) -> crate::live_routes::RagProbeReport {
            let mut report = crate::live_routes::RagProbeReport::unavailable(terms.to_vec());
            report.available = true;
            for (path, score) in [("lexical", 99.0), ("both", 5.0)] {
                report.hits.push(crate::live_routes::RagProbeHit {
                    path: path.into(),
                    source: "demo".into(),
                    kind: "file".into(),
                    lines: 1,
                    score: Some(score),
                    tokens_est: 5,
                });
            }
            report
        }
    }

    impl RagVectorProvider for GoldenIndex {
        fn query(&self, text: &str, project: Option<&str>, _: bool) -> Option<CompactQuery> {
            use fw_core::rag_compact::{QuantizedIndex, QuantizedVector};
            assert_eq!(project, Some("demo"));
            if text == "missing" {
                return None;
            }
            let mut index = QuantizedIndex::new(2).unwrap();
            let mut rows = Vec::new();
            if text != "empty" {
                index.push(&[0.7, 0.7]).unwrap();
                index.push(&[1.0, 0.0]).unwrap();
                rows.extend([candidate("both"), candidate("vector")]);
            }
            Some(CompactQuery {
                embedding: QuantizedVector::quantize(&[1.0, 0.0]).unwrap(),
                index: Arc::new(index),
                rows: rows.into(),
            })
        }
    }

    #[test]
    fn hybrid_compact_consensus_and_skipped_stages() {
        let retriever = CompositeLocalRagRetriever::new()
            .with_rag_backend(Arc::new(GoldenIndex))
            .with_vectors(Arc::new(GoldenIndex));
        let run = |text| {
            retriever.retrieve_timed(
                RagEngineKind::Hybrid,
                text,
                Some("demo"),
                3,
                false,
                Duration::from_secs(1),
            )
        };
        let (RagRetrievalOutcome::Hits(hits), times) = run("consensus") else {
            panic!()
        };
        assert_eq!(
            hits.iter()
                .map(|h| h.path_or_id.as_str())
                .collect::<Vec<_>>(),
            ["both", "lexical", "vector"]
        );
        assert_eq!(hits[0].score, 2.0 / 62.0);
        assert!(
            times.lexical_ms.is_some() && times.vector_ms.is_some() && times.fusion_ms.is_some()
        );
        let receipt = serde_json::to_value(times.retrieval).unwrap();
        assert_eq!(
            receipt.get("embedding_fresh"),
            Some(&serde_json::Value::Null)
        );
        let (fallback, absent) = run("missing");
        let (empty, searched) = run("empty");
        assert_eq!(fallback, empty);
        let RagRetrievalOutcome::Hits(hits) = fallback else {
            panic!()
        };
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].score, 99.0);
        assert!(searched.vector_ms.is_some() && searched.fusion_ms.is_none());
        // No query embedding is an honest, labelled lexical-only run; nothing is faked.
        assert_eq!(
            serde_json::to_value(absent).unwrap(),
            serde_json::json!({
                "lexical_ms": absent.lexical_ms.unwrap(),
                "total_ms": absent.total_ms.unwrap(),
                "vector_mode": "lexical_fallback",
                "vector_fallback_reason": "no_query_embedding",
            })
        );
    }

    struct StubRetriever {
        outcome: RagRetrievalOutcome,
        delay: Option<Duration>,
        seen_engines: Arc<StdMutex<Vec<RagEngineKind>>>,
    }

    impl StubRetriever {
        fn with_hits(hits: Vec<RagHitItem>) -> Self {
            Self {
                outcome: RagRetrievalOutcome::Hits(hits),
                delay: None,
                seen_engines: Arc::new(StdMutex::new(Vec::new())),
            }
        }

        fn unavailable() -> Self {
            Self {
                outcome: RagRetrievalOutcome::Unavailable,
                delay: None,
                seen_engines: Arc::new(StdMutex::new(Vec::new())),
            }
        }

        fn delayed(delay: Duration, hits: Vec<RagHitItem>) -> Self {
            Self {
                outcome: RagRetrievalOutcome::Hits(hits),
                delay: Some(delay),
                seen_engines: Arc::new(StdMutex::new(Vec::new())),
            }
        }
    }

    impl RagRetriever for StubRetriever {
        fn retrieve(
            &self,
            engine: RagEngineKind,
            _query: &str,
            _project: Option<&str>,
            _max_hits: usize,
            _metadata_only: bool,
            _timeout: Duration,
        ) -> RagRetrievalOutcome {
            self.seen_engines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(engine);
            if let Some(d) = self.delay {
                thread::sleep(d);
            }
            self.outcome.clone()
        }
    }

    struct RecordingExecutor {
        recorded: Arc<StdMutex<Vec<ResolvedPromptRequest>>>,
    }

    impl RecordingExecutor {
        fn new() -> (Self, Arc<StdMutex<Vec<ResolvedPromptRequest>>>) {
            let recorded = Arc::new(StdMutex::new(Vec::new()));
            (
                Self {
                    recorded: Arc::clone(&recorded),
                },
                recorded,
            )
        }
    }

    impl PromptExecutor for RecordingExecutor {
        fn execute(
            &self,
            request: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.recorded
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(request.clone());
            Ok(PromptExecutionOutput {
                reply: "ok".to_owned(),
                provider: request.provider.clone(),
                model: request
                    .model
                    .clone()
                    .unwrap_or_else(|| "qwen4-local".to_owned()),
                latency_ms: Some(7),
            })
        }
    }

    #[test]
    fn routes_by_task_need_symbol_doc_hybrid_and_trivial_none() {
        let router = DynamicRagRouter::default();

        // Code / bug-fix / refactor -> SymbolAst
        let code_paths = vec!["rust/crates/fw-daemon/src/http.rs".to_owned()];
        let d_code = router.route(&RagRouteInput {
            prompt: "Fix bug in route_with_options_and_services callers",
            category: Some(CATEGORY_CODING_REFACTORING),
            touched_paths: &code_paths,
            project: None,
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_code.engine, RagEngineKind::SymbolAst);
        assert_eq!(d_code.token_budget, DESKTOP_TOKEN_BUDGET);
        assert!(d_code.max_inject_bytes <= MAX_RAG_INJECT_BYTES);

        // Specs / UI / prior decisions -> DocThread
        let d_doc = router.route(&RagRouteInput {
            prompt: "What did we decide in the earlier thread about UI layout spec?",
            category: Some(CATEGORY_WRITING_COMMS),
            touched_paths: &[],
            project: None,
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_doc.engine, RagEngineKind::DocThread);

        // Conceptual / fuzzy / research -> Hybrid
        let d_hybrid = router.route(&RagRouteInput {
            prompt: "Explain how the overall architecture compares local and cloud routing",
            category: Some(CATEGORY_RESEARCH_ANALYSIS),
            touched_paths: &[],
            project: None,
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_hybrid.engine, RagEngineKind::Hybrid);

        // Trivial chat -> None (zero extra tokens/latency)
        for trivial in ["hi", "Thanks!", "ok", "lgtm", "hello there"] {
            let d_skip = router.route(&RagRouteInput {
                prompt: trivial,
                category: Some(CATEGORY_GENERAL_CHAT),
                touched_paths: &[],
                project: None,
                mode: Some("default"),
                device_tier_override: None,
                rag_auto_inject_override: None,
                has_inline_file_context: false,
            });
            assert_eq!(d_skip.engine, RagEngineKind::None, "prompt={trivial}");
            assert_eq!(d_skip.token_budget, 0);
            assert_eq!(d_skip.max_inject_bytes, 0);
            assert_eq!(d_skip.reason, "trivial_prompt");
        }

        // Exact file already provided -> None
        let d_inline = router.route(&RagRouteInput {
            prompt: "Please format this attached function nicely",
            category: Some(CATEGORY_CODING_REFACTORING),
            touched_paths: &[],
            project: None,
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: true,
        });
        assert_eq!(d_inline.engine, RagEngineKind::None);
        assert_eq!(d_inline.reason, "exact_file_provided");
    }

    #[test]
    fn casual_multi_word_chat_skips_retrieval() {
        let router = DynamicRagRouter::default();
        for prompt in [
            "Read out the first 5 lines of the declaration of independence but replace every third word with meow",
            "Generate the sound of a cat meowing",
        ] {
            let category = crate::auto_policy::AutoPolicy::default()
                .classify_prompt(prompt, &[])
                .suggested_category;
            assert_eq!(category, CATEGORY_GENERAL_CHAT);
            for category in [None, Some(category.as_str())] {
                let decision = router.route(&RagRouteInput {
                    category,
                    ..RagRouteInput::for_prompt(prompt)
                });
                assert_eq!(decision.engine, RagEngineKind::None, "{prompt}");
                assert_eq!(decision.reason, "casual_chat_no_repo_cue");
                assert_eq!(decision.max_inject_bytes, 0);
            }
        }
    }

    #[test]
    fn general_chat_with_repo_doc_or_conceptual_cues_retains_retrieval() {
        let router = DynamicRagRouter::default();
        let paths = ["notes.md".to_owned()];
        for (prompt, project, touched_paths, engine) in [
            ("Fix this", None, &[][..], RagEngineKind::SymbolAst),
            ("Find the earlier thread", None, &[][..], RagEngineKind::DocThread),
            ("Explain the architecture", None, &[][..], RagEngineKind::Hybrid),
            ("Check other files", None, &[][..], RagEngineKind::Hybrid),
            ("Find example_handler", None, &[][..], RagEngineKind::Hybrid),
            ("Tell me a story", Some("fleet-watch"), &[][..], RagEngineKind::Hybrid),
            ("Tell me more", None, &paths[..], RagEngineKind::DocThread),
        ] {
            let decision = router.route(&RagRouteInput {
                project,
                touched_paths,
                category: Some(CATEGORY_GENERAL_CHAT),
                ..RagRouteInput::for_prompt(prompt)
            });
            assert_eq!(decision.engine, engine, "{prompt}");
        }
    }

    #[test]
    fn routes_by_device_tier_desktop_vs_thin_wearable() {
        // Thin/wearable WITHOUT federated peer -> metadata-only, <= 512 tokens
        let cfg_local_thin = RagPolicyConfig {
            device_tier: DeviceTier::ThinWearable,
            federated_peer_available: false,
            ..RagPolicyConfig::default()
        };
        let router_local_thin = DynamicRagRouter::new(cfg_local_thin);
        let d_meta = router_local_thin.route(&RagRouteInput {
            prompt: "Explain the architecture of the daemon router",
            category: Some(CATEGORY_RESEARCH_ANALYSIS),
            touched_paths: &[],
            project: None,
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_meta.device_tier, DeviceTier::ThinWearable);
        assert!(d_meta.metadata_only);
        assert!(d_meta.token_budget <= THIN_WEARABLE_TOKEN_BUDGET);
        assert_eq!(d_meta.max_hits, THIN_DEVICE_MAX_HITS);
        assert_eq!(d_meta.reason, "thin_device_metadata_only");

        // Thin/wearable WITH federated peer -> Federated RAG, <= 512 tokens
        let cfg_fed = RagPolicyConfig {
            device_tier: DeviceTier::ThinWearable,
            federated_peer_available: true,
            ..RagPolicyConfig::default()
        };
        let router_fed = DynamicRagRouter::new(cfg_fed);
        let d_fed = router_fed.route(&RagRouteInput {
            prompt: "Explain the architecture of the daemon router",
            category: Some(CATEGORY_RESEARCH_ANALYSIS),
            touched_paths: &[],
            project: None,
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_fed.engine, RagEngineKind::Federated);
        assert_eq!(d_fed.token_budget, THIN_WEARABLE_TOKEN_BUDGET);
        assert!(!d_fed.metadata_only);
        assert_eq!(d_fed.reason, "thin_device_federated");
    }

    #[test]
    fn routes_by_project_override_and_engineer_custom_sources() {
        let mut cfg = RagPolicyConfig::default();
        cfg.custom_sources.push(CustomRagSource {
            id: "arch-notes".to_owned(),
            label: "Architecture Notes".to_owned(),
            engine: RagEngineKind::DocThread,
            enabled: true,
            collection: Some("architecture".to_owned()),
            endpoint_url: Some("https://example.com/rag/arch".to_owned()),
        });
        cfg.project_overrides.insert(
            "fleet-watch".to_owned(),
            ProjectRagOverride {
                enabled: Some(true),
                forced_engine: Some(RagEngineKind::SymbolAst),
                max_tokens: Some(900),
                max_inject_bytes: Some(3_200),
                device_tier: None,
                custom_source_ids: vec!["arch-notes".to_owned()],
            },
        );
        cfg.project_overrides.insert(
            "silent-proj".to_owned(),
            ProjectRagOverride {
                enabled: Some(false),
                ..ProjectRagOverride::default()
            },
        );
        cfg.validate().expect("valid config");
        let router = DynamicRagRouter::new(cfg);

        // Project override in Engineer mode activates custom sources and forced engine.
        let d_eng = router.route(&RagRouteInput {
            prompt: "Summarize the design tradeoffs across modules",
            category: Some(CATEGORY_RESEARCH_ANALYSIS),
            touched_paths: &[],
            project: Some("fleet-watch"),
            mode: Some("engineer"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_eng.engine, RagEngineKind::SymbolAst);
        assert_eq!(d_eng.token_budget, 900);
        assert_eq!(d_eng.max_inject_bytes, 3_200);
        assert_eq!(d_eng.custom_source_ids, vec!["arch-notes".to_owned()]);

        // Same project in Default mode hides custom sources (auto-selected only).
        let d_def = router.route(&RagRouteInput {
            prompt: "Summarize the design tradeoffs across modules",
            category: Some(CATEGORY_RESEARCH_ANALYSIS),
            touched_paths: &[],
            project: Some("fleet-watch"),
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert!(d_def.custom_source_ids.is_empty());

        // Disabled project skips retrieval cleanly.
        let d_off = router.route(&RagRouteInput {
            prompt: "Fix bug in parser module",
            category: Some(CATEGORY_CODING_REFACTORING),
            touched_paths: &[],
            project: Some("silent-proj"),
            mode: Some("engineer"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_off.engine, RagEngineKind::None);
        assert_eq!(d_off.reason, "rag_auto_inject_disabled");
    }

    #[test]
    fn kv_cache_safety_never_mutates_system_prefix_and_enforces_byte_cap() {
        let static_system = "SYSTEM_PREFIX_DO_NOT_MUTATE_V1";
        let prior_user = "Previous turn question";
        let prior_assistant = "Previous turn answer";
        let current_user = "Fix the clippy warning in dynamic_rag.rs";

        let mut messages = vec![
            ChatMessage {
                role: ChatRole::System,
                content: static_system.to_owned(),
            },
            ChatMessage::user(prior_user),
            ChatMessage {
                role: ChatRole::Assistant,
                content: prior_assistant.to_owned(),
            },
            ChatMessage::user(current_user),
        ];

        // Oversized multi-byte UTF-8 body + synthetic secret must be bounded <= 6144 and redacted.
        let synthetic_secret = ["sk", "ant-api03-1234567890abcdefghij1234567890"].join("-");
        let oversized = format!("secret={synthetic_secret} {}", "🦀context ".repeat(1_200));

        let injected = attach_rag_context_to_messages(&mut messages, &oversized, MAX_RAG_INJECT_BYTES + 9_999);
        assert!(injected > 0);
        assert!(
            injected <= MAX_RAG_INJECT_BYTES,
            "injected bytes {injected} exceeded hard cap {MAX_RAG_INJECT_BYTES}"
        );

        // Static system prompt and prior turns MUST remain byte-for-byte identical.
        assert_eq!(messages[0].role, ChatRole::System);
        assert_eq!(messages[0].content, static_system);
        assert_eq!(messages[1].content, prior_user);
        assert_eq!(messages[2].content, prior_assistant);

        // Current user message MUST keep original text untouched at head and attach context ONLY at tail.
        let user_tail_msg = &messages[3].content;
        assert!(user_tail_msg.starts_with(current_user));
        let suffix = &user_tail_msg[current_user.len()..];
        assert_eq!(suffix.len(), injected);
        assert!(suffix.starts_with(RAG_TAIL_MARKER_BEGIN));
        assert!(suffix.ends_with(RAG_TAIL_MARKER_END));
        assert!(!suffix.contains(&synthetic_secret));
    }

    #[test]
    fn stage_fails_open_on_missing_index_and_timeout() {
        let prompt = "Refactor the authentication middleware callers in auth.rs";

        // 1. No retriever wired -> unavailable, zero mutation
        let stage_none = DynamicRagStage::default();
        let res_unavail = stage_none.execute(&RagRouteInput::for_prompt(prompt), prompt);
        assert_eq!(res_unavail.prompt, prompt);
        assert_eq!(res_unavail.trace.rag_status, "unavailable");
        assert_eq!(res_unavail.trace.rag_hits, 0);
        assert_eq!(res_unavail.trace.injected_bytes, 0);

        // 2. Retriever reports Unavailable -> fail open cleanly
        let stage_missing = DynamicRagStage::with_static_policy(
            RagPolicyConfig::default(),
            Some(Arc::new(StubRetriever::unavailable())),
        );
        let res_missing = stage_missing.execute(&RagRouteInput::for_prompt(prompt), prompt);
        assert_eq!(res_missing.prompt, prompt);
        assert_eq!(res_missing.trace.rag_status, "unavailable");
        assert_eq!(res_missing.trace.rag_hits, 0);

        // 3. Slow retriever exceeds stage_timeout_ms -> fail open with "timeout"
        let fast_timeout_cfg = RagPolicyConfig {
            stage_timeout_ms: MIN_RAG_STAGE_TIMEOUT_MS,
            ..RagPolicyConfig::default()
        };
        let slow = Arc::new(StubRetriever::delayed(
            Duration::from_millis(250),
            vec![RagHitItem {
                source: "symbol_index".to_owned(),
                path_or_id: "src/auth.rs".to_owned(),
                kind: "symbol".to_owned(),
                score: 2.5,
                snippet: "fn check_auth()".to_owned(),
            }],
        ));
        let stage_timeout = DynamicRagStage::with_static_policy(fast_timeout_cfg, Some(slow));
        let res_timeout = stage_timeout.execute(&RagRouteInput::for_prompt(prompt), prompt);
        assert_eq!(res_timeout.prompt, prompt);
        assert_eq!(res_timeout.trace.rag_status, "timeout");
        assert_eq!(res_timeout.trace.rag_hits, 0);
        assert!(res_timeout.trace.rag_latency_ms <= RAG_STAGE_TIMEOUT_MS);
    }

    #[test]
    fn policy_json_fail_closed_validation_and_atomic_store() {
        let dir = crate::storage::tests::temp_root("fw-dyn-rag-policy");
        let store = RagPolicyStore::new(&dir);

        // Absent file -> defaults cleanly
        let loaded = store.load().expect("default policy");
        assert_eq!(loaded, RagPolicyConfig::default());

        // Reject unknown fields, > 6144 bytes, > 1500ms timeout, invalid project ID, unknown source ID
        let bad_cases = [
            br#"{"schema_version":1,"unknown_key":true}"#.as_slice(),
            br#"{"schema_version":99}"#.as_slice(),
            br#"{"schema_version":1,"max_inject_bytes":8192}"#.as_slice(),
            br#"{"schema_version":1,"stage_timeout_ms":5000}"#.as_slice(),
            br#"{"schema_version":1,"project_overrides":{"../escape":{"enabled":true}}}"#.as_slice(),
            br#"{"schema_version":1,"project_overrides":{"fleet-watch":{"custom_source_ids":["missing"]}}}"#.as_slice(),
            br#"{"schema_version":1,"custom_sources":[{"id":"bad","label":"Bad","engine":"hybrid","endpoint_url":"https://user:pass@example.com/rag"}]}"#.as_slice(),
        ];
        for raw in bad_cases {
            assert!(
                RagPolicyConfig::from_json_bytes(raw).is_err(),
                "expected fail-closed rejection for {}",
                String::from_utf8_lossy(raw)
            );
        }

        // Valid replace persists atomically and reloads identically
        let saved = store
            .replace(
                RagPolicyUpdate {
                    schema_version: Some(DYNAMIC_RAG_POLICY_SCHEMA_VERSION),
                    rag_auto_inject: true,
                    device_tier: DeviceTier::ThinWearable,
                    max_inject_bytes: 2_048,
                    stage_timeout_ms: 800,
                    federated_peer_available: true,
                    mode_defaults: default_mode_defaults(),
                    project_overrides: BTreeMap::new(),
                    custom_sources: Vec::new(),
                    pc_indexing_enabled: None,
                    pc_roots: None,
                    excluded_paths: None,
                    updated_at_ms: Some(1_700_000_000_000),
                },
                1_700_000_000_000,
            )
            .expect("replace valid");
        assert_eq!(store.load().expect("reload"), saved);

        // Corrupt on-disk store fails closed without overwriting
        std::fs::write(store.policy_path(), b"{corrupt").expect("write corrupt");
        assert_eq!(store.load(), Err(RagPolicyError::StoreUnavailable));
        assert_eq!(
            store.replace(
                RagPolicyUpdate {
                    schema_version: None,
                    rag_auto_inject: true,
                    device_tier: DeviceTier::Desktop,
                    max_inject_bytes: MAX_RAG_INJECT_BYTES,
                    stage_timeout_ms: RAG_STAGE_TIMEOUT_MS,
                    federated_peer_available: false,
                    mode_defaults: default_mode_defaults(),
                    project_overrides: BTreeMap::new(),
                    custom_sources: Vec::new(),
                    pc_indexing_enabled: None,
                    pc_roots: None,
                    excluded_paths: None,
                    updated_at_ms: None,
                },
                1_700_000_000_001,
            ),
            Err(RagPolicyError::StoreUnavailable)
        );
    }

    #[test]
    fn composite_local_retriever_queries_real_thread_store() {
        let dir = crate::storage::tests::temp_root("fw-dyn-rag-threads");
        let tstore = ThreadStore::open(&dir).expect("open thread store");
        let now = Utc::now();
        let thread = tstore
            .create_thread(
                NewThread {
                    id: Some("thr-spec".to_owned()),
                    title: "Dynamic RAG UI layout spec".to_owned(),
                    provider: "claude".to_owned(),
                    model: "claude-sonnet-4-5".to_owned(),
                    project_id: Some("fleet-watch".to_owned()),
                },
                now,
            )
            .expect("create thread");
        tstore
            .append_message(
                &thread.id,
                NewMessage {
                    id: Some("msg-1".to_owned()),
                    role: "assistant".to_owned(),
                    content: "Decision: Orbis 3D Trace Orbit renders rag_engine and rag_hits live."
                        .to_owned(),
                    finish_reason: Some("stop".to_owned()),
                    partial: false,
                },
                now,
            )
            .expect("append msg");

        let retriever = Arc::new(CompositeLocalRagRetriever::new().with_thread_state_dir(&dir));
        let stage = DynamicRagStage::with_static_policy(RagPolicyConfig::default(), Some(retriever));
        let prompt = "What did we decide about the Orbis UI layout spec in the earlier thread?";
        let res = stage.execute(
            &RagRouteInput {
                prompt,
                category: Some(CATEGORY_WRITING_COMMS),
                touched_paths: &[],
                project: Some("fleet-watch"),
                mode: Some("default"),
                device_tier_override: None,
                rag_auto_inject_override: None,
                has_inline_file_context: false,
            },
            prompt,
        );
        assert_eq!(res.decision.engine, RagEngineKind::DocThread);
        assert_eq!(res.trace.rag_engine, "doc_thread");
        assert_eq!(res.trace.rag_status, "ok");
        assert_eq!(res.trace.rag_hits, 1);
        assert!(res.prompt.starts_with(prompt));
        assert!(res.prompt.contains(RAG_TAIL_MARKER_BEGIN));
        assert!(res.prompt.contains("Orbis 3D Trace Orbit"));
    }

    #[test]
    fn post_api_prompt_and_adhoc_wire_pre_execution_rag_and_record_prompt_trace() {
        let (exec, recorded) = RecordingExecutor::new();
        let retriever = Arc::new(StubRetriever::with_hits(vec![RagHitItem {
            source: "symbol_index".to_owned(),
            path_or_id: "rust/crates/fw-daemon/src/http.rs".to_owned(),
            kind: "symbol".to_owned(),
            score: 4.2,
            snippet: "pub fn route_with_options_and_services(...)".to_owned(),
        }]));
        let stage = Arc::new(DynamicRagStage::with_static_policy(
            RagPolicyConfig::default(),
            Some(retriever),
        ));
        let web_host = WebHostConfig::new()
            .with_prompt_executor(Arc::new(exec))
            .with_dynamic_rag(stage);

        let status = json!({"meters": {"claude": {"weekly_pct": 10.0, "five_hour_pct": 5.0}}});
        let providers = json!({"providers": [{"id": "claude", "enabled": true}]});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };

        // 1. POST /api/prompt injects RAG at user-turn tail, preserves system prefix in history, and records trace.
        let body = serde_json::to_vec(&json!({
            "prompt": "Fix the clippy warning in route_with_options_and_services",
            "provider": "qwen4",
            "model": "qwen4-local",
            "prompt_id": "trace_rag_1",
            "history": [
                {"role": "system", "content": "STATIC_SYSTEM_PROMPT_V1"}
            ]
        }))
        .expect("serialize");
        let resp = respond_api_prompt(None, &body, &snap, Some(&web_host), Utc::now());
        assert_eq!(resp.status, 200);
        let resp_json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
        assert_eq!(resp_json["rag"]["rag_engine"], "symbol_ast");
        assert_eq!(resp_json["rag"]["rag_hits"], 1);
        assert_eq!(resp_json["rag"]["rag_status"], "ok");

        // Verify system prompt prefix untouched and user prompt has tail injection.
        {
            let calls = recorded.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].history.len(), 1);
            assert_eq!(calls[0].history[0].role, ChatRole::System);
            assert_eq!(calls[0].history[0].content, "STATIC_SYSTEM_PROMPT_V1");
            assert!(
                calls[0]
                    .prompt
                    .starts_with("Fix the clippy warning in route_with_options_and_services")
            );
            assert!(calls[0].prompt.contains(RAG_TAIL_MARKER_BEGIN));
        }

        // Verify PromptTraceStore + GET /api/prompt/trace exposes {rag_engine, rag_hits, rag_latency_ms, rag_status}.
        let trace_resp = respond_prompt_trace(Some("id=trace_rag_1"), Some(&web_host));
        assert_eq!(trace_resp.status, 200);
        let trace_json: serde_json::Value =
            serde_json::from_slice(&trace_resp.body).expect("trace json");
        assert_eq!(trace_json["found"], true);
        assert_eq!(trace_json["rag_engine"], "symbol_ast");
        assert_eq!(trace_json["rag_hits"], 1);
        assert_eq!(trace_json["rag_status"], "ok");
        assert!(trace_json["rag_latency_ms"].is_u64());
        let events = trace_json["events"].as_array().expect("events");
        let rag_ev = events
            .iter()
            .find(|e| e["kind"] == RAG_TRACE_EVENT_KIND)
            .expect("rag trace event");
        assert_eq!(rag_ev["rag_engine"], "symbol_ast");
        assert_eq!(rag_ev["rag_hits"], 1);
        assert_eq!(rag_ev["rag_status"], "ok");

        // 2. Toggle off via rag_auto_inject: false -> zero injection, status = "disabled"
        let body_off = serde_json::to_vec(&json!({
            "prompt": "Fix the clippy warning in route_with_options_and_services",
            "provider": "qwen4",
            "model": "qwen4-local",
            "prompt_id": "trace_rag_off",
            "rag_auto_inject": false
        }))
        .expect("serialize");
        let resp_off = respond_api_prompt(None, &body_off, &snap, Some(&web_host), Utc::now());
        assert_eq!(resp_off.status, 200);
        let off_trace = web_host.prompt_trace_store.snapshot("trace_rag_off", None);
        let off_rag = off_trace.rag.expect("rag record");
        assert_eq!(off_rag.rag_engine, "none");
        assert_eq!(off_rag.rag_hits, 0);
        assert_eq!(off_rag.rag_status, "disabled");
        {
            let calls = recorded.lock().unwrap();
            assert!(calls[1].prompt.starts_with(
                "Fix the clippy warning in route_with_options_and_services"
            ));
            assert!(calls[1].prompt.contains("Fleet Watch workspace"));
            assert!(!calls[1].prompt.contains(RAG_TAIL_MARKER_BEGIN));
        }

        // 3. POST /api/adhoc detached worker also runs pre-execution RAG stage & records trace.
        let adhoc_dir = crate::storage::tests::temp_root("fw-dyn-rag-adhoc");
        let adhoc_store = AdHocStore::new(&adhoc_dir);
        let rec = adhoc_store
            .spawn_detached(
                AdHocCreateRequest {
                    prompt: "Refactor the clippy lint in http.rs".to_owned(),
                    provider: Some("qwen4".to_owned()),
                    model: Some("qwen4-local".to_owned()),
                    effort: None,
                    project: Some("fleet-watch".to_owned()),
                    attachments: Vec::new(),
                    touched_paths: vec!["rust/crates/fw-daemon/src/http.rs".to_owned()],
                    prompt_id: Some("trace_adhoc_rag_1".to_owned()),
                    rag_auto_inject: None,
                    mode: Some("engineer".to_owned()),
                    device_tier: None,
                },
                &snap,
                Some(&web_host),
                None,
                None,
                Utc::now(),
            )
            .expect("spawn adhoc");
        for _ in 0..80 {
            if adhoc_store.get(&rec.id).expect("get").status == AdHocStatus::Completed {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            adhoc_store.get(&rec.id).expect("get").status,
            AdHocStatus::Completed
        );
        let adhoc_trace = web_host
            .prompt_trace_store
            .snapshot("trace_adhoc_rag_1", None);
        let adhoc_rag = adhoc_trace.rag.expect("adhoc rag trace");
        assert_eq!(adhoc_rag.rag_engine, "symbol_ast");
        assert_eq!(adhoc_rag.rag_hits, 1);
        assert_eq!(adhoc_rag.rag_status, "ok");
        {
            let calls = recorded.lock().unwrap();
            assert_eq!(calls.len(), 3);
            assert!(calls[2].prompt.starts_with("Refactor the clippy lint in http.rs"));
            assert!(calls[2].prompt.contains(RAG_TAIL_MARKER_BEGIN));
        }
    }

    #[test]
    fn http_rag_policy_route_reads_validates_and_persists_fail_closed() {
        let dir = crate::storage::tests::temp_root("fw-dyn-rag-http-policy");
        let store = RagPolicyStore::new(&dir);
        let now = Utc::now();

        let make_head = |method: &'static str, body: &'static [u8]| Head {
            tls_group: "unknown",
            secure_cookie: false,
            method,
            path: DYNAMIC_RAG_POLICY_PATH,
            query: None,
            if_none_match: None,
            if_modified_since: None,
            authorization: None,
            cookie: None,
            accept: None,
            accept_encoding: None,
            last_event_id: None,
            content_length: None,
            body_start: 0,
            body,
        };

        let get_head = make_head("GET", &[]);
        let get_resp = respond_rag_policy(&get_head, Some(&store), now);
        assert_eq!(get_resp.status, HTTP_OK);
        let get_json: serde_json::Value = serde_json::from_slice(&get_resp.body).expect("json");
        assert_eq!(get_json["ok"], true);
        assert_eq!(get_json["policy"]["rag_auto_inject"], true);
        assert_eq!(get_json["limits"]["max_inject_bytes"], MAX_RAG_INJECT_BYTES);
        assert_eq!(get_json["limits"]["stage_timeout_ms"], RAG_STAGE_TIMEOUT_MS);

        // Invalid PUT (> MAX_RAG_INJECT_BYTES) rejected fail-closed with 400
        let bad_body = br#"{"rag_auto_inject":true,"max_inject_bytes":99999}"#;
        let bad_put = make_head("PUT", bad_body);
        let bad_resp = respond_rag_policy(&bad_put, Some(&store), now);
        assert_eq!(bad_resp.status, HTTP_BAD_REQUEST);

        // Valid PUT updates and persists atomically
        let ok_body = serde_json::to_vec(&json!({
            "rag_auto_inject": false,
            "device_tier": "thin_wearable",
            "max_inject_bytes": 2048,
            "stage_timeout_ms": 900,
            "federated_peer_available": true,
        }))
        .expect("serialize");
        let ok_put = Head {
            body: &ok_body,
            ..make_head("PUT", &[])
        };
        let ok_resp = respond_rag_policy(&ok_put, Some(&store), now);
        assert_eq!(ok_resp.status, HTTP_OK);
        let reloaded = store.load().expect("reload");
        assert!(!reloaded.rag_auto_inject);
        assert_eq!(reloaded.device_tier, DeviceTier::ThinWearable);
        assert_eq!(reloaded.max_inject_bytes, 2_048);
        assert_eq!(reloaded.stage_timeout_ms, 900);
        assert!(reloaded.federated_peer_available);
        assert!(!reloaded.pc_indexing_enabled);

        let invalid = make_head("PUT", br#"{"pc_roots":["relative/path"]}"#);
        assert_eq!(respond_rag_policy(&invalid, Some(&store), now).status, HTTP_BAD_REQUEST);

        let root = dir.to_str().unwrap();
        let exclusion = dir.join("private");
        let body = serde_json::to_vec(&json!({
            "pc_indexing_enabled": true,
            "pc_roots": [root],
            "excluded_paths": [exclusion],
        })).unwrap();
        let put = Head {
            method: "PUT",
            body: &body,
            ..get_head
        };
        assert_eq!(respond_rag_policy(&put, Some(&store), now).status, HTTP_OK);
        // An older caller omitting the new settings must not reset them.
        assert_eq!(respond_rag_policy(&ok_put, Some(&store), now).status, HTTP_OK);
        let saved = store.load().unwrap();
        assert!(saved.pc_indexing_enabled);
        assert_eq!(saved.pc_roots, [root]);
        assert_eq!(saved.excluded_paths, [exclusion.to_str().unwrap()]);
    }

    #[test]
    fn dynamic_rag_stage_injects_context_from_local_rag_backend_sqlite() {
        use crate::live_routes::LocalRagBackend;
        use std::process::Command;

        let dir = crate::storage::tests::temp_root("fw-dyn-rag-local-sqlite");
        let symbols_db = dir.join("symbols.sqlite3");
        let py = if cfg!(windows) { "python" } else { "python3" };
        let setup_status = Command::new(py)
            .args([
                "-I",
                "-X",
                "utf8",
                "-c",
                r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
c.execute("CREATE TABLE files(repo TEXT, file TEXT, language TEXT, size INTEGER)")
c.execute("CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT, kind TEXT, start_line INTEGER, end_line INTEGER, signature TEXT, doc_summary TEXT)")
c.execute("CREATE VIRTUAL TABLE symbols_fts USING fts5(name, signature, doc_summary, path)")
c.execute("INSERT INTO files VALUES ('fleet-watch', 'src/auth_guard.rs', 'rust', 6400)")
c.execute("INSERT INTO symbols VALUES (1, 'fleet-watch', 'src/auth_guard.rs', 'verify_bearer_guard', 'fn', 12, 48, 'pub fn verify_bearer_guard()', 'Validate bearer token header')")
c.execute("INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path) VALUES (1, 'verify_bearer_guard', 'pub fn verify_bearer_guard()', 'Validate bearer token header', 'src/auth_guard.rs')")
c.commit()
c.close()
"#,
            ])
            .arg(symbols_db.as_os_str())
            .status()
            .expect("spawn python fixture builder");
        assert!(setup_status.success(), "python fixture setup failed");

        let backend = Arc::new(LocalRagBackend::new(&symbols_db));
        let retriever = Arc::new(CompositeLocalRagRetriever::new().with_rag_backend(backend));
        let stage = DynamicRagStage::with_static_policy(RagPolicyConfig::default(), Some(retriever));

        // 1. Matching code prompt injects tail context (`rag_status = "ok"`, not `"unavailable"`).
        let prompt = "Refactor verify_bearer_guard callers in src/auth_guard.rs";
        let res = stage.execute(&RagRouteInput::for_prompt(prompt), prompt);
        assert_eq!(res.decision.engine, RagEngineKind::SymbolAst);
        assert_eq!(res.trace.rag_status, "ok");
        assert_ne!(res.trace.rag_status, "unavailable");
        assert!(res.trace.rag_hits >= 1);
        assert!(res.trace.injected_bytes > 0);
        assert!(res.prompt.starts_with(prompt));
        assert!(res.prompt.contains(RAG_TAIL_MARKER_BEGIN));
        assert!(res.prompt.contains("src/auth_guard.rs"));

        // 2. Non-matching prompt reports "empty" without injection.
        let miss_prompt = "Refactor nonexistent_zebra_module callers in zebra.rs";
        let miss = stage.execute(&RagRouteInput::for_prompt(miss_prompt), miss_prompt);
        assert_eq!(miss.trace.rag_status, "empty");
        assert_eq!(miss.trace.rag_hits, 0);
        assert_eq!(miss.trace.injected_bytes, 0);
        assert_eq!(miss.prompt, miss_prompt);

        // 3. Corrupt/missing DB fails open with rag_status="unavailable".
        let corrupt_db = dir.join("corrupt.sqlite3");
        std::fs::write(&corrupt_db, b"corrupt-sqlite").unwrap();
        let corrupt_retriever = Arc::new(
            CompositeLocalRagRetriever::new().with_rag_backend(Arc::new(LocalRagBackend::new(&corrupt_db))),
        );
        let corrupt_stage =
            DynamicRagStage::with_static_policy(RagPolicyConfig::default(), Some(corrupt_retriever));
        let corrupt_res = corrupt_stage.execute(&RagRouteInput::for_prompt(prompt), prompt);
        assert_eq!(corrupt_res.trace.rag_status, "unavailable");
        assert_eq!(corrupt_res.trace.rag_hits, 0);
        assert_eq!(corrupt_res.trace.injected_bytes, 0);
        assert_eq!(corrupt_res.prompt, prompt);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_conversation_and_trivial_prompts_skip_rag_with_or_without_project() {
        let router = DynamicRagRouter::default();
        let prompts = [
            "Make this convo copy and pastable",
            "copy and paste this",
            "summarize this",
            "summarize this convo",
            "thanks",
            "yes",
            "ok",
            "clean this up",
            "rewrite this",
        ];
        for prompt in prompts {
            let auto_cat = crate::auto_policy::AutoPolicy::default()
                .classify_prompt(prompt, &[])
                .suggested_category;
            for project in [Some("fleet-watch"), None] {
                for category in [None, Some(auto_cat.as_str())] {
                    for mode in [Some("default"), Some("vibe"), Some("engineer")] {
                        let decision = router.route(&RagRouteInput {
                            prompt,
                            category,
                            touched_paths: &[],
                            project,
                            mode,
                            device_tier_override: None,
                            rag_auto_inject_override: None,
                            has_inline_file_context: false,
                        });
                        assert_eq!(
                            decision.engine,
                            RagEngineKind::None,
                            "expected skip for prompt={prompt:?} project={project:?} category={category:?} mode={mode:?}, got {:?}",
                            decision
                        );
                        assert_eq!(decision.token_budget, 0);
                        assert_eq!(decision.max_inject_bytes, 0);
                        assert_eq!(decision.max_hits, 0);
                    }
                }
            }
        }
    }

    #[test]
    fn explicit_recall_runs_rag_with_real_topic_and_skips_when_topicless() {
        let router = DynamicRagRouter::default();

        // Explicit recall with a real topic runs RAG both with and without project.
        for project in [Some("fleet-watch"), None] {
            let d_recall = router.route(&RagRouteInput {
                prompt: "recall how auth middleware works",
                category: Some(CATEGORY_GENERAL_CHAT),
                touched_paths: &[],
                project,
                mode: Some("default"),
                device_tier_override: None,
                rag_auto_inject_override: None,
                has_inline_file_context: false,
            });
            assert_eq!(d_recall.engine, RagEngineKind::Hybrid);
            assert_eq!(d_recall.reason, "task_recall_hybrid");
            assert!(d_recall.max_inject_bytes > 0);
        }

        // Bare recall without any substantive topic skips RAG cleanly.
        for bare in ["recall this", "remember this convo"] {
            for project in [Some("fleet-watch"), None] {
                let d_bare = router.route(&RagRouteInput {
                    prompt: bare,
                    category: Some(CATEGORY_GENERAL_CHAT),
                    touched_paths: &[],
                    project,
                    mode: Some("default"),
                    device_tier_override: None,
                    rag_auto_inject_override: None,
                    has_inline_file_context: false,
                });
                assert_eq!(
                    d_bare.engine,
                    RagEngineKind::None,
                    "expected skip for bare={bare:?} project={project:?}"
                );
            }
        }

        // Real domain queries in a project still run RAG.
        let d_rust = router.route(&RagRouteInput {
            prompt: "rust daemon tailscale",
            category: Some(CATEGORY_GENERAL_CHAT),
            touched_paths: &[],
            project: Some("fleet-watch"),
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_rust.engine, RagEngineKind::SymbolAst);

        let d_orbit = router.route(&RagRouteInput {
            prompt: "orbit visualizer",
            category: Some(CATEGORY_GENERAL_CHAT),
            touched_paths: &[],
            project: Some("fleet-watch"),
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        });
        assert_eq!(d_orbit.engine, RagEngineKind::Hybrid);
    }

    #[test]
    fn stage_copy_pastable_injects_zero_threads_while_domain_recall_stays_precise() {
        let dir = crate::storage::tests::temp_root("fw-dyn-rag-noise-gate");
        let tstore = ThreadStore::open(&dir).expect("open thread store");
        let now = Utc::now();

        for (id, title, content) in [
            (
                "thr-xreal",
                "Make Xreal glasses USB vendor ID detector",
                "Xreal glasses USB vendor ID 0x3318 enumeration on Windows.",
            ),
            (
                "thr-loops",
                "Make all Improvement Loops autonomous",
                "Improvement Loops run nightly against Rust performance and UI guide.",
            ),
            (
                "thr-orbit",
                "Make Orbis Orbit 3D trace visualizer",
                "Orbit visualizer renders live prompt trace spans and rag_hits.",
            ),
            (
                "thr-webview",
                "Make Stage-1 webview UI panels responsive",
                "Stage-1 webview UI uses dark theme layout tokens.",
            ),
            (
                "thr-tailscale",
                "Make native Rust daemon Tailscale bridge",
                "Rust daemon Tailscale bridge enforces loopback and peer auth.",
            ),
        ] {
            let thread = tstore
                .create_thread(
                    NewThread {
                        id: Some(id.to_owned()),
                        title: title.to_owned(),
                        provider: "claude".to_owned(),
                        model: "claude-sonnet-4-5".to_owned(),
                        project_id: Some("fleet-watch".to_owned()),
                    },
                    now,
                )
                .expect("create thread");
            tstore
                .append_message(
                    &thread.id,
                    NewMessage {
                        id: Some(format!("msg-{id}")),
                        role: "assistant".to_owned(),
                        content: content.to_owned(),
                        finish_reason: Some("stop".to_owned()),
                        partial: false,
                    },
                    now,
                )
                .expect("append msg");
        }

        let retriever = Arc::new(CompositeLocalRagRetriever::new().with_thread_state_dir(&dir));
        let stage = DynamicRagStage::with_static_policy(RagPolicyConfig::default(), Some(retriever));

        // 1. Exact live founder prompt injects ZERO threads both with project and without project.
        let meta_prompt = "Make this convo copy and pastable";
        for project in [Some("fleet-watch"), None] {
            let res = stage.execute(
                &RagRouteInput {
                    prompt: meta_prompt,
                    category: Some(CATEGORY_GENERAL_CHAT),
                    touched_paths: &[],
                    project,
                    mode: Some("default"),
                    device_tier_override: None,
                    rag_auto_inject_override: None,
                    has_inline_file_context: false,
                },
                meta_prompt,
            );
            assert_eq!(res.decision.engine, RagEngineKind::None);
            assert_eq!(res.trace.rag_status, "skipped");
            assert_eq!(res.trace.rag_hits, 0);
            assert_eq!(res.trace.injected_bytes, 0);
            assert_eq!(res.prompt, meta_prompt);
            assert!(!res.prompt.contains(RAG_TAIL_MARKER_BEGIN));
        }

        // 2. Real domain recall query injects only the matching Orbit visualizer thread.
        let orbit_prompt = "recall how orbit visualizer works";
        let orbit_res = stage.execute(
            &RagRouteInput {
                prompt: orbit_prompt,
                category: Some(CATEGORY_GENERAL_CHAT),
                touched_paths: &[],
                project: Some("fleet-watch"),
                mode: Some("default"),
                device_tier_override: None,
                rag_auto_inject_override: None,
                has_inline_file_context: false,
            },
            orbit_prompt,
        );
        assert_eq!(orbit_res.decision.engine, RagEngineKind::Hybrid);
        assert_eq!(orbit_res.trace.rag_status, "ok");
        assert_eq!(orbit_res.trace.rag_hits, 1);
        assert!(orbit_res.prompt.contains("Orbit visualizer renders live prompt trace spans"));
        assert!(!orbit_res.prompt.contains("Xreal"));
        assert!(!orbit_res.prompt.contains("Improvement Loops"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
