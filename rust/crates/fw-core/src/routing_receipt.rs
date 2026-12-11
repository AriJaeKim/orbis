//! Host-filtered routing contract and decision receipt.
//!
//! Implements a Keel/Jev-inspired separation between host policy and model
//! selection for Fleet Watch's harness-agnostic multi-provider routing:
//!
//! 1. **Host owns the menu:** [`prepare_eligible_menu`] deterministically
//!    filters candidates to those that are installed, enabled, logged in,
//!    within budget, and within quota, rejecting invalid IDs and returning a
//!    deduplicated, ID-sorted menu.
//! 2. **Selector picks an ID or abstains:** [`SelectorReply`] carries either a
//!    candidate ID selection or an explicit abstention.
//! 3. **Host re-validates before acting:** [`revalidate_and_decide`] preserves
//!    eligible pinned routes, verifies selector picks against both the offered
//!    menu and live eligibility, records abstentions/rejections explicitly, and
//!    fails closed to [`RouteResolution::NoEligibleRoute`] when no eligible
//!    fallback exists.
//! 4. **Choice is never permission:** `grants_tool_permission` is unconditionally
//!    `false` on every [`RoutingDecisionReceipt`].
#![forbid(unsafe_code)]

use crate::{output_compactor::strip_ansi_cow, secrets::redact_string};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Current schema version emitted on [`RoutingDecisionReceipt`].
pub const ROUTING_RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Rejection reason when the selector returned an empty or control-char ID.
pub const REJECT_INVALID_CANDIDATE_ID: &str = "selector_candidate_invalid_id";
/// Rejection reason when the selector returned an ID outside the offered menu.
pub const REJECT_NOT_IN_OFFERED_MENU: &str = "selector_candidate_not_in_offered_menu";
/// Rejection reason when the selector's pick lost eligibility before execution.
pub const REJECT_NO_LONGER_ELIGIBLE: &str = "selector_candidate_no_longer_eligible";

/// One candidate route evaluated by the host before and after selection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteCandidate {
    pub id: String,
    pub provider: String,
    pub model: String,
    pub installed: bool,
    pub enabled: bool,
    pub login_valid: bool,
    pub within_budget: bool,
    pub within_quota: bool,
}

impl RouteCandidate {
    /// Returns `true` iff the candidate has a valid ID and passes all five host
    /// eligibility gates.
    #[must_use]
    pub fn is_eligible(&self) -> bool {
        is_valid_candidate_id(&self.id)
            && self.installed
            && self.enabled
            && self.login_valid
            && self.within_budget
            && self.within_quota
    }
}

/// Reply returned by a routing selector for an offered menu.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SelectorReply {
    Selected {
        candidate_id: String,
        selector_name: String,
        latency_ms: u64,
    },
    Abstained {
        selector_name: String,
        reason: String,
        latency_ms: u64,
    },
}

/// Final host-authoritative outcome of routing re-validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteResolution {
    Pinned,
    SelectorAccepted,
    Fallback,
    NoEligibleRoute,
}

/// Immutable audit record for one host routing decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingDecisionReceipt {
    pub schema_version: u32,
    pub timestamp_epoch_s: u64,
    pub offered_candidate_ids: Vec<String>,
    pub selector_reply: Option<SelectorReply>,
    pub resolution: RouteResolution,
    pub chosen_candidate_id: Option<String>,
    pub host_accepted_selector: bool,
    pub fallback_used: bool,
    pub rejection_reason: Option<String>,
    /// Explicit invariant: route selection never grants tool permission.
    pub grants_tool_permission: bool,
}

impl RoutingDecisionReceipt {
    /// Verifies the structural safety invariants of a routing receipt.
    #[must_use]
    pub fn invariants_hold(&self) -> bool {
        if self.schema_version != ROUTING_RECEIPT_SCHEMA_VERSION {
            return false;
        }
        if self.grants_tool_permission {
            return false;
        }
        match self.resolution {
            RouteResolution::Pinned => {
                self.chosen_candidate_id.is_some()
                    && !self.host_accepted_selector
                    && !self.fallback_used
            }
            RouteResolution::SelectorAccepted => {
                self.chosen_candidate_id.is_some()
                    && self.host_accepted_selector
                    && !self.fallback_used
                    && self.rejection_reason.is_none()
            }
            RouteResolution::Fallback => {
                self.chosen_candidate_id.is_some()
                    && !self.host_accepted_selector
                    && self.fallback_used
            }
            RouteResolution::NoEligibleRoute => {
                self.chosen_candidate_id.is_none()
                    && !self.host_accepted_selector
                    && !self.fallback_used
            }
        }
    }
}

/// Returns `true` when `id` is non-empty, not purely whitespace, and contains
/// no Unicode control characters.
#[must_use]
pub fn is_valid_candidate_id(id: &str) -> bool {
    !id.trim().is_empty() && !id.chars().any(char::is_control)
}

/// Deterministically builds the host-owned menu of eligible route candidates.
///
/// Keeps only candidates where all five eligibility booleans are `true` and
/// `id` is non-empty with no control characters. Results are deduplicated by
/// `id` (first eligible entry wins) and sorted lexicographically by `id`.
#[must_use]
pub fn prepare_eligible_menu(candidates: &[RouteCandidate]) -> Vec<RouteCandidate> {
    let mut by_id: BTreeMap<&str, RouteCandidate> = BTreeMap::new();
    for candidate in candidates {
        if candidate.is_eligible() {
            by_id
                .entry(candidate.id.as_str())
                .or_insert_with(|| candidate.clone());
        }
    }
    by_id.into_values().collect()
}

const SELECTOR_TEXT_LIMIT: usize = 128;
const OMITTED_SELECTOR_ID: &str = "<omitted>";

fn sanitize_selector_text(value: &str) -> String {
    // Check both forms so discarded characters cannot hide or split token matches.
    let redacted = redact_string(value);
    let printable: String = strip_ansi_cow(&redacted)
        .chars()
        .filter(|ch| ch.is_ascii_graphic() || *ch == ' ')
        .collect();
    let mut safe = redact_string(&printable);
    safe.truncate(SELECTOR_TEXT_LIMIT.min(safe.len()));
    safe
}

// Only an accepted selection may record the canonical host-owned ID.
fn audit_selector_reply(reply: &SelectorReply, accepted_id: Option<&str>) -> SelectorReply {
    match reply {
        SelectorReply::Selected {
            selector_name,
            latency_ms,
            ..
        } => SelectorReply::Selected {
            candidate_id: accepted_id.unwrap_or(OMITTED_SELECTOR_ID).to_owned(),
            selector_name: sanitize_selector_text(selector_name),
            latency_ms: *latency_ms,
        },
        SelectorReply::Abstained {
            selector_name,
            reason,
            latency_ms,
        } => SelectorReply::Abstained {
            selector_name: sanitize_selector_text(selector_name),
            reason: sanitize_selector_text(reason),
            latency_ms: *latency_ms,
        },
    }
}

/// Re-validates a routing decision against live host state and emits a receipt.
///
/// Decision precedence:
/// 1. If `pinned_id` is valid and eligible in `live_candidates`, preserve the
///    pinned route (`RouteResolution::Pinned`; selector is not applied).
/// 2. Else if `selector_reply` is `Selected { candidate_id, .. }`, verify
///    `candidate_id` was in the eligible `offered_menu` AND is still eligible
///    in `live_candidates`. If valid, accept it (`RouteResolution::SelectorAccepted`);
///    otherwise reject with an explicit `rejection_reason` and fall back to an
///    eligible `fallback_id` or fail closed (`RouteResolution::NoEligibleRoute`).
/// 3. Else (`Abstained` or `None`), fall back to an eligible `fallback_id`
///    (`RouteResolution::Fallback`, `fallback_used: true`) or fail closed
///    (`RouteResolution::NoEligibleRoute`).
///
/// Duplicate live IDs are ineligible for every route. `grants_tool_permission` is always `false`.
#[must_use]
pub fn revalidate_and_decide(
    pinned_id: Option<&str>,
    offered_menu: &[RouteCandidate],
    live_candidates: &[RouteCandidate],
    selector_reply: Option<&SelectorReply>,
    fallback_id: Option<&str>,
    timestamp_epoch_s: u64,
) -> RoutingDecisionReceipt {
    let offered_eligible = prepare_eligible_menu(offered_menu);
    let offered_candidate_ids: Vec<String> =
        offered_eligible.iter().map(|c| c.id.clone()).collect();
    let offered_id_set: BTreeSet<&str> = offered_candidate_ids.iter().map(String::as_str).collect();

    let mut live_eligibility = BTreeMap::new();
    for candidate in live_candidates {
        live_eligibility
            .entry(candidate.id.as_str())
            .and_modify(|eligible| *eligible = false)
            .or_insert_with(|| candidate.is_eligible());
    }
    let is_live_eligible = |id: &str| live_eligibility.get(id) == Some(&true);

    // 1. Preserve eligible pinned route without applying selector output.
    if let Some(pin) = pinned_id.filter(|id| is_live_eligible(id)) {
        return RoutingDecisionReceipt {
            schema_version: ROUTING_RECEIPT_SCHEMA_VERSION,
            timestamp_epoch_s,
            offered_candidate_ids,
            selector_reply: selector_reply.map(|reply| audit_selector_reply(reply, None)),
            resolution: RouteResolution::Pinned,
            chosen_candidate_id: Some(pin.to_string()),
            host_accepted_selector: false,
            fallback_used: false,
            rejection_reason: None,
            grants_tool_permission: false,
        };
    }

    let eligible_fallback = fallback_id.filter(|id| is_live_eligible(id));

    // 2. Validate selector pick against both offered menu and live eligibility.
    if let Some(reply @ SelectorReply::Selected { candidate_id, .. }) = selector_reply {
        let rejection = if !is_valid_candidate_id(candidate_id) {
            Some(REJECT_INVALID_CANDIDATE_ID)
        } else if !offered_id_set.contains(candidate_id.as_str()) {
            Some(REJECT_NOT_IN_OFFERED_MENU)
        } else if !is_live_eligible(candidate_id) {
            Some(REJECT_NO_LONGER_ELIGIBLE)
        } else {
            None
        };

        if let Some(reason) = rejection {
            return fallback_or_fail_closed(
                timestamp_epoch_s,
                offered_candidate_ids,
                selector_reply.map(|reply| audit_selector_reply(reply, None)),
                eligible_fallback,
                Some(reason.to_string()),
            );
        }

        let audit_reply =
            audit_selector_reply(reply, offered_id_set.get(candidate_id.as_str()).copied());
        return RoutingDecisionReceipt {
            schema_version: ROUTING_RECEIPT_SCHEMA_VERSION,
            timestamp_epoch_s,
            offered_candidate_ids,
            selector_reply: Some(audit_reply),
            resolution: RouteResolution::SelectorAccepted,
            chosen_candidate_id: Some(candidate_id.clone()),
            host_accepted_selector: true,
            fallback_used: false,
            rejection_reason: None,
            grants_tool_permission: false,
        };
    }

    // 3. Selector abstained or absent -> eligible fallback or fail-closed.
    fallback_or_fail_closed(
        timestamp_epoch_s,
        offered_candidate_ids,
        selector_reply.map(|reply| audit_selector_reply(reply, None)),
        eligible_fallback,
        None,
    )
}

fn fallback_or_fail_closed(
    timestamp_epoch_s: u64,
    offered_candidate_ids: Vec<String>,
    selector_reply: Option<SelectorReply>,
    eligible_fallback: Option<&str>,
    rejection_reason: Option<String>,
) -> RoutingDecisionReceipt {
    match eligible_fallback {
        Some(fb) => RoutingDecisionReceipt {
            schema_version: ROUTING_RECEIPT_SCHEMA_VERSION,
            timestamp_epoch_s,
            offered_candidate_ids,
            selector_reply,
            resolution: RouteResolution::Fallback,
            chosen_candidate_id: Some(fb.to_string()),
            host_accepted_selector: false,
            fallback_used: true,
            rejection_reason,
            grants_tool_permission: false,
        },
        None => RoutingDecisionReceipt {
            schema_version: ROUTING_RECEIPT_SCHEMA_VERSION,
            timestamp_epoch_s,
            offered_candidate_ids,
            selector_reply,
            resolution: RouteResolution::NoEligibleRoute,
            chosen_candidate_id: None,
            host_accepted_selector: false,
            fallback_used: false,
            rejection_reason,
            grants_tool_permission: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible_candidate(id: &str, provider: &str, model: &str) -> RouteCandidate {
        RouteCandidate {
            id: id.to_string(),
            provider: provider.to_string(),
            model: model.to_string(),
            installed: true,
            enabled: true,
            login_valid: true,
            within_budget: true,
            within_quota: true,
        }
    }

    #[test]
    fn prepare_eligible_menu_filters_ineligible_deduplicates_and_sorts() {
        let mut not_installed = eligible_candidate("z-not-installed", "codex", "gpt-5");
        not_installed.installed = false;

        let mut disabled = eligible_candidate("z-disabled", "claude", "opus");
        disabled.enabled = false;

        let mut bad_login = eligible_candidate("z-bad-login", "gemini", "pro");
        bad_login.login_valid = false;

        let mut over_budget = eligible_candidate("z-over-budget", "claude", "sonnet");
        over_budget.within_budget = false;

        let mut over_quota = eligible_candidate("z-over-quota", "codex", "o3");
        over_quota.within_quota = false;

        let empty_id = eligible_candidate("", "claude", "sonnet");
        let whitespace_id = eligible_candidate("   ", "claude", "sonnet");
        let control_id = eligible_candidate("bad\nid", "claude", "sonnet");
        let nul_id = eligible_candidate("bad\0id", "claude", "sonnet");

        let cand_b_first = eligible_candidate("route-b", "codex", "gpt-5.4");
        let cand_b_dup = eligible_candidate("route-b", "codex", "duplicate-ignored");
        let cand_a = eligible_candidate("route-a", "claude", "opus-4");

        let menu = prepare_eligible_menu(&[
            not_installed,
            disabled,
            bad_login,
            over_budget,
            over_quota,
            empty_id,
            whitespace_id,
            control_id,
            nul_id,
            cand_b_first.clone(),
            cand_a.clone(),
            cand_b_dup,
        ]);

        assert_eq!(menu, vec![cand_a, cand_b_first]);
    }

    #[test]
    fn pinned_route_preserved_when_live_eligible_even_if_selector_replied() {
        let offered = prepare_eligible_menu(&[
            eligible_candidate("claude-sonnet", "claude", "sonnet"),
            eligible_candidate("codex-5", "codex", "gpt-5"),
        ]);
        let reply = SelectorReply::Selected {
            candidate_id: "codex-5".to_string(),
            selector_name: "local-router".to_string(),
            latency_ms: 12,
        };

        let receipt = revalidate_and_decide(
            Some("claude-sonnet"),
            &offered,
            &offered,
            Some(&reply),
            Some("codex-5"),
            1_750_000_000,
        );

        assert_eq!(receipt.schema_version, ROUTING_RECEIPT_SCHEMA_VERSION);
        assert_eq!(receipt.resolution, RouteResolution::Pinned);
        assert_eq!(
            receipt.chosen_candidate_id.as_deref(),
            Some("claude-sonnet")
        );
        assert!(!receipt.host_accepted_selector);
        assert!(!receipt.fallback_used);
        assert_eq!(receipt.rejection_reason, None);
        assert!(!receipt.grants_tool_permission);
        assert!(receipt.invariants_hold());
    }

    #[test]
    fn valid_selector_pick_is_accepted_when_in_offered_and_live() {
        let offered = prepare_eligible_menu(&[
            eligible_candidate("claude-sonnet", "claude", "sonnet"),
            eligible_candidate("codex-5", "codex", "gpt-5"),
        ]);
        let reply = SelectorReply::Selected {
            candidate_id: "codex-5".to_string(),
            selector_name: "local-router".to_string(),
            latency_ms: 8,
        };

        let receipt = revalidate_and_decide(
            None,
            &offered,
            &offered,
            Some(&reply),
            Some("claude-sonnet"),
            1_750_000_001,
        );

        assert_eq!(receipt.resolution, RouteResolution::SelectorAccepted);
        assert_eq!(receipt.chosen_candidate_id.as_deref(), Some("codex-5"));
        assert!(receipt.host_accepted_selector);
        assert!(!receipt.fallback_used);
        assert_eq!(receipt.rejection_reason, None);
        assert!(!receipt.grants_tool_permission);
        assert_eq!(
            receipt.offered_candidate_ids,
            vec!["claude-sonnet".to_string(), "codex-5".to_string()]
        );
        assert!(receipt.invariants_hold());
    }

    #[test]
    fn stale_selector_pick_rejected_after_live_state_change_uses_fallback() {
        let offered = prepare_eligible_menu(&[
            eligible_candidate("claude-sonnet", "claude", "sonnet"),
            eligible_candidate("codex-5", "codex", "gpt-5"),
        ]);
        // Live state changes: codex-5 runs out of quota after menu was offered.
        let mut codex_exhausted = eligible_candidate("codex-5", "codex", "gpt-5");
        codex_exhausted.within_quota = false;
        let live = vec![
            eligible_candidate("claude-sonnet", "claude", "sonnet"),
            codex_exhausted,
        ];

        let reply = SelectorReply::Selected {
            candidate_id: "codex-5".to_string(),
            selector_name: "local-router".to_string(),
            latency_ms: 15,
        };

        let receipt = revalidate_and_decide(
            None,
            &offered,
            &live,
            Some(&reply),
            Some("claude-sonnet"),
            1_750_000_002,
        );

        assert_eq!(receipt.resolution, RouteResolution::Fallback);
        assert_eq!(
            receipt.chosen_candidate_id.as_deref(),
            Some("claude-sonnet")
        );
        assert!(!receipt.host_accepted_selector);
        assert!(receipt.fallback_used);
        assert_eq!(
            receipt.rejection_reason.as_deref(),
            Some(REJECT_NO_LONGER_ELIGIBLE)
        );
        assert!(!receipt.grants_tool_permission);
        assert!(receipt.invariants_hold());
    }

    #[test]
    fn duplicate_live_ids_are_ineligible_in_both_orders() {
        let eligible = eligible_candidate("duplicate", "codex", "gpt-5");
        let mut exhausted = eligible.clone();
        exhausted.within_quota = false;
        let offered = [eligible.clone()];
        let reply = SelectorReply::Selected {
            candidate_id: eligible.id.clone(),
            selector_name: "local-router".to_owned(),
            latency_ms: 1,
        };

        for live in [[exhausted.clone(), eligible.clone()], [eligible, exhausted]] {
            let receipt = revalidate_and_decide(
                Some("duplicate"),
                &offered,
                &live,
                Some(&reply),
                Some("duplicate"),
                42,
            );
            assert_eq!(receipt.resolution, RouteResolution::NoEligibleRoute);
            assert_eq!(
                receipt.rejection_reason.as_deref(),
                Some(REJECT_NO_LONGER_ELIGIBLE)
            );
            assert!(receipt.invariants_hold());
        }
    }

    #[test]
    fn selector_audit_text_is_redacted_sanitized_and_bounded() {
        let secret = format!("sk-ant-{}", "q".repeat(10 * 1024));
        let unsafe_text = format!("{secret}\x1b[2J\n\u{202e}");
        let selected = SelectorReply::Selected {
            candidate_id: "untrusted-route\0".to_owned(),
            selector_name: unsafe_text.clone(),
            latency_ms: 1,
        };
        let abstained = SelectorReply::Abstained {
            selector_name: format!("router\x1b[2J\n\u{202e}{}", "x".repeat(1024)),
            reason: unsafe_text,
            latency_ms: 2,
        };
        let rejected = revalidate_and_decide(None, &[], &[], Some(&selected), None, 42);
        let abstention = revalidate_and_decide(None, &[], &[], Some(&abstained), None, 43);

        assert_eq!(
            rejected.rejection_reason.as_deref(),
            Some(REJECT_INVALID_CANDIDATE_ID)
        );
        assert_eq!(
            rejected.selector_reply.as_ref(),
            Some(&SelectorReply::Selected {
                candidate_id: OMITTED_SELECTOR_ID.to_owned(),
                selector_name: crate::secrets::REDACTED.to_owned(),
                latency_ms: 1,
            })
        );
        assert_eq!(
            abstention.selector_reply.as_ref(),
            Some(&SelectorReply::Abstained {
                selector_name: format!("router{}", "x".repeat(SELECTOR_TEXT_LIMIT - 6)),
                reason: crate::secrets::REDACTED.to_owned(),
                latency_ms: 2,
            })
        );
        for receipt in [rejected, abstention] {
            let json = serde_json::to_string(&receipt).unwrap();
            for unexpected in [
                "sk-ant-",
                "qqqq",
                "untrusted-route",
                "\\u001b",
                "[2J",
                "\\n",
                "\u{202e}",
            ] {
                assert!(!json.contains(unexpected));
            }
            assert!(receipt.invariants_hold());
        }
    }

    #[test]
    fn out_of_menu_selector_id_is_rejected_even_if_live_eligible() {
        let offered = prepare_eligible_menu(&[eligible_candidate("claude-sonnet", "claude", "s")]);
        let live = vec![
            eligible_candidate("claude-sonnet", "claude", "s"),
            eligible_candidate("unoffered-route", "gemini", "pro"),
        ];
        let reply = SelectorReply::Selected {
            candidate_id: "unoffered-route".to_string(),
            selector_name: "local-router".to_string(),
            latency_ms: 9,
        };

        let receipt = revalidate_and_decide(
            None,
            &offered,
            &live,
            Some(&reply),
            Some("claude-sonnet"),
            1_750_000_003,
        );

        assert_eq!(receipt.resolution, RouteResolution::Fallback);
        assert_eq!(
            receipt.chosen_candidate_id.as_deref(),
            Some("claude-sonnet")
        );
        assert!(!receipt.host_accepted_selector);
        assert!(receipt.fallback_used);
        assert_eq!(
            receipt.rejection_reason.as_deref(),
            Some(REJECT_NOT_IN_OFFERED_MENU)
        );
        assert!(!receipt.grants_tool_permission);
        assert!(receipt.invariants_hold());
    }

    #[test]
    fn selector_abstention_uses_fallback_and_never_counts_as_selector_win() {
        let offered = prepare_eligible_menu(&[
            eligible_candidate("claude-sonnet", "claude", "sonnet"),
            eligible_candidate("codex-5", "codex", "gpt-5"),
        ]);
        let reply = SelectorReply::Abstained {
            selector_name: "local-router".to_string(),
            reason: "low_confidence".to_string(),
            latency_ms: 4,
        };

        let receipt = revalidate_and_decide(
            None,
            &offered,
            &offered,
            Some(&reply),
            Some("claude-sonnet"),
            1_750_000_004,
        );

        assert_eq!(receipt.resolution, RouteResolution::Fallback);
        assert_eq!(
            receipt.chosen_candidate_id.as_deref(),
            Some("claude-sonnet")
        );
        assert!(!receipt.host_accepted_selector);
        assert!(receipt.fallback_used);
        assert_eq!(receipt.rejection_reason, None);
        assert!(!receipt.grants_tool_permission);
        assert!(receipt.invariants_hold());
    }

    #[test]
    fn no_selector_and_no_eligible_fallback_fails_closed() {
        let offered = prepare_eligible_menu(&[eligible_candidate("claude-sonnet", "claude", "s")]);
        let mut live_exhausted = eligible_candidate("claude-sonnet", "claude", "s");
        live_exhausted.within_budget = false;

        let receipt = revalidate_and_decide(
            Some("claude-sonnet"),
            &offered,
            &[live_exhausted],
            None,
            Some("claude-sonnet"),
            1_750_000_005,
        );

        assert_eq!(receipt.resolution, RouteResolution::NoEligibleRoute);
        assert_eq!(receipt.chosen_candidate_id, None);
        assert!(!receipt.host_accepted_selector);
        assert!(!receipt.fallback_used);
        assert_eq!(receipt.rejection_reason, None);
        assert!(!receipt.grants_tool_permission);
        assert!(receipt.invariants_hold());
    }

    #[test]
    fn grants_tool_permission_invariant_is_always_false_across_all_paths() {
        let offered = prepare_eligible_menu(&[
            eligible_candidate("a", "claude", "sonnet"),
            eligible_candidate("b", "codex", "gpt-5"),
        ]);

        let receipts = [
            revalidate_and_decide(Some("a"), &offered, &offered, None, Some("b"), 1),
            revalidate_and_decide(
                None,
                &offered,
                &offered,
                Some(&SelectorReply::Selected {
                    candidate_id: "b".to_string(),
                    selector_name: "s".to_string(),
                    latency_ms: 1,
                }),
                Some("a"),
                2,
            ),
            revalidate_and_decide(
                None,
                &offered,
                &offered,
                Some(&SelectorReply::Abstained {
                    selector_name: "s".to_string(),
                    reason: "unsure".to_string(),
                    latency_ms: 1,
                }),
                Some("a"),
                3,
            ),
            revalidate_and_decide(None, &offered, &[], None, None, 4),
        ];

        for receipt in &receipts {
            assert!(!receipt.grants_tool_permission);
            assert!(receipt.invariants_hold());
        }

        let mut tampered = receipts[0].clone();
        tampered.grants_tool_permission = true;
        assert!(!tampered.invariants_hold());
    }

    #[test]
    fn routing_decision_receipt_json_round_trip() {
        let offered = prepare_eligible_menu(&[
            eligible_candidate("claude-sonnet", "claude", "sonnet"),
            eligible_candidate("codex-5", "codex", "gpt-5"),
        ]);
        let reply = SelectorReply::Selected {
            candidate_id: "codex-5".to_string(),
            selector_name: "local-router".to_string(),
            latency_ms: 11,
        };
        let receipt = revalidate_and_decide(
            None,
            &offered,
            &offered,
            Some(&reply),
            Some("claude-sonnet"),
            1_750_000_099,
        );

        let encoded = serde_json::to_string(&receipt).expect("serialize receipt");
        let decoded: RoutingDecisionReceipt =
            serde_json::from_str(&encoded).expect("deserialize receipt");
        assert_eq!(decoded, receipt);
        assert!(!decoded.grants_tool_permission);
        assert!(decoded.invariants_hold());

        let abstained = revalidate_and_decide(
            None,
            &offered,
            &offered,
            Some(&SelectorReply::Abstained {
                selector_name: "local-router".to_string(),
                reason: "timeout".to_string(),
                latency_ms: 250,
            }),
            Some("claude-sonnet"),
            1_750_000_100,
        );
        let encoded_abs = serde_json::to_string(&abstained).expect("serialize abstained receipt");
        let decoded_abs: RoutingDecisionReceipt =
            serde_json::from_str(&encoded_abs).expect("deserialize abstained receipt");
        assert_eq!(decoded_abs, abstained);
    }

    #[test]
    fn invalid_control_char_selector_id_is_rejected_and_fails_closed_without_fallback() {
        let offered = prepare_eligible_menu(&[eligible_candidate("claude-sonnet", "claude", "s")]);
        let reply = SelectorReply::Selected {
            candidate_id: "claude-sonnet\n".to_string(),
            selector_name: "local-router".to_string(),
            latency_ms: 2,
        };

        let receipt = revalidate_and_decide(None, &offered, &offered, Some(&reply), None, 42);

        assert_eq!(receipt.resolution, RouteResolution::NoEligibleRoute);
        assert_eq!(receipt.chosen_candidate_id, None);
        assert!(!receipt.host_accepted_selector);
        assert!(!receipt.fallback_used);
        assert_eq!(
            receipt.rejection_reason.as_deref(),
            Some(REJECT_INVALID_CANDIDATE_ID)
        );
        assert!(!receipt.grants_tool_permission);
        assert!(receipt.invariants_hold());
    }
}
