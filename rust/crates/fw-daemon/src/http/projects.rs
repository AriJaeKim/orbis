use super::*;
use crate::{storage, workspace_routes::WorkspaceRoots};
use serde_json::Value;
use std::{path::Path, sync::Mutex, time::Duration};

pub(super) const LIMIT: usize = 512 * 1024;
pub(crate) const STORE_LIMIT: usize = 16 * 1024 * 1024;
static WRITE: Mutex<()> = Mutex::new(());

pub(crate) fn valid_store(rows: &[Value]) -> bool {
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    rows.iter()
        .all(|p| valid(p) && p["id"].as_str().is_some_and(|id| seen.insert(id)))
}

pub(crate) fn valid(p: &Value) -> bool {
    let id = p["id"].as_str().unwrap_or_default();
    crate::design_docs::validate_project_id(id).is_ok()
        && crate::threads::validate_project_id(id).is_ok()
        && p["name"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.len() <= 320)
        && p.get("priority")
            .is_none_or(|v| v.as_u64().is_some_and(|n| n <= 100))
        && [
            "docs",
            "timeline",
            "queue",
            "rules",
            "prompts",
            "threads",
            "milestones",
            "designDoc",
        ]
        .iter()
        .all(|k| {
            p.get(k)
                .is_none_or(|a| a.as_array().is_some_and(|v| v.iter().all(Value::is_object)))
        })
        && [
            "designText",
            "workspace",
            "goal",
            "orchestrator",
            "mode",
            "status",
            "repoTag",
        ]
        .iter()
        .all(|k| p.get(k).is_none_or(Value::is_string))
        && p.get("matchTerms")
            .is_none_or(|v| v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
        && ["archived", "pinnedProject", "pinnedOverview"]
            .iter()
            .all(|k| p.get(k).is_none_or(Value::is_boolean))
        && p.get("target").is_none_or(|t| {
            t.is_null()
                || ["provider", "model", "effort"].iter().all(|k| {
                    t[*k].as_str().is_some_and(|s| {
                        !s.trim().is_empty() && s.len() <= 160 && !s.chars().any(char::is_control)
                    })
                })
        })
}

pub(super) fn lock_writer(dir: &Path) -> Result<fw_core::storage::SidecarLock, Response> {
    let writer = fw_core::storage::lock_sidecar(
        &dir.join("projects.json.lock"),
        Duration::from_secs(2),
        Duration::from_millis(10),
    )
    .map_err(|_| error(503, "project_lock"))?;
    thread_ownership::recover_appointment(dir)?;
    Ok(writer)
}

pub(crate) fn read_projects(path: &Path) -> Result<Vec<Value>, Response> {
    match storage::regular_exists_no_follow(path) {
        Ok(false) => Ok(Vec::new()),
        Ok(true) => storage::read(path, STORE_LIMIT)
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok())
            .filter(|rows| valid_store(rows))
            .ok_or_else(|| error(500, "invalid_project_store")),
        Err(_) => Err(error(500, "unsafe_project_store")),
    }
}

// One writer owns the registry lock. An interrupted delete either left the row
// intact (cancel the intent) or committed its removal (retry the purge before
// accepting another mutation, especially a create reusing the same id).
const DELETE_INTENT: &str = "projects.json.deleting";

fn reconcile_delete(dir: &Path, rows: &[Value]) -> Result<Option<String>, Response> {
    let marker = dir.join(DELETE_INTENT);
    let failed = || error(503, "project_delete_pending");
    if !storage::regular_exists_no_follow(&marker).map_err(|_| failed())? {
        return Ok(None);
    }
    let id = String::from_utf8(storage::read(&marker, 320).map_err(|_| failed())?)
        .map_err(|_| failed())?;
    // A missing registry is not evidence that the project was deleted.
    if !storage::regular_exists_no_follow(&dir.join("projects.json")).map_err(|_| failed())? {
        return Err(failed());
    }
    let removed = !rows.iter().any(|row| row["id"] == id);
    if removed {
        thread_ownership::forget_project(dir, &id)?;
        crate::project_memory::delete_project_memories(dir, &id)
            .map_err(|_| error(503, "project_memory_unavailable"))?;
    }
    storage::remove_if_present(&marker).map_err(|_| failed())?;
    Ok(removed.then_some(id))
}

pub(super) fn commit_delete(
    dir: &Path,
    rows: &[Value],
    id: &str,
    save: impl FnOnce() -> std::io::Result<()>,
) -> Response {
    if storage::atomic(&dir.join(DELETE_INTENT), id.as_bytes(), None).is_err() || save().is_err() {
        return error(500, "project_write_failed");
    }
    match reconcile_delete(dir, rows) {
        Ok(_) => json_response(200, &json!({"ok":true})),
        Err(response) => response,
    }
}

// Reuse the canonical project feed so upgrading never forks an existing transcript.
fn backfill(dir: &Path, sessions: &SessionService, now: DateTime<Utc>) -> Result<Vec<Value>, Response> {
    let _writer = lock_writer(dir)?;
    let path = dir.join("projects.json");
    let mut rows = read_projects(&path)?;
    let store = sessions.thread_store();
    let store = store.lock().map_err(|_| error(500, "thread_lock"))?;
    for row in &mut rows {
        if row.get("orchestrator_thread_id").is_some() {
            continue;
        }
        // Older registries have only the UI alias. Preserve the appointment
        // (including a deliberate clear) before considering a new feed.
        if let Some(legacy) = row.get("mainThreadId")
            && (legacy.is_null() || legacy.as_str().is_some_and(|id| !id.trim().is_empty()))
        {
            row["orchestrator_thread_id"] = legacy.clone();
            continue;
        }
        let id = row["id"].as_str().unwrap();
        let tid = crate::threads::canonical_project_thread_id(id).map_err(|e| map_service_error(e.into()))?;
        store.ensure_project_thread_at(id, row["name"].as_str(), now)
            .map_err(|e| map_service_error(e.into()))?;
        row["orchestrator_thread_id"] = json!(tid);
        row["mainThreadId"] = json!(tid);
    }
    drop(store);
    let bytes = serde_json::to_vec(&rows).map_err(|_| error(500, "project_encoding"))?;
    if bytes.len() > STORE_LIMIT {
        return Err(error(413, "project_too_large"));
    }
    storage::atomic(&path, &bytes, None).map_err(|_| error(500, "project_write_failed"))?;
    Ok(rows)
}

fn workspace_allowed(
    roots: Option<&WorkspaceRoots>,
    policy: &fw_core::file_policy::FilePolicy,
    raw: &str,
) -> bool {
    let Some(roots) = roots else {
        return false;
    };
    if raw.trim() != raw {
        return false;
    }
    if roots.permits_project(raw, policy) {
        return true;
    }
    if !crate::personal_rag::valid_path(raw) {
        return false;
    }
    let candidate = Path::new(raw);
    if !candidate.is_absolute()
        || candidate.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
        || raw.split(['/', '\\']).any(|seg| matches!(seg, "." | ".."))
        || storage::verify_local_path(candidate, false).is_err()
        || !crate::file_policy::visible_path(candidate, policy)
        || storage::verify_dir_no_reparse(candidate).is_err()
    {
        return false;
    }
    let Ok(canonical_candidate) = std::fs::canonicalize(candidate) else {
        return false;
    };
    roots.names().into_iter().any(|name| {
        roots.permits_project(&name, policy)
            && roots
                .resolve_root(&name)
                .and_then(|(_, root_path)| std::fs::canonicalize(root_path).ok())
                .is_some_and(|canonical_root| canonical_root == canonical_candidate)
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn respond(
    res: Resource<'_>,
    head: &Head<'_>,
    docs: Option<&DesignDocStore>,
    sessions: Option<&SessionService>,
    roots: Option<&WorkspaceRoots>,
    policy_dir: Option<&std::path::Path>,
    now: DateTime<Utc>,
    live: Option<&crate::live_routes::LiveServices>,
) -> Response {
    let Some(docs) = docs else {
        return error(503, "projects_unavailable");
    };
    let Some(dir) = docs.root().parent() else {
        return error(503, "projects_unavailable");
    };
    let Ok(policy) = crate::file_policy::load(policy_dir) else {
        return error(403, "file_policy_blocked");
    };
    let allowed = |name: &str| roots.is_some_and(|r| r.permits_project(name, &policy));
    let path = dir.join("projects.json");
    let Ok(_guard) = WRITE.lock() else {
        return error(500, "project_lock");
    };
    if storage::ensure_dir_no_reparse(dir).is_err() {
        return error(500, "unsafe_project_store");
    }
    // WRITE only orders requests within this process. A shared staging daemon
    // must take the same disk lock before reading a revision for mutation.
    let writer = if matches!(head.method, "GET" | "HEAD") {
        None
    } else {
        match lock_writer(dir) {
            Ok(guard) => Some(guard),
            Err(response) => return response,
        }
    };
    let mut rows = match read_projects(&path) {
        Ok(rows) => rows,
        Err(response) => return response,
    };
    if head.method == "GET" && !matches!(res, Resource::ProjectRules(_))
        && let Some(svc) = sessions
        && rows.iter().any(|row| row.get("orchestrator_thread_id").is_none())
    {
        rows = match backfill(dir, svc, now) {
            Ok(updated) => updated,
            Err(response) => return response,
        };
    }
    if writer.is_some() {
        match reconcile_delete(dir, &rows) {
            Err(response) => return response,
            Ok(Some(id)) if head.method == "DELETE" && res == Resource::Project(&id) => {
                return json_response(200, &json!({"ok":true}));
            }
            _ => {}
        }
    }
    let index = if let Resource::Project(id) | Resource::ProjectRules(id) = res {
        let Some(i) = rows.iter().position(|v| v["id"] == id) else {
            return error(404, "project_not_found");
        };
        Some(i)
    } else {
        None
    };
    if matches!(head.method, "GET" | "HEAD") {
        let counts = if matches!(res, Resource::ProjectRules(_)) {
            None
        } else {
            Some(super::project_counts::compute(dir, &rows, sessions))
        };
        return match index {
            Some(i) if matches!(res, Resource::ProjectRules(_)) => {
                json_response(200, &json!({"active_rules":crate::project_rules::section(&rows[i])}))
            }
            Some(i) => {
                let id = rows[i]["id"].as_str().unwrap_or_default();
                let project_counts = counts.as_ref().and_then(|map| map.get(id)).cloned().unwrap_or_default();
                json_response(200, &json!({"project":rows[i], "active_rules":crate::project_rules::section(&rows[i]), "counts":project_counts}))
            }
            None => json_response(
                200,
                &json!({"projects":rows,"roots":roots.map(WorkspaceRoots::names).unwrap_or_default().into_iter().filter(|name| allowed(name)).collect::<Vec<_>>(),"counts":counts.unwrap_or_default()}),
            ),
        };
    }
    if let (Some(i), Resource::Project(id), "DELETE") = (index, res, head.method) {
        rows.remove(i);
        let Ok(bytes) = serde_json::to_vec(&rows) else {
            return error(500, "project_encoding");
        };
        if bytes.len() > STORE_LIMIT {
            return error(413, "project_too_large");
        }
        return commit_delete(dir, &rows, id, || storage::atomic(&path, &bytes, None));
    }
    let mut change = None;
    let result = {
        let Ok(Value::Object(mut fields)) = parse_json_body_with_limit(head.body, LIMIT) else {
            return error(400, "invalid_project");
        };
        if fields.contains_key("mainThreadId")
            || (index.is_none() && fields.contains_key("orchestrator_thread_id"))
            || fields.contains_key("revision")
            || fields.contains_key("ragProjectId")
        {
            return error(400, "reserved_project_field");
        }
        let appointment = fields.get("orchestrator_thread_id").cloned();
        let workspace_unchanged = index.is_some_and(|i| {
            !fields.contains_key("workspace") || fields.get("workspace") == rows[i].get("workspace")
        });
        let mut p = if let Some(i) = index {
            let mut old = rows[i].clone();
            if fields.contains_key("id") {
                return error(400, "immutable_id");
            }
            if fields
                .remove("expectedRevision")
                .is_some_and(|v| v != old["revision"])
            {
                return error(409, "project_changed");
            }
            if let Some(value) = fields.get("orchestrator_thread_id") {
                old["mainThreadId"] = value.clone();
            }
            let old_fields = old.as_object_mut().unwrap();
            let keys = ["target", "providers", "assigned_providers", "default_provider"];
            if keys.iter().any(|key| fields.contains_key(*key)) {
                for key in keys {
                    old_fields.remove(key);
                }
            }
            old_fields.extend(fields);
            old
        } else {
            Value::Object(fields)
        };
        let ids = match crate::threads::project_assignment::assignment(&p) {
            Ok(ids) => ids,
            Err(code) => return error(400, code),
        };
        if p.get("providers").is_some() || p.get("assigned_providers").is_some() {
            p["providers"] = json!(ids);
            p.as_object_mut().unwrap().remove("assigned_providers");
        }
        if !valid(&p) {
            return error(400, "invalid_project");
        }
        let id = p["id"].as_str().unwrap().to_owned();
        let record = p.as_object_mut().unwrap();
        if let Some(Value::Array(legacy)) = record.remove("milestones") {
            record
                .entry("timeline")
                .or_insert(json!([]))
                .as_array_mut()
                .unwrap()
                .extend(legacy);
        }
        if let Some(Value::Array(qa)) = record.remove("designDoc") {
            let mut text = record
                .get("designText")
                .or_else(|| record.get("goal"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            for pair in qa {
                let (Some(q), Some(a)) = (pair["q"].as_str(), pair["a"].as_str()) else {
                    return error(400, "invalid_design_answer");
                };
                text.push_str(&format!("\n\n{q}\nAnswer: {a}"));
            }
            record.insert("designText".into(), json!(text));
        }
        for key in ["docs", "timeline", "queue", "rules", "threads", "prompts"] {
            record.entry(key).or_insert(json!([]));
        }
        if index.is_none() {
            let doc_id = format!("design-{id}");
            if !p["docs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["id"] == doc_id)
            {
                let text = p
                    .get("designText")
                    .or_else(|| p.get("goal"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                p["docs"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id":doc_id,"title":"Design Doc","ref":text}));
            }
        }
        if index.is_none() && rows.iter().any(|r| r["id"] == id) {
            return error(409, "duplicate_project");
        }
        if !workspace_unchanged
            && let Some(root) = p["workspace"].as_str().filter(|s| !s.is_empty())
            && !workspace_allowed(roots, &policy, root)
        {
            return error(403, "workspace_denied");
        }
        p["revision"] = json!(p["revision"].as_u64().unwrap_or_default().saturating_add(1));
        p["ragProjectId"] = json!(id);
        if let Some(i) = index {
            if let Some(value) = appointment {
                let Some(svc) = sessions else { return error(503, "threads_unavailable") };
                if p.to_string().len() > LIMIT { return error(413, "project_too_large") }
                change = match thread_ownership::appoint(dir, live, svc, &rows, i, &value) {
                    Ok(plan) => plan,
                    Err(response) => return response,
                };
            }
            rows[i] = p.clone();
        } else {
            let Some(svc) = sessions else {
                return error(503, "threads_unavailable");
            };

            let content = format!(
                "# {}\n\n{}",
                p["name"].as_str().unwrap(),
                p["designText"]
                    .as_str()
                    .or_else(|| p["goal"].as_str())
                    .unwrap_or_default()
            );
            if crate::design_docs::validate_content(&content).is_err() {
                return error(400, "invalid_design_doc");
            }
            let Ok(tid) = crate::threads::canonical_project_thread_id(&id) else {
                return error(400, "invalid_project_id");
            };
            p["mainThreadId"] = json!(tid);
            p["orchestrator_thread_id"] = json!(tid);
            if p.to_string().len() > LIMIT
                || rows
                    .iter()
                    .map(|row| row.to_string().len() + 1)
                    .sum::<usize>()
                    + p.to_string().len()
                    + 3
                    > STORE_LIMIT
            {
                return error(413, "project_too_large");
            }
            let store = svc.thread_store();
            let Ok(store) = store.lock() else {
                return error(500, "thread_lock");
            };
            if let Err(e) = store.ensure_project_thread_at(&id, p["name"].as_str(), now) {
                return map_service_error(e.into());
            }
            drop(store);
            match docs.get(&id) {
                Ok(d) if d.exists => {}
                Ok(_)
                    if docs
                        .save(&id, &content, None, now.timestamp_millis())
                        .is_ok() => {}
                _ => return error(500, "design_doc_failed"),
            }
            rows.push(p.clone());
        }
        json!({"project":p})
    };
    let Ok(bytes) = serde_json::to_vec(&rows) else {
        return error(500, "project_encoding");
    };
    if bytes.len() > STORE_LIMIT || result["project"].to_string().len() > LIMIT {
        return error(413, "project_too_large");
    }
    if let Err(response) = thread_ownership::commit_project(dir, &bytes, change, || {
        storage::atomic(&path, &bytes, None)
    }) {
        return response;
    }
    json_response(if head.method == "POST" { 201 } else { 200 }, &result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::StubAgentRunner;
    use crate::threads::ThreadStore;

    #[test]
    fn patch_accepts_unchanged_legacy_full_path_workspace_and_canonical_roots() {
        let temp = crate::storage::tests::TempDir::new("projects-patch-ws");
        let root = temp.path();
        let allowed_dir = root.join("claude-usage-watch");
        let other_allowed = root.join("orbis");
        let forbidden_dir = root.join("outside");
        for dir in [&allowed_dir, &other_allowed, &forbidden_dir] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let legacy_path = allowed_dir.to_string_lossy().replace('\\', "/");
        let other_full_path = other_allowed.to_string_lossy().replace('\\', "/");
        let forbidden_path = forbidden_dir.to_string_lossy().replace('\\', "/");

        let mut roots = WorkspaceRoots::new();
        roots.insert("claude-usage-watch", allowed_dir.clone());
        roots.insert("orbis", other_allowed.clone());

        let docs = DesignDocStore::new(root);
        let svc = SessionService::new(
            ThreadStore::open(root).unwrap(),
            std::sync::Arc::new(StubAgentRunner::default()),
        );
        std::fs::write(
            root.join("projects.json"),
            json!([{
                "id": "cuw",
                "name": "Claude Usage Watch",
                "workspace": legacy_path,
                "priority": 2,
                "revision": 1,
                "docs": [], "timeline": [], "queue": [], "rules": [], "threads": [], "prompts": []
            }])
            .to_string(),
        )
        .unwrap();

        let call = |method: &'static str, res: Resource<'_>, payload: Value| {
            let body = serde_json::to_string(&payload).unwrap();
            let raw = format!(
                "{method} /v1/projects HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let head = parse_head(raw.as_bytes()).unwrap();
            respond(
                res,
                &head,
                Some(&docs),
                Some(&svc),
                Some(&roots),
                Some(root),
                Utc::now(),
                None,
            )
        };

        // 1. Unrelated metadata/provider PATCH without `workspace` succeeds with legacy full path.
        let r1 = call(
            "PATCH",
            Resource::Project("cuw"),
            json!({"providers": ["claude", "codex"]}),
        );
        assert_eq!(r1.status, 200, "{}", String::from_utf8_lossy(&r1.body));
        let j1: Value = serde_json::from_slice(&r1.body).unwrap();
        assert_eq!(j1["project"]["providers"], json!(["claude", "codex"]));
        assert_eq!(j1["project"]["workspace"], json!(legacy_path));

        // 2. Echoing the unchanged legacy workspace alongside priority update succeeds.
        let r2 = call(
            "PATCH",
            Resource::Project("cuw"),
            json!({"workspace": legacy_path, "priority": 5}),
        );
        assert_eq!(r2.status, 200, "{}", String::from_utf8_lossy(&r2.body));

        // 3. Changing workspace to a full path that canonicalizes to another allowed root succeeds.
        let r3 = call(
            "PATCH",
            Resource::Project("cuw"),
            json!({"workspace": other_full_path}),
        );
        assert_eq!(r3.status, 200, "{}", String::from_utf8_lossy(&r3.body));

        // 4. Changing workspace to an unallowed full path is still rejected with 403 workspace_denied.
        let r4 = call(
            "PATCH",
            Resource::Project("cuw"),
            json!({"workspace": forbidden_path}),
        );
        assert_eq!(r4.status, 403, "{}", String::from_utf8_lossy(&r4.body));
        let j4: Value = serde_json::from_slice(&r4.body).unwrap();
        assert_eq!(j4["error"]["code"], "workspace_denied");

        // 5. POST with an unallowed full path is still rejected with 403 workspace_denied.
        let r5 = call(
            "POST",
            Resource::Projects,
            json!({"id": "bad", "name": "Bad", "workspace": forbidden_path}),
        );
        assert_eq!(r5.status, 403, "{}", String::from_utf8_lossy(&r5.body));

        // 6. Unrelated PATCH still succeeds even when the existing legacy workspace is not in roots.
        let mut rows = read_projects(&root.join("projects.json")).unwrap();
        rows[0]["workspace"] = json!("C:/nonexistent/legacy-path");
        std::fs::write(root.join("projects.json"), serde_json::to_vec(&rows).unwrap()).unwrap();
        let r6 = call("PATCH", Resource::Project("cuw"), json!({"priority": 9}));
        assert_eq!(r6.status, 200, "{}", String::from_utf8_lossy(&r6.body));

        // 7. File-policy blocked allowed root is rejected when explicitly changing workspace to it.
        std::fs::write(
            root.join("file-policy.json"),
            json!({"allowed_roots": [], "blocked_paths": [other_allowed], "blocked_globs": []})
                .to_string(),
        )
        .unwrap();
        let r7 = call(
            "PATCH",
            Resource::Project("cuw"),
            json!({"workspace": other_full_path}),
        );
        assert_eq!(r7.status, 403, "{}", String::from_utf8_lossy(&r7.body));
    }

    #[test]
    fn workspace_allowed_rejects_traversal_unc_redirect_and_untrimmed_paths() {
        let temp = crate::storage::tests::TempDir::new("projects-ws-hardening");
        let root = temp.path();
        let allowed_dir = root.join("orbis");
        let forbidden_dir = root.join("forbidden_dir");
        std::fs::create_dir_all(&allowed_dir).unwrap();
        std::fs::create_dir_all(&forbidden_dir).unwrap();

        let redirect_path = root.join("orbis-link");
        let _redirect = crate::storage::tests::RedirectGuard::new(redirect_path.clone(), &allowed_dir);

        let mut roots = WorkspaceRoots::new();
        roots.insert("orbis", allowed_dir.clone());
        let policy = fw_core::file_policy::FilePolicy::default();

        let allowed_str = allowed_dir.to_string_lossy().replace('\\', "/");
        let root_str = root.to_string_lossy().replace('\\', "/");
        assert!(workspace_allowed(Some(&roots), &policy, "orbis"));
        assert!(workspace_allowed(Some(&roots), &policy, &allowed_str));

        // Traversal (`forbidden_dir/../orbis` and `./` segments) rejected before filesystem probe.
        let traversal = format!("{root_str}/forbidden_dir/../orbis");
        assert!(!workspace_allowed(Some(&roots), &policy, &traversal));
        let curdir = format!("{root_str}/./orbis");
        assert!(!workspace_allowed(Some(&roots), &policy, &curdir));

        // UNC paths rejected without touching the network/filesystem.
        assert!(!workspace_allowed(Some(&roots), &policy, r"\\host\share\dir"));
        assert!(!workspace_allowed(Some(&roots), &policy, "//host/share/dir"));

        // Symlink/junction pointing to an allowed root is rejected.
        let redirect_str = redirect_path.to_string_lossy().replace('\\', "/");
        assert!(!workspace_allowed(Some(&roots), &policy, &redirect_str));

        // Untrimmed whitespace and control characters are rejected.
        assert!(!workspace_allowed(Some(&roots), &policy, &format!(" {allowed_str}")));
        assert!(!workspace_allowed(Some(&roots), &policy, &format!("{allowed_str} ")));
        assert!(!workspace_allowed(Some(&roots), &policy, " orbis "));
        assert!(!workspace_allowed(Some(&roots), &policy, &format!("{allowed_str}\0")));
    }
}
