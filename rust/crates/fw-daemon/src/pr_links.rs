//! Thread-level PR links (`/v1/prs/links`).
//!
//! A link records that a thread follows a pull request. It is stored with the PR watches in
//! `pr_watches.json`, but it outlives the watch: unwatching, merging or closing the PR keeps
//! the link and its last observed state, so the thread still shows the PR.
#![forbid(unsafe_code)]

use crate::pr_watch::{PrLifecycle, PrRef, PrSnapshot, PrTransition, PrWatchError};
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
    if let Some(link) = links.iter_mut().find(|l| l.matches(pr, thread_id)) {
        apply(link, now, snapshot, event);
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
    apply(&mut link, now, snapshot, event);
    links.push(link);
    Ok(true)
}

/// Record a poll result on an existing link. Missing links stay missing.
pub(crate) fn observe(
    links: &mut [PrLink],
    pr: &PrRef,
    thread_id: &str,
    now: &str,
    snapshot: &PrSnapshot,
    event: Option<PrTransition>,
) {
    if let Some(link) = links.iter_mut().find(|l| l.matches(pr, thread_id)) {
        apply(link, now, Some(snapshot), event);
    }
}

fn apply(link: &mut PrLink, now: &str, snapshot: Option<&PrSnapshot>, event: Option<PrTransition>) {
    if let Some(snapshot) = snapshot {
        link.title = Some(snapshot.title.clone()).filter(|t| !t.is_empty());
        link.state = Some(snapshot.state);
        link.updated_at = Some(now.to_owned());
    }
    if event.is_some() {
        link.last_event = event;
    }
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
}
