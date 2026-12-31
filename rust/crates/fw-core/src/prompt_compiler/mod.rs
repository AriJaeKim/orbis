//! Deterministic 5-band prefix-stable prompt compiler for Orbis.
//!
//! Enforces strict Static -> Frozen -> Semi-Stable -> Dynamic -> Volatile band ordering
//! so KV-cache prefixes (Bands 0–1) stay 100% byte-identical across git commits, branch
//! switches, routine preference mutations, and observational memory updates:
//!
//! - **Band 0 (`StaticCore`)**: Immutable system identity, safety/protocol rules, and
//!   lexicographically canonicalized tool schemas.
//! - **Band 1 (`FrozenContext`)**: Session-frozen project rules and redacted architecture
//!   summary (zero `git HEAD`, `branch`, `routine` prefs, or `observation_digest`).
//! - **Band 2 (`SemiStableContext`)**: Session-pinned Coach lessons and semi-stable repo/memory
//!   items, sorted canonically (`stable_key ASC`) with hard token caps.
//! - **Band 3 (`DynamicEvidence`)**: Append-only conversation history (with chunked hysteresis
//!   eviction) plus U-curve ordered dynamic RAG retrieved evidence.
//! - **Band 4 (`VolatileTurn`)**: Raw user prompt head plus volatile turn tail (`git` delta,
//!   active `routine` preferences, observational memory digest, steers, attachments).
#![forbid(unsafe_code)]

pub mod canonical;
pub mod packing;

use crate::cache_warming::divergence::{
    CacheDivergence, DivergenceReason, PieceKind, PromptPiece, PromptSnapshot, compare_snapshots,
};
use crate::redact::scrub_for_export;
use canonical::{
    ContentClass, band_digest, canonical_json_string, common_prefix_bytes, digest_hex,
    estimate_tokens, truncate_utf8_bytes,
};
use packing::{
    EmitOrder, HistoryTurn, PackItem, pack_items, prune_history_hysteresis_from,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Default hysteresis trigger percentage for Band 3 history eviction.
pub const DEFAULT_HISTORY_HIGH_WATERMARK_PCT: u8 = 85;
/// Default hysteresis re-arm target percentage for Band 3 history eviction.
pub const DEFAULT_HISTORY_LOW_WATERMARK_PCT: u8 = 60;
/// Default number of most-recent turns protected from chunked eviction.
pub const DEFAULT_RECENT_PROTECTED_TURNS: usize = 4;

/// Ordered prompt compiler bands from most-immutable (Band 0) to most-volatile (Band 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BandKind {
    /// Band 0: Immutable system identity, protocol rules, and canonicalized tool schemas.
    StaticCore,
    /// Band 1: Session-frozen project rules & architecture summary (no volatile git/prefs).
    FrozenContext,
    /// Band 2: Semi-stable repo/memory summaries and session-pinned Coach lessons.
    SemiStableContext,
    /// Band 3: Append-only history (hysteresis pruned) and U-curve ordered retrieved evidence.
    DynamicEvidence,
    /// Band 4: Volatile user turn, git HEAD/branch delta, routine prefs, observation digest.
    VolatileTurn,
}

impl BandKind {
    pub const ALL: [Self; 5] = [
        Self::StaticCore,
        Self::FrozenContext,
        Self::SemiStableContext,
        Self::DynamicEvidence,
        Self::VolatileTurn,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::StaticCore => "band0_static_core",
            Self::FrozenContext => "band1_frozen_context",
            Self::SemiStableContext => "band2_semi_stable",
            Self::DynamicEvidence => "band3_dynamic_evidence",
            Self::VolatileTurn => "band4_volatile_turn",
        }
    }

    pub fn piece_kind(self) -> PieceKind {
        match self {
            Self::StaticCore => PieceKind::System,
            Self::FrozenContext | Self::SemiStableContext => PieceKind::Context,
            Self::DynamicEvidence => PieceKind::HistoryPrefix,
            Self::VolatileTurn => PieceKind::MessageIndex,
        }
    }

    pub fn is_prefix_locked(self) -> bool {
        matches!(self, Self::StaticCore | Self::FrozenContext)
    }
}

/// Preset band token budgets by Orbis agent audience.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompilerProfile {
    Orchestrator,
    Delegate,
    Local,
}

/// Hard per-band token budgets enforced during compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BandBudgets {
    pub static_core: u32,
    pub frozen_context: u32,
    pub semi_stable: u32,
    pub dynamic_evidence: u32,
    pub volatile_turn: u32,
}

impl BandBudgets {
    pub fn for_profile(profile: CompilerProfile) -> Self {
        match profile {
            CompilerProfile::Orchestrator => Self {
                static_core: 4_096,
                frozen_context: 2_048,
                semi_stable: 1_024,
                dynamic_evidence: 16_384,
                volatile_turn: 4_096,
            },
            CompilerProfile::Delegate => Self {
                static_core: 2_560,
                frozen_context: 1_536,
                semi_stable: 768,
                dynamic_evidence: 12_288,
                volatile_turn: 3_072,
            },
            CompilerProfile::Local => Self {
                static_core: 1_024,
                frozen_context: 512,
                semi_stable: 384,
                dynamic_evidence: 4_096,
                volatile_turn: 2_048,
            },
        }
    }

    pub fn for_band(self, kind: BandKind) -> u32 {
        match kind {
            BandKind::StaticCore => self.static_core,
            BandKind::FrozenContext => self.frozen_context,
            BandKind::SemiStableContext => self.semi_stable,
            BandKind::DynamicEvidence => self.dynamic_evidence,
            BandKind::VolatileTurn => self.volatile_turn,
        }
    }
}

/// Input specification for one compiled turn.
#[derive(Debug, Clone, Default)]
pub struct PromptCompilerInput {
    pub provider: String,
    pub model: String,
    /// Band 0: Immutable system identity & protocol instructions.
    pub system_core: String,
    /// Band 0: Eager tool schemas (canonicalized & sorted by name before hashing).
    pub tool_schemas: Vec<Value>,
    /// Band 1: Session-frozen project rules and redacted architecture summary.
    pub frozen_project_id: Option<String>,
    pub frozen_repo: Option<String>,
    pub frozen_rules: String,
    pub frozen_architecture: Option<String>,
    /// Band 2: Semi-stable session-pinned lessons & repo memory items.
    pub semi_stable_items: Vec<PackItem>,
    pub max_semi_stable_items: Option<usize>,
    /// Band 3: Conversation history turns + dynamic retrieved RAG evidence.
    pub history: Vec<HistoryTurn>,
    /// Optional cut watermark returned by the previous turn's `CompiledPrompt::history_cut_index`.
    pub history_cut_index: usize,
    pub retrieved_evidence: Vec<PackItem>,
    pub max_evidence_items: Option<usize>,
    /// Band 4: Raw user prompt + volatile turn metadata (git HEAD/branch, routine prefs, observation digest).
    pub user_prompt: String,
    pub volatile_metadata: BTreeMap<String, String>,
    pub volatile_notes: Vec<String>,
}

/// Compiled output and receipt for a single band.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompiledBand {
    pub band: BandKind,
    pub text: String,
    pub sha256_hex: String,
    pub bytes: usize,
    pub tokens: u32,
    pub budget_tokens: u32,
    pub dropped_items: u16,
    pub dropped_reason: Option<&'static str>,
}

/// Warning emitted when a prefix-locked band (Band 0 or Band 1) mutates on the same route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CacheBreakWarning {
    pub band: BandKind,
    pub reason: &'static str,
}

/// Cross-turn comparison metrics between two compiled prompts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnPrefixReport {
    pub divergence: CacheDivergence,
    pub prefix_bytes_matched: usize,
    pub previous_bytes: usize,
    pub prefix_ratio: f64,
    pub band0_unchanged: bool,
    pub band1_unchanged: bool,
    pub warnings: Vec<CacheBreakWarning>,
}

/// Complete compiled prompt across all 5 bands with deterministic digests and snapshot.
#[derive(Debug, Clone)]
pub struct CompiledPrompt {
    pub bands: [CompiledBand; 5],
    pub rendered: String,
    pub snapshot: PromptSnapshot,
    pub total_tokens: u32,
    /// Updated hysteresis cut watermark to pass into the next turn's `history_cut_index`.
    pub history_cut_index: usize,
}

impl CompiledPrompt {
    pub fn band(&self, kind: BandKind) -> &CompiledBand {
        &self.bands[kind as usize]
    }
}

/// Deterministic 5-band prompt compiler.
#[derive(Debug, Clone, Copy)]
pub struct PromptCompiler {
    pub budgets: BandBudgets,
    pub history_high_watermark_pct: u8,
    pub history_low_watermark_pct: u8,
    pub recent_protected_turns: usize,
}

impl PromptCompiler {
    pub fn for_profile(profile: CompilerProfile) -> Self {
        Self {
            budgets: BandBudgets::for_profile(profile),
            history_high_watermark_pct: DEFAULT_HISTORY_HIGH_WATERMARK_PCT,
            history_low_watermark_pct: DEFAULT_HISTORY_LOW_WATERMARK_PCT,
            recent_protected_turns: DEFAULT_RECENT_PROTECTED_TURNS,
        }
    }

    /// Compile `input` into 5 deterministic, secret-scrubbed, budget-enforced bands.
    pub fn compile(&self, input: &PromptCompilerInput) -> CompiledPrompt {
        let (band0, sys_piece_text, tools_piece_json) = self.compile_band0(input);
        let band1 = self.compile_band1(input);
        let band2 = self.compile_band2(input);
        let (band3, history_cut_index) = self.compile_band3(input);
        let band4 = self.compile_band4(input);

        let bands = [band0, band1, band2, band3, band4];
        let mut rendered = String::new();
        let mut pieces = Vec::with_capacity(6);
        let mut total_tokens = 0u32;

        for band in &bands {
            total_tokens = total_tokens.saturating_add(band.tokens);
            if !band.text.is_empty() {
                if !rendered.is_empty() {
                    rendered.push_str("\n\n");
                }
                rendered.push_str(&band.text);
            }
            if band.band == BandKind::StaticCore && !tools_piece_json.is_empty() {
                // Split Band 0 into distinct System and Tools snapshot pieces without double-counting tokens.
                let tool_tokens =
                    estimate_tokens(&tools_piece_json, ContentClass::JsonSchema).min(band.tokens);
                let sys_tokens = band.tokens.saturating_sub(tool_tokens);
                pieces.push(PromptPiece::new(
                    PieceKind::System,
                    "system",
                    &sys_piece_text,
                    u64::from(sys_tokens),
                ));
                pieces.push(PromptPiece::new(
                    PieceKind::Tools,
                    "tools",
                    &tools_piece_json,
                    u64::from(tool_tokens),
                ));
                continue;
            }
            let role = match band.band {
                BandKind::StaticCore | BandKind::FrozenContext | BandKind::SemiStableContext => {
                    "system"
                }
                BandKind::DynamicEvidence => "history",
                BandKind::VolatileTurn => "user",
            };
            pieces.push(PromptPiece::new(
                band.band.piece_kind(),
                role,
                &band.text,
                u64::from(band.tokens),
            ));
        }

        let snapshot = PromptSnapshot::new(&input.provider, &input.model, pieces);
        CompiledPrompt {
            bands,
            rendered,
            snapshot,
            total_tokens,
            history_cut_index,
        }
    }

    /// Compare a newly compiled prompt against the previous turn on the same thread.
    pub fn compare_turns(
        previous: &CompiledPrompt,
        current: &CompiledPrompt,
    ) -> TurnPrefixReport {
        let divergence = compare_snapshots(Some(&previous.snapshot), &current.snapshot);
        let prefix_bytes_matched = common_prefix_bytes(&previous.rendered, &current.rendered);
        let previous_bytes = previous.rendered.len();
        let prefix_ratio = if previous_bytes == 0 {
            1.0
        } else {
            prefix_bytes_matched as f64 / previous_bytes as f64
        };
        let band0_unchanged =
            previous.band(BandKind::StaticCore).sha256_hex == current.band(BandKind::StaticCore).sha256_hex;
        let band1_unchanged =
            previous.band(BandKind::FrozenContext).sha256_hex == current.band(BandKind::FrozenContext).sha256_hex;

        let mut warnings = Vec::new();
        if divergence.divergence_reason != DivergenceReason::RouteChanged {
            if !band0_unchanged {
                warnings.push(CacheBreakWarning {
                    band: BandKind::StaticCore,
                    reason: "static_core_mutated",
                });
            }
            if !band1_unchanged {
                warnings.push(CacheBreakWarning {
                    band: BandKind::FrozenContext,
                    reason: "frozen_context_mutated",
                });
            }
        }

        TurnPrefixReport {
            divergence,
            prefix_bytes_matched,
            previous_bytes,
            prefix_ratio,
            band0_unchanged,
            band1_unchanged,
            warnings,
        }
    }

    fn compile_band0(&self, input: &PromptCompilerInput) -> (CompiledBand, String, String) {
        let mut parts = Vec::new();
        let sys = scrub_for_export(input.system_core.trim(), None);
        if !sys.is_empty() {
            parts.push(sys.clone());
        }
        let tools_json = if input.tool_schemas.is_empty() {
            String::new()
        } else {
            let rendered_tools = render_canonical_tools(&input.tool_schemas);
            parts.push(format!("Tools: {rendered_tools}"));
            rendered_tools
        };
        let raw = parts.join("\n");
        let class = if tools_json.is_empty() {
            ContentClass::Prose
        } else {
            ContentClass::JsonSchema
        };
        let band = finalize_band(
            BandKind::StaticCore,
            raw,
            self.budgets.static_core,
            class,
            0,
            None,
        );
        (band, sys, tools_json)
    }

    fn compile_band1(&self, input: &PromptCompilerInput) -> CompiledBand {
        let mut lines = Vec::new();
        if input.frozen_project_id.is_some() || input.frozen_repo.is_some() {
            let header = serde_json::json!({
                "project_id": input.frozen_project_id,
                "repo": input.frozen_repo,
            });
            lines.push(format!("Project: {}", canonical_json_string(&header)));
        }
        let rules = scrub_for_export(input.frozen_rules.trim(), None);
        if !rules.is_empty() {
            lines.push(rules);
        }
        if let Some(arch) = input
            .frozen_architecture
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            lines.push(format!("Architecture: {}", scrub_for_export(arch, None)));
        }
        finalize_band(
            BandKind::FrozenContext,
            lines.join("\n"),
            self.budgets.frozen_context,
            ContentClass::Prose,
            0,
            None,
        )
    }

    fn compile_band2(&self, input: &PromptCompilerInput) -> CompiledBand {
        let scrubbed: Vec<PackItem> = input
            .semi_stable_items
            .iter()
            .map(|item| PackItem {
                stable_key: item.stable_key.clone(),
                text: scrub_for_export(&item.text, None),
                score: item.score,
                tokens: item.tokens,
            })
            .collect();
        let selection = pack_items(
            &scrubbed,
            self.budgets.semi_stable,
            input.max_semi_stable_items,
            ContentClass::Prose,
            EmitOrder::StableKeyAsc,
        );
        let text = selection
            .items
            .iter()
            .map(|item| format!("- [{}] {}", item.stable_key, item.text))
            .collect::<Vec<_>>()
            .join("\n");
        finalize_band(
            BandKind::SemiStableContext,
            text,
            self.budgets.semi_stable,
            ContentClass::Prose,
            selection.dropped_count,
            selection.dropped_reason,
        )
    }

    fn compile_band3(&self, input: &PromptCompilerInput) -> (CompiledBand, usize) {
        // Reserve up to 35% of Band 3 for dynamic retrieved evidence when present;
        // remaining budget belongs to append-only hysteresis-pruned history.
        let evidence_cap = if input.retrieved_evidence.is_empty() {
            0
        } else {
            (self.budgets.dynamic_evidence * 35 / 100).max(128)
        };
        let history_budget = self.budgets.dynamic_evidence.saturating_sub(evidence_cap);
        let scrubbed_history: Vec<HistoryTurn> = input
            .history
            .iter()
            .map(|turn| HistoryTurn {
                role: turn.role.clone(),
                content: scrub_for_export(&turn.content, None),
                protected: turn.protected,
            })
            .collect();
        let pruned = prune_history_hysteresis_from(
            &scrubbed_history,
            input.history_cut_index,
            history_budget,
            self.history_high_watermark_pct,
            self.history_low_watermark_pct,
            self.recent_protected_turns,
        );

        let evidence_budget = self
            .budgets
            .dynamic_evidence
            .saturating_sub(pruned.total_tokens);
        let scrubbed_evidence: Vec<PackItem> = input
            .retrieved_evidence
            .iter()
            .map(|item| PackItem {
                stable_key: item.stable_key.clone(),
                text: scrub_for_export(&item.text, None),
                score: item.score,
                tokens: item.tokens,
            })
            .collect();
        let evidence = pack_items(
            &scrubbed_evidence,
            evidence_budget,
            input.max_evidence_items,
            ContentClass::Code,
            EmitOrder::UCurve,
        );

        let mut blocks = Vec::new();
        for turn in &pruned.turns {
            blocks.push(format!("{}: {}", turn.role, turn.content));
        }
        if !evidence.items.is_empty() {
            let ev_lines: Vec<String> = evidence
                .items
                .iter()
                .map(|item| format!("[{}] {}", item.stable_key, item.text))
                .collect();
            blocks.push(format!("Retrieved Evidence:\n{}", ev_lines.join("\n")));
        }

        let dropped = u16::try_from(pruned.dropped_turns)
            .unwrap_or(u16::MAX)
            .saturating_add(evidence.dropped_count);
        let reason = if pruned.watermark_triggered {
            Some("hysteresis_history_eviction")
        } else {
            evidence.dropped_reason
        };
        let band = finalize_band(
            BandKind::DynamicEvidence,
            blocks.join("\n"),
            self.budgets.dynamic_evidence,
            ContentClass::Mixed,
            dropped,
            reason,
        );
        (band, pruned.cut_index)
    }

    fn compile_band4(&self, input: &PromptCompilerInput) -> CompiledBand {
        let mut parts = Vec::new();
        let prompt = scrub_for_export(input.user_prompt.trim(), None);
        if !prompt.is_empty() {
            parts.push(prompt);
        }
        if !input.volatile_metadata.is_empty() {
            let mut map = serde_json::Map::new();
            for (k, v) in &input.volatile_metadata {
                map.insert(k.clone(), Value::String(scrub_for_export(v, None)));
            }
            parts.push(format!(
                "Turn State: {}",
                canonical_json_string(&Value::Object(map))
            ));
        }
        for note in &input.volatile_notes {
            let cleaned = scrub_for_export(note.trim(), None);
            if !cleaned.is_empty() {
                parts.push(cleaned);
            }
        }
        finalize_band(
            BandKind::VolatileTurn,
            parts.join("\n"),
            self.budgets.volatile_turn,
            ContentClass::Mixed,
            0,
            None,
        )
    }
}

fn render_canonical_tools(tools: &[Value]) -> String {
    let mut normalized: Vec<(String, Value)> = tools
        .iter()
        .map(|tool| {
            let name = tool
                .get("name")
                .or_else(|| tool.get("function").and_then(|f| f.get("name")))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (name, canonical::canonicalize_json(tool))
        })
        .collect();
    normalized.sort_by(|a, b| a.0.cmp(&b.0));
    let arr = Value::Array(normalized.into_iter().map(|(_, v)| v).collect());
    canonical_json_string(&arr)
}

fn finalize_band(
    band: BandKind,
    mut text: String,
    budget_tokens: u32,
    class: ContentClass,
    mut dropped_items: u16,
    mut dropped_reason: Option<&'static str>,
) -> CompiledBand {
    let mut tokens = estimate_tokens(&text, class);
    if tokens > budget_tokens && budget_tokens > 0 {
        // Binary search UTF-8 byte boundary so compiled band strictly honors budget_tokens.
        let mut low = 0usize;
        let mut high = text.len();
        let mut best = 0usize;
        while low <= high {
            let mid = low + (high - low) / 2;
            let slice = truncate_utf8_bytes(&text, mid);
            if estimate_tokens(slice, class) <= budget_tokens {
                best = slice.len();
                low = mid.saturating_add(1);
            } else if mid == 0 {
                break;
            } else {
                high = mid - 1;
            }
        }
        text.truncate(best);
        tokens = estimate_tokens(&text, class);
        dropped_items = dropped_items.saturating_add(1);
        dropped_reason.get_or_insert("band_token_cap");
    } else if budget_tokens == 0 && !text.is_empty() {
        text.clear();
        tokens = 0;
        dropped_items = dropped_items.saturating_add(1);
        dropped_reason.get_or_insert("band_token_cap");
    }

    let digest = band_digest(band.label(), &text);
    let bytes = text.len();
    CompiledBand {
        band,
        text,
        sha256_hex: digest_hex(&digest),
        bytes,
        tokens,
        budget_tokens,
        dropped_items,
        dropped_reason,
    }
}
