//! Deterministic per-project thread and backlog queue counts for `/v1/projects`.
use super::{SessionService, thread_ownership};
use crate::{
    backlog::{ActiveBacklogRow, Ledger},
    threads::{ThreadMetadata, ThreadStore},
};
use serde::Serialize;
use serde_json::Value;
use std::{
    cell::LazyCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ops::Deref,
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

pub(super) fn linked_id(row: &Value) -> Option<&str> {
    ["thread_id", "id"]
        .into_iter()
        .filter_map(|key| row[key].as_str().map(str::trim))
        .find(|id| !id.is_empty())
}

// One request-local index covers both legacy assignments and manual links.
// A missing file is empty. An unreadable file cannot disprove a lead's ownership.
#[derive(Default)]
struct T3Inventory {
    by_project: HashMap<String, Vec<String>>,
    inactive: HashSet<String>,
}

fn read_t3_inventory(dir: &Path, overlay_manual: bool) -> Option<T3Inventory> {
    let mut inventory = T3Inventory::default();
    for (id, row) in thread_ownership::links(dir).ok()? {
        if row["deleted"] == true || row["archived"] == true {
            // Like the bridge overlay, hide manual references even after release.
            if overlay_manual {
                inventory.inactive.insert(format!("t3:{id}"));
            }
        } else if let Some(project) = row["project_id"].as_str()
            && crate::t3_chat::valid(&id)
        {
            inventory
                .by_project
                .entry(project.to_owned())
                .or_default()
                .push(format!("t3:{id}"));
        }
    }
    Some(inventory)
}

fn build_matcher(
    row: &Value,
    archived: &HashSet<&str>,
    inventory: Option<&T3Inventory>,
) -> Option<ProjectMatcher> {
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
        if archived.contains(id.as_str()) || inventory.is_some_and(|t3| t3.inactive.contains(id)) {
            inactive_thread_ids.insert(id.clone());
        }
    }
    if let Some(inventory) = inventory {
        let owned = inventory
            .by_project
            .get(&id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        // A T3 appointment always creates an ownership record. An archived
        // appointment must not reappear via a manual link or UI placeholder.
        if let Some(lead) = main_thread_id.as_ref()
            && lead.starts_with("t3:")
            && !owned.contains(lead)
        {
            inactive_thread_ids.insert(lead.clone());
        }
        linked_thread_ids.extend(owned.iter().cloned());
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

/// First matcher index per project ID and per lead thread ID.
struct MatcherIndex<'a> {
    by_id: HashMap<&'a str, usize>,
    by_lead: HashMap<&'a str, usize>,
}

impl<'a> MatcherIndex<'a> {
    fn new(matchers: &'a [ProjectMatcher]) -> Self {
        let mut by_id = HashMap::with_capacity(matchers.len());
        let mut by_lead = HashMap::with_capacity(matchers.len());
        for (idx, m) in matchers.iter().enumerate() {
            by_id.entry(m.id.as_str()).or_insert(idx);
            if let Some(lead) = m.main_thread_id.as_deref() {
                by_lead.entry(lead).or_insert(idx);
            }
        }
        Self { by_id, by_lead }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectMatch {
    None,
    Unique(usize),
    Ambiguous,
}

impl ProjectMatch {
    fn find(matchers: &[ProjectMatcher], mut hit: impl FnMut(&ProjectMatcher) -> bool) -> Self {
        let mut hits = (0..matchers.len()).filter(|&idx| hit(&matchers[idx]));
        match (hits.next(), hits.next()) {
            (None, _) => Self::None,
            (Some(idx), None) => Self::Unique(idx),
            (Some(_), Some(_)) => Self::Ambiguous,
        }
    }

    fn unique(self) -> Option<usize> {
        match self {
            Self::Unique(idx) => Some(idx),
            Self::None | Self::Ambiguous => None,
        }
    }
}

fn match_thread_to_project(
    thread: &ThreadMetadata,
    matchers: &[ProjectMatcher],
    index: &MatcherIndex<'_>,
) -> Option<usize> {
    if let Some(&idx) = thread
        .project_id
        .as_deref()
        .and_then(|pid| index.by_id.get(pid))
        .or_else(|| index.by_lead.get(thread.id.as_str()))
    {
        return Some(idx);
    }
    if thread.project_id.is_some() {
        return None;
    }
    let haystack = format!("{} {}", thread.id, thread.title).to_ascii_lowercase();
    ProjectMatch::find(matchers, |m| {
        m.exact_keys
            .iter()
            .chain(&m.name_terms)
            .any(|term| term.len() >= 3 && haystack.contains(term.as_str()))
    })
    .unique()
}

/// `title_low` is the lowercase item title. It is built only if the title is needed.
fn match_backlog_to_project(
    item: &ActiveBacklogRow,
    matchers: &[ProjectMatcher],
    title_low: &impl Deref<Target = String>,
) -> Option<usize> {
    let repo_low = item.repo.trim().to_ascii_lowercase();
    let repo_leaf = repo_low
        .rsplit_once('/')
        .map(|(_, leaf)| leaf.trim())
        .unwrap_or(repo_low.as_str());

    if !repo_low.is_empty() {
        let repo_match = ProjectMatch::find(matchers, |m| {
            m.exact_keys.contains(&repo_low) || m.exact_keys.contains(repo_leaf)
        });
        if repo_match != ProjectMatch::None {
            return repo_match.unique();
        }
    }

    if let Some(wt) = item.worktree.as_deref() {
        let wt_low = wt.to_ascii_lowercase();
        let segments: HashSet<&str> = wt_low
            .split(['/', '\\'])
            .map(str::trim)
            .filter(|s| s.len() >= 2)
            .collect();
        let worktree_match = ProjectMatch::find(matchers, |m| {
            m.exact_keys.iter().any(|k| segments.contains(k.as_str()))
        });
        if worktree_match != ProjectMatch::None {
            return worktree_match.unique();
        }
    }

    ProjectMatch::find(matchers, |m| {
        m.name_terms
            .iter()
            .any(|term| term.len() >= 3 && title_low.contains(term.as_str()))
    })
    .unique()
}

fn read_active_backlog_rows(dir: &Path) -> Result<Vec<ActiveBacklogRow>, &'static str> {
    Ledger::active_rows_readonly(dir, BACKLOG_READ_BUSY_TIMEOUT_MS)
        .map_err(|_| BACKLOG_UNAVAILABLE_CODE)
}

fn snapshot_thread_metadata(
    store_mutex: Option<&Mutex<ThreadStore>>,
) -> Option<Vec<ThreadMetadata>> {
    // The guard ends with this statement. Clones share the listing cache and the
    // store's file lock, so the scan below blocks no other user of the mutex.
    let store = store_mutex?.lock().ok()?.clone();
    store.list_summaries(None, None).ok()
}

pub(crate) fn compute(
    dir: &Path,
    rows: &[Value],
    sessions: Option<&SessionService>,
) -> BTreeMap<String, ProjectCounts> {
    if rows.is_empty() {
        return BTreeMap::new();
    }
    let store_mutex = sessions.map(SessionService::thread_store);
    compute_with_lock_and_reader(dir, store_mutex.as_deref(), rows, || {
        read_active_backlog_rows(dir)
    })
}

fn compute_with_lock_and_reader<F>(
    dir: &Path,
    store_mutex: Option<&Mutex<ThreadStore>>,
    rows: &[Value],
    read_backlog: F,
) -> BTreeMap<String, ProjectCounts>
where
    F: FnOnce() -> Result<Vec<ActiveBacklogRow>, &'static str>,
{
    // Snapshot only thread metadata and release the mutex BEFORE opening SQLite.
    let threads = snapshot_thread_metadata(store_mutex);
    let inventory = read_t3_inventory(dir, store_mutex.is_some_and(|store| !store.is_poisoned()));
    let backlog = read_backlog();
    compute_with_metadata(rows, threads.as_deref(), inventory.as_ref(), backlog)
}

fn compute_with_metadata(
    rows: &[Value],
    threads: Option<&[ThreadMetadata]>,
    inventory: Option<&T3Inventory>,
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
        .collect();
    let matchers: Vec<ProjectMatcher> = rows
        .iter()
        .filter_map(|row| build_matcher(row, &archived, inventory))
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
        let index = MatcherIndex::new(&matchers);
        for thread in threads.iter().filter(|t| !t.archived) {
            if let Some(idx) = match_thread_to_project(thread, &matchers, &index) {
                counts[idx].daemon_threads += 1;
                if !matchers[idx].linked_thread_ids.contains(&thread.id) {
                    counts[idx].threads += 1;
                }
            }
        }
    }

    if let Some(items) = backlog_rows {
        for item in items {
            let title_low = LazyCell::new(|| item.title.to_ascii_lowercase());
            if let Some(idx) = match_backlog_to_project(&item, &matchers, &title_low) {
                if let Some(count) = counts[idx].backlog_items.as_mut() {
                    *count += 1;
                }
                if !matchers[idx].manual_queue_ids.contains(&item.id)
                    && !matchers[idx].manual_queue_titles.contains(title_low.trim())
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
#[path = "project_counts_behavior_tests.rs"]
mod tests;
