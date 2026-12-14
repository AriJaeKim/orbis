use super::{
    DESKTOP_TOKEN_BUDGET, DYNAMIC_RAG_POLICY_SCHEMA_VERSION, MAX_CUSTOM_SOURCES,
    MAX_PROJECT_OVERRIDES, MAX_RAG_HITS_PER_STAGE, MAX_RAG_INJECT_BYTES, MAX_RAG_POLICY_FILE_BYTES,
    MAX_SOURCE_ID_LEN, MAX_SOURCE_LABEL_LEN, MAX_TOKEN_BUDGET, MIN_RAG_INJECT_BYTES,
    MIN_RAG_STAGE_TIMEOUT_MS, MIN_TOKEN_BUDGET, RAG_STAGE_TIMEOUT_MS, THIN_DEVICE_MAX_HITS,
    THIN_WEARABLE_TOKEN_BUDGET, VIBE_MAX_INJECT_BYTES, VIBE_TOKEN_BUDGET,
};
use crate::{
    feature_requests::validate_project_id, modular_choices::validate_external_rag_url, personal_rag,
};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

fn default_true() -> bool {
    true
}

fn default_max_inject_bytes() -> usize {
    MAX_RAG_INJECT_BYTES
}

fn default_stage_timeout_ms() -> u64 {
    RAG_STAGE_TIMEOUT_MS
}

/// Retrieval engine selected by [`DynamicRagRouter`](super::DynamicRagRouter).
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
            return Err(RagPolicyError::InvalidInput(
                "invalid_mode_max_inject_bytes",
            ));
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

/// Editable, custom-creatable JSON policy controlling [`DynamicRagRouter`](super::DynamicRagRouter).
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
    /// Local sync tombstones. Removed private paths must never be echoed by the API.
    #[serde(default, skip_serializing)]
    pub withdrawn_roots: Vec<String>,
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
            withdrawn_roots: Vec::new(),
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
        if !self
            .withdrawn_roots
            .iter()
            .all(|root| personal_rag::valid_path(root))
        {
            return Err(RagPolicyError::InvalidInput("invalid_pc_path"));
        }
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

/// Fail-closed errors from [`RagPolicyConfig`] validation or [`RagPolicyStore`](super::RagPolicyStore) persistence.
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
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
}

pub(crate) fn validate_label(label: &str) -> bool {
    let trimmed = label.trim();
    !trimmed.is_empty()
        && label.len() <= MAX_SOURCE_LABEL_LEN
        && !label.bytes().any(|b| b.is_ascii_control())
}
