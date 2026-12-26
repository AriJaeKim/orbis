//! Thread-level PR links (`/v1/prs/links`).
//!
//! A link records that a thread follows a pull request. It is stored with the PR watches in
//! `pr_watches.json`, but it outlives the watch: unwatching, merging or closing the PR keeps
//! the link and its last observed state, so the thread still shows the PR.
#![forbid(unsafe_code)]

use crate::{
    analytics_sqlite::{
        AnalyticsEmitter, AnalyticsEvent, AnalyticsWorker, OpKind, OpMetricFact,
        PrOutcomeFact, PrOutcomeKind, try_emit_global,
    },
    pr_watch::{PrLifecycle, PrRef, PrSnapshot, PrTransition, PrWatch, PrWatchError},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Maximum stored links across all threads.
pub const MAX_LINKS: usize = 256;

/// One persisted thread-to-PR link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrLink {
    pub id: String,
    pub pr: PrRef,
    pub thread_id: String,
    pub linked_at: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub state: Option<PrLifecycle>,
    #[serde(default)]
    pub last_event: Option<PrTransition>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

impl PrLink {
    pub(crate) fn to_json(&self, watching: bool) -> Value {
        json!({
            "id": self.id,
            "url": self.pr.url(),
            "repository": format!("{}/{}", self.pr.owner, self.pr.repo),
            "number": self.pr.number,
            "thread_id": self.thread_id,
            "linked_at": self.linked_at,
            "title": self.title,
            "state": self.state,
            "last_event": self.last_event,
            "updated_at": self.updated_at,
            "watching": watching,
        })
    }

    fn matches(&self, pr: &PrRef, thread_id: &str) -> bool {
        self.pr == *pr && self.thread_id == thread_id
    }
}

/// Stable link id for one (PR, thread) pair.
pub fn link_id(pr: &PrRef, thread_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"link\n");
    hasher.update(pr.url().as_bytes());
    hasher.update(b"\n");
    hasher.update(thread_id.as_bytes());
    format!("prl_{}", &hex::encode(hasher.finalize())[..12])
}

/// Rows read from disk must be well formed; a bad row rejects the whole state.
pub(crate) fn valid(links: &[PrLink]) -> bool {
    links.len() <= MAX_LINKS
        && links.iter().all(|link| {
            crate::threads::validate_id(&link.thread_id).is_ok()
                && link.id == link_id(&link.pr, &link.thread_id)
        })
}

/// Insert or refresh the link for (`pr`, `thread_id`). Returns whether a row was created.
/// At capacity, the oldest link to a merged or closed PR makes room; otherwise 409.
pub(crate) fn upsert(
    links: &mut Vec<PrLink>,
    pr: &PrRef,
    thread_id: &str,
    now: &str,
    snapshot: Option<&PrSnapshot>,
    event: Option<PrTransition>,
) -> Result<bool, PrWatchError> {
    upsert_with_analytics(links, pr, thread_id, now, snapshot, event, None)
}

pub(crate) fn upsert_with_analytics(
    links: &mut Vec<PrLink>,
    pr: &PrRef,
    thread_id: &str,
    now: &str,
    snapshot: Option<&PrSnapshot>,
    event: Option<PrTransition>,
    analytics: Option<&AnalyticsEmitter>,
) -> Result<bool, PrWatchError> {
    if let Some(link) = links.iter_mut().find(|l| l.matches(pr, thread_id)) {
        apply_and_emit(link, now, snapshot, event, analytics);
        return Ok(false);
    }
    if links.len() >= MAX_LINKS {
        let finished = links
            .iter()
            .position(|l| matches!(l.state, Some(PrLifecycle::Merged | PrLifecycle::Closed)))
            .ok_or(PrWatchError::new(409, "link_limit_reached"))?;
        links.remove(finished);
    }
    let mut link = PrLink {
        id: link_id(pr, thread_id),
        pr: pr.clone(),
        thread_id: thread_id.to_owned(),
        linked_at: now.to_owned(),
        title: None,
        state: None,
        last_event: None,
        updated_at: None,
    };
    apply_and_emit(&mut link, now, snapshot, event, analytics);
    links.push(link);
    Ok(true)
}

/// Keep thread links optional. The store deduplicates outcomes by repository and PR.
pub(crate) fn observe(
    links: &mut [PrLink],
    watch: &PrWatch,
    now: &str,
    snapshot: &PrSnapshot,
    transitions: &[PrTransition],
    worker: Option<&AnalyticsWorker>,
) {
    let tx = worker.map(AnalyticsWorker::emitter);
    if let Some(tx) = &tx
        && let Some(check) = transitions.iter().find(|t| matches!(t, PrTransition::ChecksPassed | PrTransition::ChecksFailed))
        && let (Some(start), Some(ts_ms)) = (parse_ts_ms(&watch.created_at), parse_ts_ms(now))
    {
        // Elapsed watch time to an observed CI result, not the GitHub job runtime.
        tx.emit(AnalyticsEvent::OpMetric(OpMetricFact {
            ts_ms, op_kind: OpKind::CiJob, provider: "github".into(), model: "unknown".into(),
            repo: format!("{}/{}", watch.pr.owner, watch.pr.repo),
            task_class: "ci_watch".into(), node: "unknown".into(),
            duration_ms: ts_ms.saturating_sub(start).max(0) as u64,
            failed: *check == PrTransition::ChecksFailed,
            tokens_in: 0, tokens_cached: 0, tokens_write: 0, tokens_out: 0,
            cost_micro_usd: 0, cache_save_micro_usd: 0, priced_complete: false,
        }));
    }
    let event = transitions.last().copied();
    if let Some(thread) = watch.thread_id.as_deref()
        && let Some(link) = links.iter_mut().find(|link| link.matches(&watch.pr, thread))
    {
        apply_and_emit(link, now, Some(snapshot), event, tx.as_ref());
    } else {
        emit_outcome(&watch.pr, &watch.created_at, now, Some(snapshot), Some(snapshot.state), event, tx.as_ref());
    }
}

fn apply_and_emit(
    link: &mut PrLink,
    now: &str,
    snapshot: Option<&PrSnapshot>,
    event: Option<PrTransition>,
    analytics: Option<&AnalyticsEmitter>,
) {
    let was_terminal = matches!(link.state, Some(PrLifecycle::Merged | PrLifecycle::Closed))
        || matches!(link.last_event, Some(PrTransition::Merged | PrTransition::Closed));
    if let Some(snapshot) = snapshot {
        link.title = Some(snapshot.title.clone()).filter(|t| !t.is_empty());
        link.state = Some(snapshot.state);
        link.updated_at = Some(now.to_owned());
    }
    if event.is_some() {
        link.last_event = event;
    }
    if was_terminal {
        return;
    }
    emit_outcome(&link.pr, &link.linked_at, now, snapshot, link.state, event, analytics);
}

fn emit_outcome(
    pr: &PrRef,
    linked_at: &str,
    now: &str,
    snapshot: Option<&PrSnapshot>,
    state: Option<PrLifecycle>,
    event: Option<PrTransition>,
    analytics: Option<&AnalyticsEmitter>,
) {
    let outcome = match (state, event) {
        (Some(PrLifecycle::Merged), _) | (_, Some(PrTransition::Merged)) => {
            Some(PrOutcomeKind::Merged)
        }
        (Some(PrLifecycle::Closed), _) | (_, Some(PrTransition::Closed)) => {
            Some(PrOutcomeKind::ClosedUnmerged)
        }
        _ => None,
    };
    let Some(outcome) = outcome else {
        return;
    };
    let closed_ms = parse_ts_ms(now).unwrap_or_else(|| Utc::now().timestamp_millis().max(0));
    let opened_ms = parse_ts_ms(linked_at).unwrap_or(closed_ms).min(closed_ms);
    let ci_runs_total = snapshot.map_or(0, |s| s.checks.total);
    let fact = PrOutcomeFact {
        repo: format!("{}/{}", pr.owner, pr.repo),
        pr_number: pr.number,
        wave: "untagged".to_owned(),
        author_provider: "unknown".to_owned(),
        author_model: "unknown".to_owned(),
        task_class: "pr".to_owned(),
        outcome,
        opened_ms,
        ready_ms: None,
        first_review_ms: None,
        closed_ms,
        review_rounds: snapshot.map_or(0, |s| s.reviews.len() as u32),
        first_pass_accept: false,
        rework_commits_72h: 0,
        ci_runs_total,
        ci_reruns_passed: 0,
        ci_flake_delay_ms: 0,
        repair_attempts: 0,
        tokens_processed: 0,
        cost_micro_usd: 0,
        cost_complete: false,
    };
    let ev = AnalyticsEvent::PrOutcome(fact);
    if let Some(tx) = analytics {
        tx.emit(ev);
    } else {
        try_emit_global(ev);
    }
}

fn parse_ts_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.timestamp_millis().max(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(number: u64) -> PrRef {
        PrRef { host: "github.com".into(), owner: "o".into(), repo: "r".into(), number }
    }

    #[test]
    fn upsert_is_idempotent_and_evicts_only_finished_links_at_capacity() {
        let mut links = Vec::new();
        assert!(upsert(&mut links, &pr(1), "thr_a", "t0", None, None).unwrap());
        assert!(!upsert(&mut links, &pr(1), "thr_a", "t1", None, Some(PrTransition::Merged)).unwrap());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].linked_at, "t0");
        assert_eq!(links[0].last_event, Some(PrTransition::Merged));
        assert!(valid(&links));
        for n in 2..=MAX_LINKS as u64 {
            upsert(&mut links, &pr(n), "thr_a", "t", None, None).unwrap();
        }
        let err = upsert(&mut links, &pr(999), "thr_a", "t", None, None).unwrap_err();
        assert_eq!(err.code, "link_limit_reached");
        links[3].state = Some(PrLifecycle::Closed);
        let evicted = links[3].id.clone();
        assert!(upsert(&mut links, &pr(999), "thr_a", "t", None, None).unwrap());
        assert_eq!(links.len(), MAX_LINKS);
        assert!(links.iter().all(|l| l.id != evicted));
    }

    #[test]
    fn valid_rejects_forged_ids_and_bad_threads() {
        let mut links = Vec::new();
        upsert(&mut links, &pr(1), "thr_a", "t0", None, None).unwrap();
        links[0].id = "prl_000000000000".into();
        assert!(!valid(&links));
        links[0].id = link_id(&links[0].pr, "../x");
        links[0].thread_id = "../x".into();
        assert!(!valid(&links));
    }

    #[test]
    fn terminal_pr_transitions_emit_once_and_fail_open() {
        use crate::analytics_sqlite::{AnalyticsStore, AnalyticsWorker, GroupBy, ScorecardQuery};
        use crate::storage::tests::TempDir;

        let state = TempDir::new("fw-pr-links-analytics");
        let worker = AnalyticsWorker::spawn(state.path().to_path_buf());
        let tx = worker.emitter();
        let mut links = Vec::new();
        upsert_with_analytics(
            &mut links,
            &pr(42),
            "thr_a",
            "2026-12-25T01:00:00Z",
            None,
            None,
            Some(&tx),
        )
        .unwrap();
        upsert_with_analytics(
            &mut links,
            &pr(42),
            "thr_a",
            "2026-12-25T02:00:00Z",
            None,
            Some(PrTransition::Merged),
            Some(&tx),
        )
        .unwrap();
        // Repeated terminal update must not double-count.
        upsert_with_analytics(
            &mut links,
            &pr(42),
            "thr_a",
            "2026-12-25T02:05:00Z",
            None,
            Some(PrTransition::Merged),
            Some(&tx),
        )
        .unwrap();
        // Disconnected emitter fails open without erroring PR link tracking.
        let dead = AnalyticsEmitter::disconnected_for_test();
        upsert_with_analytics(
            &mut links,
            &pr(43),
            "thr_a",
            "2026-12-25T03:00:00Z",
            None,
            Some(PrTransition::Closed),
            Some(&dead),
        )
        .unwrap();
        tx.flush_for_test();

        let sc = AnalyticsStore::for_state_dir(state.path())
            .query_scorecard(&ScorecardQuery {
                window_label: "7d".into(),
                start_day: 20261220,
                end_day: 20261225,
                repo: Some("o/r".into()),
                group_by: GroupBy::None,
            })
            .unwrap();
        assert_eq!(sc.data_completeness.merged_prs, 1);
        let p50 = sc.cycle_time_minutes.p50.expect("cycle time p50 recorded");
        assert!((54..=66).contains(&p50), "expected ~60m p50, got {p50}");
    }
}
