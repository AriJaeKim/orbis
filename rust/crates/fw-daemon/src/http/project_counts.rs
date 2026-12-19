//! Deterministic per-project thread and backlog queue counts for `/v1/projects`.
use super::{SessionService, thread_ownership};
use crate::{
    backlog::{ActiveBacklogRow, Ledger},
    threads::{ThreadMetadata, ThreadStore},
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
    sync::Mutex,
};

const BACKLOG_READ_BUSY_TIMEOUT_MS: u64 = 50;
const BACKLOG_UNAVAILABLE_CODE: &str = "backlog_unavailable";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ProjectCounts {
    pub threads: usize,
    pub queue: usize,
    pub daemon_threads: usize,
    // Let a partial bridge page add only IDs outside this snapshot.
    pub t3_thread_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inactive_thread_ids: Vec<String>,
    pub backlog_items: Option<usize>,
    pub backlog_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backlog_error: Option<&'static str>,
}

#[derive(Debug, Clone)]
struct ProjectMatcher {
    id: String,
    main_thread_id: Option<String>,
    exact_keys: HashSet<String>,
    name_terms: HashSet<String>,
    linked_thread_ids: BTreeSet<String>,
    inactive_thread_ids: BTreeSet<String>,
    manual_queue_ids: HashSet<String>,
    manual_queue_titles: HashSet<String>,
    manual_queue_count: usize,
}

fn push_slug_variants(out: &mut HashSet<String>, raw: &str) {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() < 2 {
        return;
    }
    out.insert(trimmed.clone());
    if let Some((_, leaf)) = trimmed.rsplit_once('/') {
        let leaf = leaf.trim();
        if leaf.len() >= 2 {
            out.insert(leaf.to_owned());
        }
    }
    if let Some((_, leaf)) = trimmed.rsplit_once('\\') {
        let leaf = leaf.trim();
        if leaf.len() >= 2 {
            out.insert(leaf.to_owned());
        }
    }
}

fn linked_id(row: &Value) -> Option<&str> {
    ["thread_id", "id"]
        .into_iter()
        .filter_map(|key| row[key].as_str().map(str::trim))
        .find(|id| !id.is_empty())
}

// A manual link can outlive its appointment. Project the referenced IDs through
// the local inventory overlay once, even if no T3 page has loaded. The overlay
// removes deleted records and marks archived ones, leaving unowned links intact.
fn inactive_manual_links(svc: &SessionService, rows: &[Value]) -> HashSet<String> {
    let mut ids: HashSet<_> = rows
        .iter()
        .filter_map(|p| p["threads"].as_array())
        .flatten()
        .filter_map(linked_id)
        .filter_map(|id| id.strip_prefix("t3:"))
        .collect();
    if ids.is_empty() {
        return HashSet::new();
    }
    let threads: Vec<_> = ids.iter().map(|id| serde_json::json!({"id": id})).collect();
    let response = thread_ownership::inventory(Some(svc), serde_json::json!({"threads": threads}));
    let Ok(data) = serde_json::from_slice::<Value>(&response.body) else {
        return HashSet::new();
    };
    let Some(overlaid) = data["threads"].as_array() else {
        return HashSet::new();
    };
    for t in overlaid {
        if t["archived"] != true
            && let Some(id) = t["id"].as_str()
        {
            ids.remove(id);
        }
    }
    ids.into_iter().map(|id| format!("t3:{id}")).collect()
}

fn build_matcher(dir: &Path, row: &Value, archived: &HashSet<&str>) -> Option<ProjectMatcher> {
    let id = row["id"].as_str()?.trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let main_thread_id = row["orchestrator_thread_id"]
        .as_str()
        .or_else(|| row["mainThreadId"].as_str())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let mut exact_keys = HashSet::new();
    let mut name_terms = HashSet::new();
    push_slug_variants(&mut exact_keys, &id);

    if let Some(ws) = row["workspace"].as_str().filter(|s| !s.trim().is_empty()) {
        push_slug_variants(&mut exact_keys, ws);
    }

    if let Some(tag) = row["repoTag"].as_str() {
        for part in tag.split(['·', '|', ',', ';']) {
            let clean = part.trim();
            if clean.eq_ignore_ascii_case("workspace")
                || clean.eq_ignore_ascii_case("active threads")
            {
                continue;
            }
            push_slug_variants(&mut exact_keys, clean);
        }
    }

    if let Some(terms) = row["matchTerms"].as_array() {
        for term in terms.iter().filter_map(Value::as_str) {
            push_slug_variants(&mut exact_keys, term);
            let low = term.trim().to_ascii_lowercase();
            if low.len() >= 3 {
                name_terms.insert(low);
            }
        }
    }

    if let Some(name) = row["name"].as_str() {
        let low = name.trim().to_ascii_lowercase();
        if low.len() >= 3 {
            name_terms.insert(low);
        }
        for part in name.split(['/', '·', '|', '(', ')']) {
            let clean = part.trim().to_ascii_lowercase();
            if clean.len() >= 3 {
                name_terms.insert(clean.clone());
                exact_keys.insert(clean);
            }
        }
    }

    let mut linked_thread_ids = BTreeSet::new();
    let mut inactive_thread_ids = BTreeSet::new();
    for t in row["threads"].as_array().into_iter().flatten() {
        // The row ID identifies the link, not the linked thread.
        let Some(id) = linked_id(t) else {
            continue;
        };
        if t["archived"] == true || t["deleted"] == true {
            inactive_thread_ids.insert(id.to_owned());
        } else {
            linked_thread_ids.insert(id.to_owned());
        }
    }

    for id in linked_thread_ids.iter().chain(&main_thread_id) {
        if archived.contains(id.as_str()) {
            inactive_thread_ids.insert(id.clone());
        }
    }
    if let Ok(owned) = thread_ownership::project_thread_ids(dir, &id) {
        // A T3 appointment always creates an ownership record. An archived
        // appointment must not reappear via a manual link or UI placeholder.
        if let Some(lead) = main_thread_id.as_ref()
            && lead.starts_with("t3:")
            && !owned.contains(lead)
        {
            inactive_thread_ids.insert(lead.clone());
        }
        linked_thread_ids.extend(owned);
    }
    linked_thread_ids.retain(|id| !inactive_thread_ids.contains(id));

    let mut manual_queue_ids = HashSet::new();
    let mut manual_queue_titles = HashSet::new();
    let manual_queue = row["queue"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut manual_queue_count = 0usize;
    for q in manual_queue {
        let status = q["status"]
            .as_str()
            .unwrap_or("queued")
            .to_ascii_lowercase();
        if matches!(
            status.as_str(),
            "done" | "dropped" | "cancelled" | "completed"
        ) {
            continue;
        }
        manual_queue_count += 1;
        if let Some(qid) = q["id"].as_str().filter(|s| !s.trim().is_empty()) {
            manual_queue_ids.insert(qid.trim().to_owned());
        }
        if let Some(title) = q["title"].as_str().filter(|s| !s.trim().is_empty()) {
            manual_queue_titles.insert(title.trim().to_ascii_lowercase());
        }
    }

    Some(ProjectMatcher {
        id,
        main_thread_id,
        exact_keys,
        name_terms,
        linked_thread_ids,
        manual_queue_ids,
        manual_queue_titles,
        inactive_thread_ids,
        manual_queue_count,
    })
}

fn match_thread_to_project(thread: &ThreadMetadata, matchers: &[ProjectMatcher]) -> Option<usize> {
    if let Some(pid) = thread.project_id.as_deref()
        && let Some(idx) = matchers.iter().position(|m| m.id == pid)
    {
        return Some(idx);
    }
    if let Some(idx) = matchers
        .iter()
        .position(|m| m.main_thread_id.as_deref() == Some(thread.id.as_str()))
    {
        return Some(idx);
    }
    if thread.project_id.is_some() {
        return None;
    }
    let haystack = format!("{} {}", thread.id, thread.title).to_ascii_lowercase();
    let mut matched = None;
    for (idx, m) in matchers.iter().enumerate() {
        let hit = m
            .exact_keys
            .iter()
            .chain(m.name_terms.iter())
            .any(|term| term.len() >= 3 && haystack.contains(term.as_str()));
        if hit {
            if matched.is_some() {
                return None;
            }
            matched = Some(idx);
        }
    }
    matched
}

fn match_backlog_to_project(item: &ActiveBacklogRow, matchers: &[ProjectMatcher]) -> Option<usize> {
    let repo_low = item.repo.trim().to_ascii_lowercase();
    let repo_leaf = repo_low
        .rsplit_once('/')
        .map(|(_, leaf)| leaf.trim())
        .unwrap_or(repo_low.as_str());

    if !repo_low.is_empty() {
        let mut exact = None;
        for (idx, m) in matchers.iter().enumerate() {
            if m.exact_keys.contains(&repo_low) || m.exact_keys.contains(repo_leaf) {
                if exact.is_some() {
                    return None;
                }
                exact = Some(idx);
            }
        }
        if exact.is_some() {
            return exact;
        }
    }

    if let Some(wt) = item.worktree.as_deref() {
        let wt_low = wt.to_ascii_lowercase();
        let segments: HashSet<&str> = wt_low
            .split(['/', '\\'])
            .map(str::trim)
            .filter(|s| s.len() >= 2)
            .collect();
        let mut wt_match = None;
        for (idx, m) in matchers.iter().enumerate() {
            if m.exact_keys.iter().any(|k| segments.contains(k.as_str())) {
                if wt_match.is_some() {
                    return None;
                }
                wt_match = Some(idx);
            }
        }
        if wt_match.is_some() {
            return wt_match;
        }
    }

    let title_low = item.title.to_ascii_lowercase();
    let mut title_match = None;
    for (idx, m) in matchers.iter().enumerate() {
        if m.name_terms
            .iter()
            .any(|term| term.len() >= 3 && title_low.contains(term.as_str()))
        {
            if title_match.is_some() {
                return None;
            }
            title_match = Some(idx);
        }
    }
    title_match
}

fn read_active_backlog_rows(dir: &Path) -> Result<Vec<ActiveBacklogRow>, &'static str> {
    Ledger::active_rows_readonly(dir, BACKLOG_READ_BUSY_TIMEOUT_MS)
        .map_err(|_| BACKLOG_UNAVAILABLE_CODE)
}

fn snapshot_thread_metadata(
    store_mutex: Option<&Mutex<ThreadStore>>,
) -> Option<Vec<ThreadMetadata>> {
    let store = store_mutex?.lock().ok()?;
    let threads = store.list_metadata().ok()?;
    drop(store);
    Some(threads)
}

pub(crate) fn compute(
    dir: &Path,
    rows: &[Value],
    sessions: Option<&SessionService>,
) -> BTreeMap<String, ProjectCounts> {
    let store_mutex = sessions.map(SessionService::thread_store);
    let inactive = sessions
        .map(|svc| inactive_manual_links(svc, rows))
        .unwrap_or_default();
    compute_with_lock_and_reader(dir, store_mutex.as_deref(), rows, &inactive, || {
        read_active_backlog_rows(dir)
    })
}

fn compute_with_lock_and_reader<F>(
    dir: &Path,
    store_mutex: Option<&Mutex<ThreadStore>>,
    rows: &[Value],
    inactive: &HashSet<String>,
    read_backlog: F,
) -> BTreeMap<String, ProjectCounts>
where
    F: FnOnce() -> Result<Vec<ActiveBacklogRow>, &'static str>,
{
    // Snapshot only thread metadata and release the mutex BEFORE opening SQLite.
    let threads = snapshot_thread_metadata(store_mutex);
    let backlog = read_backlog();
    compute_with_metadata(dir, rows, threads.as_deref(), inactive, backlog)
}

fn compute_with_metadata(
    dir: &Path,
    rows: &[Value],
    threads: Option<&[ThreadMetadata]>,
    inactive: &HashSet<String>,
    backlog: Result<Vec<ActiveBacklogRow>, &'static str>,
) -> BTreeMap<String, ProjectCounts> {
    let (backlog_available, backlog_error, backlog_rows) = match backlog {
        Ok(items) => (true, None, Some(items)),
        Err(code) => (false, Some(code), None),
    };
    let archived: HashSet<&str> = threads
        .unwrap_or_default()
        .iter()
        .filter(|t| t.archived)
        .map(|t| t.id.as_str())
        .chain(inactive.iter().map(String::as_str))
        .collect();
    let matchers: Vec<ProjectMatcher> = rows
        .iter()
        .filter_map(|row| build_matcher(dir, row, &archived))
        .collect();
    let mut counts: Vec<ProjectCounts> = matchers
        .iter()
        .map(|m| ProjectCounts {
            threads: m.linked_thread_ids.len(),
            queue: m.manual_queue_count,
            daemon_threads: 0,
            t3_thread_ids: m
                .linked_thread_ids
                .iter()
                .filter(|id| id.starts_with("t3:"))
                .cloned()
                .collect(),
            inactive_thread_ids: m.inactive_thread_ids.iter().cloned().collect(),
            backlog_items: backlog_available.then_some(0),
            backlog_available,
            backlog_error,
        })
        .collect();

    if let Some(threads) = threads {
        for thread in threads.iter().filter(|t| !t.archived) {
            if let Some(idx) = match_thread_to_project(thread, &matchers) {
                counts[idx].daemon_threads += 1;
                if !matchers[idx].linked_thread_ids.contains(&thread.id) {
                    counts[idx].threads += 1;
                }
            }
        }
    }

    if let Some(items) = backlog_rows {
        for item in items {
            if let Some(idx) = match_backlog_to_project(&item, &matchers) {
                if let Some(count) = counts[idx].backlog_items.as_mut() {
                    *count += 1;
                }
                let title_low = item.title.trim().to_ascii_lowercase();
                if !matchers[idx].manual_queue_ids.contains(&item.id)
                    && !matchers[idx].manual_queue_titles.contains(&title_low)
                {
                    counts[idx].queue += 1;
                }
            }
        }
    }

    matchers
        .into_iter()
        .zip(counts)
        .map(|(m, c)| (m.id, c))
        .collect()
}

#[cfg(test)]
#[path = "project_counts_tests.rs"]
mod mixed_threads;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::{NewMessage, NewThread};
    use chrono::Utc;
    use serde_json::json;
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicBool, Ordering},
    };

    fn sample_rows() -> Vec<Value> {
        vec![
            json!({
                "id": "orbis",
                "name": "Fleet Watch / Orbis",
                "workspace": "claude-usage-watch",
                "repoTag": "AriJaeKim/orbis · Workspace",
                "orchestrator_thread_id": "proj_orbis",
                "threads": [{"id": "proj_orbis", "title": "Fleet Watch / Orbis"}],
                "queue": [{"id": "q-1", "title": "Manual task", "status": "queued"}]
            }),
            json!({
                "id": "elnath",
                "name": "Elnath",
                "workspace": "elnath",
                "repoTag": "elnath · Workspace",
                "threads": [],
                "queue": []
            }),
        ]
    }

    fn seed_threads(store: &ThreadStore) {
        let now = Utc::now();
        store
            .ensure_project_thread_at("orbis", Some("Fleet Watch / Orbis"), now)
            .unwrap();
        let extra = store
            .create_thread(
                NewThread {
                    id: Some("thr_orbis_extra".into()),
                    title: "Fix Orbis queue".into(),
                    provider: "codex".into(),
                    model: "auto".into(),
                    project_id: Some("orbis".into()),
                },
                now,
            )
            .unwrap();
        store
            .append_message(
                &extra.id,
                NewMessage {
                    id: None,
                    role: "assistant".into(),
                    content: "x".repeat(4096),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
        store
            .create_thread(
                NewThread {
                    id: Some("thr_unassigned_elnath".into()),
                    title: "Elnath shader pass".into(),
                    provider: "claude".into(),
                    model: "auto".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
        let archived = store
            .create_thread(
                NewThread {
                    id: Some("thr_orbis_archived".into()),
                    title: "Old Orbis thread".into(),
                    provider: "claude".into(),
                    model: "auto".into(),
                    project_id: Some("orbis".into()),
                },
                now,
            )
            .unwrap();
        store
            .patch_thread(
                &archived.id,
                crate::threads::ThreadPatch {
                    archived: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    fn compute_with_store(
        dir: &Path,
        rows: &[Value],
        store: Option<&ThreadStore>,
    ) -> BTreeMap<String, ProjectCounts> {
        let threads = store.and_then(|s| s.list_metadata().ok());
        compute_with_metadata(
            dir,
            rows,
            threads.as_deref(),
            &HashSet::new(),
            read_active_backlog_rows(dir),
        )
    }

    #[test]
    fn computes_thread_and_backlog_counts_deterministically() {
        let dir = crate::storage::tests::temp_root("project-counts");
        let store = ThreadStore::open(&dir).unwrap();
        seed_threads(&store);

        let mut ledger = Ledger::open(&dir).unwrap();
        ledger
            .upsert(&crate::backlog::Entry {
                repo: "AriJaeKim/orbis".into(),
                title: "Fix project counts".into(),
                priority: Some("P2".into()),
                status: Some("todo".into()),
                owner: None,
                source: Some("test".into()),
                branch: None,
                worktree: None,
                pr_number: None,
                head_sha: None,
                notes: None,
            })
            .unwrap();
        ledger
            .upsert(&crate::backlog::Entry {
                repo: "elnath".into(),
                title: "Elnath map gen".into(),
                priority: Some("P2".into()),
                status: Some("in_progress".into()),
                owner: None,
                source: Some("test".into()),
                branch: None,
                worktree: None,
                pr_number: None,
                head_sha: None,
                notes: None,
            })
            .unwrap();
        drop(ledger);

        let rows = sample_rows();
        let counts = compute_with_store(&dir, &rows, Some(&store));
        assert_eq!(counts["orbis"].daemon_threads, 2);
        assert_eq!(counts["orbis"].threads, 2);
        assert_eq!(counts["orbis"].backlog_items, Some(1));
        assert!(counts["orbis"].backlog_available);
        assert_eq!(counts["orbis"].backlog_error, None);
        assert_eq!(counts["orbis"].queue, 2);

        assert_eq!(counts["elnath"].daemon_threads, 1);
        assert_eq!(counts["elnath"].threads, 1);
        assert_eq!(counts["elnath"].backlog_items, Some(1));
        assert!(counts["elnath"].backlog_available);
        assert_eq!(counts["elnath"].backlog_error, None);
        assert_eq!(counts["elnath"].queue, 1);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn valid_empty_backlog_db_reports_available_zero() {
        let dir = crate::storage::tests::temp_root("project-counts-empty-db");
        let store = ThreadStore::open(&dir).unwrap();
        seed_threads(&store);
        let ledger = Ledger::open(&dir).unwrap();
        drop(ledger);

        let rows = sample_rows();
        let counts = compute_with_store(&dir, &rows, Some(&store));
        assert_eq!(counts["orbis"].daemon_threads, 2);
        assert_eq!(counts["orbis"].threads, 2);
        assert_eq!(counts["orbis"].backlog_items, Some(0));
        assert!(counts["orbis"].backlog_available);
        assert_eq!(counts["orbis"].backlog_error, None);
        assert_eq!(counts["orbis"].queue, 1);

        assert_eq!(counts["elnath"].backlog_items, Some(0));
        assert!(counts["elnath"].backlog_available);
        assert_eq!(counts["elnath"].queue, 0);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_backlog_db_propagates_unavailable_with_partial_results() {
        let dir = crate::storage::tests::temp_root("project-counts-missing-db");
        let store = ThreadStore::open(&dir).unwrap();
        seed_threads(&store);

        let rows = sample_rows();
        let counts = compute_with_store(&dir, &rows, Some(&store));
        assert_eq!(counts["orbis"].daemon_threads, 2);
        assert_eq!(counts["orbis"].threads, 2);
        assert_eq!(counts["orbis"].queue, 1);
        assert_eq!(counts["orbis"].backlog_items, None);
        assert!(!counts["orbis"].backlog_available);
        assert_eq!(
            counts["orbis"].backlog_error,
            Some(BACKLOG_UNAVAILABLE_CODE)
        );

        assert_eq!(counts["elnath"].daemon_threads, 1);
        assert_eq!(counts["elnath"].threads, 1);
        assert_eq!(counts["elnath"].queue, 0);
        assert_eq!(counts["elnath"].backlog_items, None);
        assert!(!counts["elnath"].backlog_available);

        let serialized = serde_json::to_value(&counts["orbis"]).unwrap();
        assert!(serialized["backlog_items"].is_null());
        assert_eq!(serialized["backlog_available"], false);
        assert_eq!(serialized["backlog_error"], BACKLOG_UNAVAILABLE_CODE);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_backlog_db_propagates_unavailable_with_partial_results() {
        let dir = crate::storage::tests::temp_root("project-counts-corrupt-db");
        let store = ThreadStore::open(&dir).unwrap();
        seed_threads(&store);
        std::fs::write(dir.join("backlog.sqlite3"), b"not a valid sqlite database").unwrap();

        let rows = sample_rows();
        let counts = compute_with_store(&dir, &rows, Some(&store));
        assert_eq!(counts["orbis"].daemon_threads, 2);
        assert_eq!(counts["orbis"].threads, 2);
        assert_eq!(counts["orbis"].queue, 1);
        assert_eq!(counts["orbis"].backlog_items, None);
        assert!(!counts["orbis"].backlog_available);
        assert_eq!(
            counts["orbis"].backlog_error,
            Some(BACKLOG_UNAVAILABLE_CODE)
        );

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn locked_backlog_db_propagates_unavailable_then_recovers() {
        let dir = crate::storage::tests::temp_root("project-counts-locked-db");
        let store = ThreadStore::open(&dir).unwrap();
        seed_threads(&store);

        let mut ledger = Ledger::open(&dir).unwrap();
        ledger
            .upsert(&crate::backlog::Entry {
                repo: "AriJaeKim/orbis".into(),
                title: "Locked backlog item".into(),
                priority: Some("P1".into()),
                status: Some("todo".into()),
                owner: None,
                source: Some("test".into()),
                branch: None,
                worktree: None,
                pr_number: None,
                head_sha: None,
                notes: None,
            })
            .unwrap();
        drop(ledger);

        let locker = rusqlite::Connection::open(dir.join("backlog.sqlite3")).unwrap();
        locker
            .execute_batch("PRAGMA journal_mode = DELETE; BEGIN EXCLUSIVE;")
            .unwrap();

        let rows = sample_rows();
        let locked_counts = compute_with_store(&dir, &rows, Some(&store));
        assert_eq!(locked_counts["orbis"].daemon_threads, 2);
        assert_eq!(locked_counts["orbis"].threads, 2);
        assert_eq!(locked_counts["orbis"].queue, 1);
        assert_eq!(locked_counts["orbis"].backlog_items, None);
        assert!(!locked_counts["orbis"].backlog_available);
        assert_eq!(
            locked_counts["orbis"].backlog_error,
            Some(BACKLOG_UNAVAILABLE_CODE)
        );

        locker.execute_batch("ROLLBACK;").unwrap();
        drop(locker);

        let recovered = compute_with_store(&dir, &rows, Some(&store));
        assert!(recovered["orbis"].backlog_available);
        assert_eq!(recovered["orbis"].backlog_items, Some(1));
        assert_eq!(recovered["orbis"].backlog_error, None);
        assert_eq!(recovered["orbis"].queue, 2);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn releases_thread_store_mutex_before_backlog_read_and_allows_concurrent_access() {
        let dir = crate::storage::tests::temp_root("project-counts-concurrency");
        let store = ThreadStore::open(&dir).unwrap();
        seed_threads(&store);
        let store_mutex = Arc::new(Mutex::new(store));
        let rows = sample_rows();

        // 1. Deterministic proof: mutex is unlocked while backlog reader executes.
        let lock_was_free = Arc::new(AtomicBool::new(false));
        let lock_probe = Arc::clone(&store_mutex);
        let flag = Arc::clone(&lock_was_free);
        let counts =
            compute_with_lock_and_reader(&dir, Some(&store_mutex), &rows, &HashSet::new(), || {
                let guard = lock_probe.try_lock();
                flag.store(guard.is_ok(), Ordering::SeqCst);
                drop(guard);
                Err(BACKLOG_UNAVAILABLE_CODE)
            });
        assert!(
            lock_was_free.load(Ordering::SeqCst),
            "thread_store mutex must be released before opening backlog SQLite DB"
        );
        assert_eq!(counts["orbis"].daemon_threads, 2);
        assert_eq!(counts["orbis"].backlog_items, None);
        assert!(!counts["orbis"].backlog_available);

        // 2. Concurrent thread access while backlog read is in flight.
        let barrier = Arc::new(Barrier::new(2));
        let worker_mutex = Arc::clone(&store_mutex);
        let worker_barrier = Arc::clone(&barrier);
        let worker = std::thread::spawn(move || {
            worker_barrier.wait();
            let guard = worker_mutex.lock().unwrap();
            guard
                .create_thread(
                    NewThread {
                        id: Some("thr_orbis_concurrent".into()),
                        title: "Concurrent Orbis thread".into(),
                        provider: "codex".into(),
                        model: "auto".into(),
                        project_id: Some("orbis".into()),
                    },
                    Utc::now(),
                )
                .unwrap();
        });

        let main_barrier = Arc::clone(&barrier);
        let _ =
            compute_with_lock_and_reader(&dir, Some(&store_mutex), &rows, &HashSet::new(), || {
                main_barrier.wait();
                read_active_backlog_rows(&dir)
            });
        worker.join().unwrap();

        let after =
            compute_with_lock_and_reader(&dir, Some(&store_mutex), &rows, &HashSet::new(), || {
                read_active_backlog_rows(&dir)
            });
        assert_eq!(after["orbis"].daemon_threads, 3);
        assert_eq!(after["orbis"].threads, 3);
        assert_eq!(after["orbis"].backlog_items, None);
        assert!(!after["orbis"].backlog_available);

        std::fs::remove_dir_all(dir).unwrap();
    }
}
