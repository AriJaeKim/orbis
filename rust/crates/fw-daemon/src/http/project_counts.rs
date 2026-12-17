//! Deterministic per-project thread and backlog queue counts for `/v1/projects`.
use super::SessionService;
use crate::{
    storage::{regular_exists_no_follow, verify_dir_no_reparse},
    threads::ThreadRecord,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ProjectCounts {
    pub threads: usize,
    pub queue: usize,
    pub daemon_threads: usize,
    pub backlog_items: usize,
}

#[derive(Debug, Clone)]
struct ProjectMatcher {
    id: String,
    main_thread_id: Option<String>,
    exact_keys: HashSet<String>,
    name_terms: HashSet<String>,
    manual_thread_ids: HashSet<String>,
    manual_queue_ids: HashSet<String>,
    manual_queue_titles: HashSet<String>,
    manual_threads_count: usize,
    manual_queue_count: usize,
}

#[derive(Debug, Clone)]
struct BacklogRow {
    id: String,
    title: String,
    repo: String,
    worktree: Option<String>,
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

fn build_matcher(row: &Value) -> Option<ProjectMatcher> {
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

    let mut manual_thread_ids = HashSet::new();
    let manual_threads = row["threads"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    for t in manual_threads {
        for key in ["thread_id", "id"] {
            if let Some(val) = t[key].as_str().filter(|s| !s.trim().is_empty()) {
                manual_thread_ids.insert(val.trim().to_owned());
            }
        }
    }

    let mut manual_queue_ids = HashSet::new();
    let mut manual_queue_titles = HashSet::new();
    let manual_queue = row["queue"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut manual_queue_count = 0usize;
    for q in manual_queue {
        let status = q["status"].as_str().unwrap_or("queued").to_ascii_lowercase();
        if matches!(status.as_str(), "done" | "dropped" | "cancelled" | "completed") {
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
        manual_thread_ids,
        manual_queue_ids,
        manual_queue_titles,
        manual_threads_count: manual_threads.len(),
        manual_queue_count,
    })
}

fn match_thread_to_project(thread: &ThreadRecord, matchers: &[ProjectMatcher]) -> Option<usize> {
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

fn match_backlog_to_project(item: &BacklogRow, matchers: &[ProjectMatcher]) -> Option<usize> {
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

fn read_active_backlog_rows(dir: &Path) -> Vec<BacklogRow> {
    use rusqlite::{Connection, OpenFlags};
    let path = dir.join("backlog.sqlite3");
    if !matches!(regular_exists_no_follow(&path), Ok(true)) {
        return Vec::new();
    }
    if verify_dir_no_reparse(dir).is_err() {
        return Vec::new();
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        if regular_exists_no_follow(&dir.join(format!("backlog.sqlite3{suffix}"))).is_err() {
            return Vec::new();
        }
    }
    let Ok(db) = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ) else {
        return Vec::new();
    };
    let _ = db.busy_timeout(std::time::Duration::ZERO);
    let Ok(mut stmt) = db.prepare(
        "SELECT id, title, repo, worktree FROM backlog_items
         WHERE terminal_receipt_json IS NULL
           AND LOWER(COALESCE(status, 'todo')) NOT IN ('done', 'dropped', 'cancelled', 'completed')",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok(BacklogRow {
            id: row.get(0)?,
            title: row.get(1)?,
            repo: row.get(2)?,
            worktree: row.get(3)?,
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

pub(crate) fn compute(
    dir: &Path,
    rows: &[Value],
    sessions: Option<&SessionService>,
) -> BTreeMap<String, ProjectCounts> {
    if let Some(svc) = sessions
        && let Ok(store) = svc.thread_store().lock()
    {
        return compute_with_store(dir, rows, Some(&store));
    }
    compute_with_store(dir, rows, None)
}

fn compute_with_store(
    dir: &Path,
    rows: &[Value],
    store: Option<&crate::threads::ThreadStore>,
) -> BTreeMap<String, ProjectCounts> {
    let matchers: Vec<ProjectMatcher> = rows
        .iter()
        .filter_map(build_matcher)
        .collect();
    let mut counts: Vec<ProjectCounts> = matchers
        .iter()
        .map(|m| ProjectCounts {
            threads: m.manual_threads_count,
            queue: m.manual_queue_count,
            daemon_threads: 0,
            backlog_items: 0,
        })
        .collect();

    if let Some(store) = store
        && let Ok(threads) = store.list_threads()
    {
        for thread in threads.into_iter().filter(|t| !t.archived) {
            if let Some(idx) = match_thread_to_project(&thread, &matchers) {
                counts[idx].daemon_threads += 1;
                if !matchers[idx].manual_thread_ids.contains(&thread.id) {
                    counts[idx].threads += 1;
                }
            }
        }
    }

    for item in read_active_backlog_rows(dir) {
        if let Some(idx) = match_backlog_to_project(&item, &matchers) {
            counts[idx].backlog_items += 1;
            let title_low = item.title.trim().to_ascii_lowercase();
            if !matchers[idx].manual_queue_ids.contains(&item.id)
                && !matchers[idx].manual_queue_titles.contains(&title_low)
            {
                counts[idx].queue += 1;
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
mod tests {
    use super::*;
    use crate::threads::{NewThread, ThreadStore};
    use chrono::Utc;
    use serde_json::json;

    #[test]
    fn computes_thread_and_backlog_counts_deterministically() {
        let dir = crate::storage::tests::temp_root("project-counts");
        let store = ThreadStore::open(&dir).unwrap();
        let now = Utc::now();
        store.ensure_project_thread_at("orbis", Some("Fleet Watch / Orbis"), now).unwrap();
        store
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

        let db = rusqlite::Connection::open(dir.join("backlog.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TABLE backlog_items (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                status TEXT NOT NULL,
                repo TEXT NOT NULL,
                worktree TEXT,
                terminal_receipt_json TEXT
            );
            INSERT INTO backlog_items VALUES
                ('BL-1', 'Fix project counts', 'todo', 'AriJaeKim/orbis', NULL, NULL),
                ('BL-2', 'Done item', 'done', 'AriJaeKim/orbis', NULL, NULL),
                ('BL-3', 'Terminal item', 'todo', 'AriJaeKim/orbis', NULL, '{\"ok\":true}'),
                ('BL-4', 'Elnath map gen', 'in_progress', 'elnath', NULL, NULL);",
        )
        .unwrap();
        drop(db);

        let rows = vec![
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
        ];

        let counts = compute_with_store(&dir, &rows, Some(&store));
        assert_eq!(counts["orbis"].daemon_threads, 2);
        assert_eq!(counts["orbis"].threads, 2);
        assert_eq!(counts["orbis"].backlog_items, 1);
        assert_eq!(counts["orbis"].queue, 2);

        assert_eq!(counts["elnath"].daemon_threads, 1);
        assert_eq!(counts["elnath"].threads, 1);
        assert_eq!(counts["elnath"].backlog_items, 1);
        assert_eq!(counts["elnath"].queue, 1);

        std::fs::remove_dir_all(dir).unwrap();
    }
}
