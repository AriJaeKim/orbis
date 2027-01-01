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

use std::time::Instant;

pub(crate) mod cancel;
pub mod intent;
mod local;
mod policy;
mod receipt;
mod retrieval;
mod routing;
mod stage;
mod store;
pub mod symbols_rank;
mod tail;
pub mod tokenize;

pub use intent::{
    FusionProfile, FusionStrategy, QueryIntent, classify_query_intent, fuse_convex,
    fuse_for_query, fuse_hybrid, fuse_rrf_weighted,
};
pub use local::CompositeLocalRagRetriever;
pub use tokenize::extract_query_terms;
pub use policy::{
    CustomRagSource, DeviceTier, ModeRagDefaults, ProjectRagOverride, RagEngineKind,
    RagPolicyConfig, RagPolicyError, RagPolicyUpdate, RagUiMode, default_mode_defaults,
};
pub(crate) use policy::{validate_label, validate_rag_project_id, validate_slug_id};
pub use receipt::{ProjectScope, RetrievalReceipt};
pub use retrieval::{
    CompactQuery, RagHitItem, RagRetrievalOutcome, RagRetriever, RagStageTimings,
    RagVectorProvider, VectorFallbackReason, VectorMode, VectorSearch,
};
pub(crate) use routing::{has_workspace_cue, is_repo_link};
pub use routing::{DynamicRagRouter, RagRouteDecision, RagRouteInput};
pub use stage::{DynamicRagStage, RagStageResult, RagStageStatus, RagTraceRecord};
pub use store::RagPolicyStore;
pub(crate) use store::respond_rag_policy;
pub use tail::{
    attach_rag_context_to_messages, attach_rag_context_to_user_tail, truncate_utf8_bytes,
};

/// Canonical v1 route path for reading and updating the Dynamic RAG policy.
pub const DYNAMIC_RAG_POLICY_PATH: &str = "/v1/rag/policy";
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
/// Complete first-turn pointer block, including delimiters, nonce and indentation.
pub const TURN_ONE_MAX_INJECT_BYTES: usize = 1_536;
/// Minimum configurable byte budget for RAG injection.
pub const MIN_RAG_INJECT_BYTES: usize = 256;
/// Hard upper bound on pre-execution RAG stage wall-clock timeout (1500 ms).
pub const RAG_STAGE_TIMEOUT_MS: u64 = 1_500;
/// Minimum configurable RAG stage timeout (50 ms).
pub const MIN_RAG_STAGE_TIMEOUT_MS: u64 = 50;
/// Normal vector budget for query embedding, shard scan and preview lookup.
pub const VECTOR_STAGE_TIMEOUT_MS: u64 = 250;
/// Permit re-verifying weights and rebuilding an evicted local session,
/// still bounded by the remaining caller and overall RAG deadlines.
pub(crate) const VECTOR_RELOAD_ALLOWANCE_MS: u64 = 1_000;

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

const RAG_STAGE_WORKER_THREAD_NAME: &str = "fw-rag-stage";
const ZERO_SCORE: f64 = 0.0;

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
