//! Attribute a prompt-cache miss to the earliest prompt piece that changed.
//!
//! Pieces are hashed when they are built. Snapshots keep only SHA-256 digests,
//! piece kinds and token estimates, never prompt text, tool schemas or messages.
//!
//! Inspired by `NousResearch/hermes-agent` (MIT),
//! `agent/prompt_cache_lifecycle/divergence.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fmt;

const DIGEST_DOMAIN: &[u8] = b"orbis.prompt-piece.v1\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PieceKind {
    System,
    Tools,
    Context,
    /// A message replayed from an earlier turn.
    HistoryPrefix,
    /// The message this turn adds.
    MessageIndex,
}

/// One prompt piece, reduced to a digest.
#[derive(Clone, PartialEq, Eq)]
pub struct PromptPiece {
    kind: PieceKind,
    digest: [u8; 32],
    estimated_tokens: u64,
}

impl PromptPiece {
    /// `role` is the wire role. It joins the digest, while `kind` does not: a
    /// turn's new message becomes history on the next turn without changing.
    pub fn new(kind: PieceKind, role: &str, content: &str, estimated_tokens: u64) -> Self {
        let mut hash = Sha256::new();
        hash.update(DIGEST_DOMAIN);
        hash.update((role.len() as u64).to_le_bytes());
        hash.update(role.as_bytes());
        hash.update(content.as_bytes());
        Self {
            kind,
            digest: hash.finalize().into(),
            estimated_tokens,
        }
    }

    pub(super) fn estimated_tokens(&self) -> u64 {
        self.estimated_tokens
    }
}

// A digest of a short message can be guessed, so keep it out of debug output.
impl fmt::Debug for PromptPiece {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PromptPiece")
            .field("kind", &self.kind)
            .field("estimated_tokens", &self.estimated_tokens)
            .finish_non_exhaustive()
    }
}

/// The ordered pieces sent to one provider and model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSnapshot {
    provider: String,
    model: String,
    pieces: Vec<PromptPiece>,
}

impl PromptSnapshot {
    pub fn new(provider: &str, model: &str, pieces: Vec<PromptPiece>) -> Self {
        Self {
            provider: provider.to_owned(),
            model: model.to_owned(),
            pieces,
        }
    }

    pub fn pieces(&self) -> &[PromptPiece] {
        &self.pieces
    }

    pub(super) fn same_route(&self, other: &Self) -> bool {
        self.provider == other.provider && self.model == other.model
    }

    pub(super) fn common_prefix(&self, other: &Self) -> usize {
        self.pieces
            .iter()
            .zip(&other.pieces)
            .take_while(|(a, b)| a.digest == b.digest)
            .count()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DivergenceReason {
    /// Nothing to compare with. This says nothing about the cache.
    NoBaseline,
    /// Every previous piece is still an unchanged prefix.
    PrefixPreserved,
    ContentChanged,
    /// The prompt ends inside the previous one.
    Truncated,
    /// Provider or model changed. Caches are not shared across either, even
    /// when the piece comparison finds a common prefix.
    RouteChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CacheDivergence {
    pub divergence_reason: DivergenceReason,
    pub first_diverged_kind: Option<PieceKind>,
    /// Zero-based position in the ordered pieces.
    pub first_diverged_index: Option<usize>,
    /// `None` without a baseline, never zero.
    pub preserved_prefix_pieces: Option<usize>,
    pub total_pieces: usize,
}

pub fn compare_snapshots(
    previous: Option<&PromptSnapshot>,
    current: &PromptSnapshot,
) -> CacheDivergence {
    let total_pieces = current.pieces.len();
    let Some(previous) = previous else {
        return CacheDivergence {
            divergence_reason: DivergenceReason::NoBaseline,
            first_diverged_kind: None,
            first_diverged_index: None,
            preserved_prefix_pieces: None,
            total_pieces,
        };
    };
    let preserved = previous.common_prefix(current);
    let diverged = preserved < previous.pieces.len();
    let divergence_reason = if !previous.same_route(current) {
        DivergenceReason::RouteChanged
    } else if !diverged {
        DivergenceReason::PrefixPreserved
    } else if preserved == total_pieces {
        DivergenceReason::Truncated
    } else {
        DivergenceReason::ContentChanged
    };
    // A truncated prompt has no piece here, so name the one that was dropped.
    let piece = current
        .pieces
        .get(preserved)
        .or_else(|| previous.pieces.get(preserved));
    CacheDivergence {
        divergence_reason,
        first_diverged_kind: piece.filter(|_| diverged).map(|p| p.kind),
        first_diverged_index: diverged.then_some(preserved),
        preserved_prefix_pieces: Some(preserved),
        total_pieces,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PieceKind::*;

    fn snapshot(pieces: &[(PieceKind, &str, &str)]) -> PromptSnapshot {
        PromptSnapshot::new(
            "claude",
            "m",
            pieces
                .iter()
                .map(|(kind, role, text)| PromptPiece::new(*kind, role, text, 1))
                .collect(),
        )
    }

    const BASE: [(PieceKind, &str, &str); 5] = [
        (System, "system", "rules"),
        (Tools, "tools", "schema"),
        (Context, "system", "packet"),
        (HistoryPrefix, "user", "one"),
        (MessageIndex, "user", "two"),
    ];

    #[test]
    fn missing_baseline_is_unknown_not_zero() {
        let result = compare_snapshots(None, &snapshot(&BASE));
        assert_eq!(result.divergence_reason, DivergenceReason::NoBaseline);
        assert_eq!(result.preserved_prefix_pieces, None);
        assert_eq!(result.first_diverged_index, None);
        assert_eq!(result.total_pieces, 5);
    }

    #[test]
    fn a_message_that_becomes_history_preserves_the_prefix() {
        let mut next = BASE.to_vec();
        next[4].0 = HistoryPrefix;
        next.push((HistoryPrefix, "assistant", "reply"));
        next.push((MessageIndex, "user", "three"));
        let result = compare_snapshots(Some(&snapshot(&BASE)), &snapshot(&next));
        assert_eq!(result.divergence_reason, DivergenceReason::PrefixPreserved);
        assert_eq!(
            (result.first_diverged_kind, result.first_diverged_index),
            (None, None)
        );
        assert_eq!(
            (result.preserved_prefix_pieces, result.total_pieces),
            (Some(5), 7)
        );
    }

    #[test]
    fn every_kind_reports_its_own_earliest_change() {
        for (index, (kind, _, _)) in BASE.iter().enumerate() {
            let mut next = BASE;
            next[index].2 = "changed";
            next[4].2 = "also changed";
            let result = compare_snapshots(Some(&snapshot(&BASE)), &snapshot(&next));
            assert_eq!(result.divergence_reason, DivergenceReason::ContentChanged);
            assert_eq!(result.first_diverged_kind, Some(*kind));
            assert_eq!(result.first_diverged_index, Some(index));
            assert_eq!(result.preserved_prefix_pieces, Some(index));
        }
    }

    #[test]
    fn role_changes_diverge_even_with_equal_text() {
        let mut next = BASE;
        next[3].1 = "assistant";
        let result = compare_snapshots(Some(&snapshot(&BASE)), &snapshot(&next));
        assert_eq!(result.first_diverged_index, Some(3));
    }

    #[test]
    fn truncation_names_the_dropped_piece() {
        let result = compare_snapshots(Some(&snapshot(&BASE)), &snapshot(&BASE[..2]));
        assert_eq!(result.divergence_reason, DivergenceReason::Truncated);
        assert_eq!(result.first_diverged_kind, Some(Context));
        assert_eq!(
            (result.first_diverged_index, result.total_pieces),
            (Some(2), 2)
        );
    }

    #[test]
    fn provider_or_model_change_is_reported_with_the_piece_comparison() {
        let mut next = snapshot(&BASE);
        next.model = "other".into();
        let result = compare_snapshots(Some(&snapshot(&BASE)), &next);
        assert_eq!(result.divergence_reason, DivergenceReason::RouteChanged);
        assert_eq!(result.preserved_prefix_pieces, Some(5));
        assert_eq!(result.first_diverged_kind, None);
    }

    #[test]
    fn debug_and_json_hold_neither_text_nor_digests() {
        let text = "private prompt";
        let previous = snapshot(&[(System, "system", text)]);
        let current = snapshot(&[(System, "system", "other")]);
        let hex: String = previous.pieces[0]
            .digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let result = compare_snapshots(Some(&previous), &current);
        let shown = format!("{previous:?} {}", serde_json::to_string(&result).unwrap());
        assert!(!shown.contains(text) && !shown.contains(&hex) && !shown.contains("digest"));
        assert!(shown.contains(r#""first_diverged_kind":"system""#));
    }
}
