use crate::threads::{StoreError, ThreadRecord, ThreadStore, validate_project_id};
use serde_json::Value;
use std::collections::HashMap;

pub(crate) fn lead_id(row: &Value) -> Option<&str> {
    row["orchestrator_thread_id"]
        .as_str()
        .or_else(|| row["mainThreadId"].as_str())
}

// Only the committed project row owns a temporary appointment. Resolve it
// after log recovery so metadata repairs cannot make the association permanent.
// A list shares one lookup table across all its rows.
#[derive(Default)]
pub(super) struct NativeLeads(Option<HashMap<String, Value>>);

impl NativeLeads {
    pub(super) fn project(
        &mut self,
        store: &ThreadStore,
        thread: &ThreadRecord,
    ) -> Result<Option<&str>, StoreError> {
        if thread.project_id.is_some()
            || thread.role.is_some()
            || super::is_main_console_id(&thread.id)
        {
            return Ok(None);
        }
        if self.0.is_none() {
            let mut leads = HashMap::new();
            let rows = store
                .project_rows()
                .map_err(|code| StoreError::Corrupt(code.into()))?;
            for row in rows {
                if let Some(id) = lead_id(&row) {
                    // Do not pick an owner by file order when the registry conflicts.
                    leads
                        .entry(id.to_owned())
                        .and_modify(|entry| *entry = Value::Null)
                        .or_insert(row);
                }
            }
            self.0 = Some(leads);
        }
        match self.0.as_ref().and_then(|leads| leads.get(&thread.id)) {
            None => Ok(None),
            Some(row) => row["id"]
                .as_str()
                .filter(|id| validate_project_id(id).is_ok())
                .map(Some)
                .ok_or_else(|| StoreError::Corrupt("ambiguous or invalid project lead".into())),
        }
    }

    pub(super) fn apply(
        &mut self,
        store: &ThreadStore,
        thread: &mut ThreadRecord,
    ) -> Result<(), StoreError> {
        if let Some(id) = self.project(store, thread)? {
            thread.project_id = Some(id.to_owned());
        }
        Ok(())
    }
}

pub(crate) fn canonical(raw: &str) -> Result<String, &'static str> {
    let id = raw.trim().to_ascii_lowercase();
    Ok(match id.as_str() {
        "agy" | "antigravity" => "gemini".into(),
        "local" | "qwen4 local" | "qwen4_local" => "qwen4".into(),
        "qwen4_colab" | "qwen4 colab" => "colab".into(),
        "claude code" => "claude".into(),
        "openai codex" => "codex".into(),
        _ if !id.is_empty()
            && id.len() <= 64
            && id.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
            }) =>
        {
            id
        }
        _ => return Err("invalid_project_provider"),
    })
}

pub(crate) fn permits(ids: &[String], provider: &str) -> bool {
    ids.is_empty() || canonical(provider).is_ok_and(|id| ids.contains(&id))
}

pub(crate) fn assignment(row: &Value) -> Result<Vec<String>, &'static str> {
    let mut ids = Vec::new();
    for key in ["providers", "assigned_providers"] {
        if let Some(list) = row.get(key) {
            for entry in list.as_array().ok_or("invalid_project_provider")? {
                let id = canonical(entry.as_str().ok_or("invalid_project_provider")?)?;
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    if let Some(raw) = row["target"].get("provider") {
        canonical(raw.as_str().ok_or("invalid_project_provider")?)?;
    }
    if ids.is_empty()
        && let Some(raw) = row.get("default_provider")
    {
        ids.push(canonical(raw.as_str().ok_or("invalid_project_provider")?)?);
    }
    if ids.iter().any(|id| id == "auto") {
        if ids.len() > 1 {
            return Err("invalid_project_provider");
        }
        ids.clear();
    }
    Ok(ids)
}

/// Interactive lead turns honor an omitted `providers` list by using `target.provider`
/// (when concrete) as the lead chat's selector; non-lead, delegate, and scheduled worker
/// turns use [`assignment`] so `target.provider` does not lock them out of Auto failover.
pub(crate) fn lead_assignment(row: &Value) -> Result<Vec<String>, &'static str> {
    let mut ids = assignment(row)?;
    if ids.is_empty()
        && let Some(raw) = row["target"].get("provider")
    {
        let id = canonical(raw.as_str().ok_or("invalid_project_provider")?)?;
        if id != "auto" {
            ids.push(id);
        }
    }
    Ok(ids)
}

impl ThreadStore {
    /// Return the policy from the same snapshot that supplied an appointment.
    /// Threads with permanent membership continue to use project_row.
    pub(crate) fn get_thread_with_lead(
        &self,
        id: &str,
    ) -> Result<(ThreadRecord, Option<Value>), StoreError> {
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        let (mut thread, _) = self.load_thread_state(id, &path)?;
        let mut leads = NativeLeads::default();
        leads.apply(self, &mut thread)?;
        Ok((thread, leads.0.and_then(|mut rows| rows.remove(id))))
    }

    pub(crate) fn project_assignment(
        &self,
        project: Option<&str>,
    ) -> Result<Option<Vec<String>>, &'static str> {
        self.project_row(project)?.as_ref().map(assignment).transpose()
    }

    pub(crate) fn project_row(
        &self,
        project: Option<&str>,
    ) -> Result<Option<Value>, &'static str> {
        let Some(id) = project else { return Ok(None) };
        Ok(self.project_rows()?.into_iter().find(|r| r["id"] == id))
    }

    fn project_rows(&self) -> Result<Vec<Value>, &'static str> {
        let path = self
            .threads_dir
            .parent()
            .and_then(|dir| dir.parent())
            .ok_or("unsafe_project_store")?
            .join("projects.json");
        if !crate::storage::regular_exists_no_follow(&path).map_err(|_| "unsafe_project_store")? {
            return Ok(Vec::new());
        }
        let bytes =
            crate::storage::read(&path, 16 * 1024 * 1024).map_err(|_| "invalid_project_store")?;
        serde_json::from_slice(&bytes).map_err(|_| "invalid_project_store")
    }
}

/// Picks the provider for a prompt. An explicit `requested` provider is honored when it is
/// permitted (any provider in an Auto project, otherwise one of `ids`) and eligible; else the
/// first eligible assigned provider wins, or `auto` when the project assigns none.
pub(crate) fn select(
    ids: &[String],
    requested: Option<&str>,
    mut eligible: impl FnMut(&str) -> bool,
) -> Result<String, &'static str> {
    if let Some(want) = requested
        .and_then(|raw| canonical(raw).ok())
        .filter(|id| id != "auto" && (ids.is_empty() || ids.contains(id)))
        && eligible(&want)
    {
        return Ok(want);
    }
    if ids.is_empty() {
        return Ok("auto".into());
    }
    ids.iter()
        .find(|id| eligible(id))
        .cloned()
        .ok_or("project_provider_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn project_provider_round_trip_and_exclusive_route() {
        let dir = crate::storage::tests::temp_root("project-provider");
        let store = ThreadStore::open(&dir).unwrap();
        std::fs::write(
            dir.join("projects.json"),
            br#"[{"id":"p","providers":["Claude"]}]"#,
        )
        .unwrap();
        let ids = store.project_assignment(Some("p")).unwrap().unwrap();
        assert_eq!(select(&ids, None, |_| true).as_deref(), Ok("claude"));
        assert_eq!(
            select(&ids, None, |p| p == "codex"),
            Err("project_provider_unavailable")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn target_provider_without_providers_does_not_lock_worker_assignment() {
        let dir = crate::storage::tests::temp_root("project-target-open");
        let store = ThreadStore::open(&dir).unwrap();
        let row = json!({"id":"p","target":{"provider":"Claude","model":"claude-sonnet-5-5"}});
        std::fs::write(dir.join("projects.json"), json!([row]).to_string()).unwrap();
        let ids = store.project_assignment(Some("p")).unwrap().unwrap();
        assert!(ids.is_empty(), "target.provider alone must not lock workers: {ids:?}");
        assert!(permits(&ids, "codex"));
        assert!(permits(&ids, "gemini"));
        assert_eq!(select(&ids, None, |p| p == "codex").as_deref(), Ok("auto"));
        assert_eq!(lead_assignment(&row).as_deref(), Ok(&["claude".to_owned()][..]));
        assert_eq!(
            lead_assignment(&json!({"target":{"provider":"Auto"}})).as_deref(),
            Ok(&[][..])
        );
        for bad in [
            json!({"target":{"provider":"../bad"}}),
            json!({"target":{"provider":42}}),
        ] {
            assert_eq!(assignment(&bad), Err("invalid_project_provider"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn project_auto_and_empty_use_auto_router() {
        for row in [
            json!({"target":null}),
            json!({"providers":[]}),
            json!({"target":{"provider":"Auto"}}),
        ] {
            assert_eq!(select(&assignment(&row).unwrap(), None, |_| false).as_deref(), Ok("auto"));
        }
    }
    #[test]
    fn project_list_respects_order_and_rejects_invalid_entries() {
        let ids = assignment(&json!({"assigned_providers":["Claude","agy"]})).unwrap();
        assert_eq!(select(&ids, None, |p| p != "claude").as_deref(), Ok("gemini"));
        for list in [
            json!(["auto", "claude"]),
            json!(["claude", 42]),
            json!(["../bad"]),
        ] {
            assert!(assignment(&json!({"providers":list})).is_err());
        }
    }
    #[test]
    fn multi_provider_project_honors_permitted_request_and_rejects_unassigned() {
        let ids = assignment(&json!({"providers":["claude","codex"]})).unwrap();
        let pick = |want: Option<&str>, ok: fn(&str) -> bool| select(&ids, want, ok);
        assert_eq!(pick(Some("codex"), |_| true).as_deref(), Ok("codex"));
        assert_eq!(pick(Some("OpenAI Codex"), |_| true).as_deref(), Ok("codex"));
        assert_eq!(pick(Some("gemini"), |_| true).as_deref(), Ok("claude"));
        assert_eq!(pick(Some("gemini"), |p| p == "gemini"), Err("project_provider_unavailable"));
        assert_eq!(pick(Some("codex"), |p| p == "claude").as_deref(), Ok("claude"));
        assert_eq!(pick(Some("auto"), |_| true).as_deref(), Ok("claude"));
        assert_eq!(pick(Some(""), |_| true).as_deref(), Ok("claude"));
    }
    #[test]
    fn auto_project_honors_eligible_explicit_request() {
        assert_eq!(select(&[], Some("codex"), |_| true).as_deref(), Ok("codex"));
        assert_eq!(select(&[], Some("codex"), |_| false).as_deref(), Ok("auto"));
        for want in [None, Some("auto"), Some(" ")] {
            assert_eq!(select(&[], want, |_| true).as_deref(), Ok("auto"));
        }
    }
    #[test]
    fn colab_aliases_canonicalize_together() {
        for raw in ["colab", "qwen4_colab", "Qwen4 Colab"] {
            assert_eq!(canonical(raw).as_deref(), Ok("colab"));
        }
        for raw in ["local", "qwen4", "qwen4_local"] {
            assert_eq!(canonical(raw).as_deref(), Ok("qwen4"));
        }
        let ids = assignment(&json!({"providers":["qwen4_colab"]})).unwrap();
        assert_eq!(select(&ids, Some("colab"), |_| true).as_deref(), Ok("colab"));
    }
    #[test]
    fn delegates_match_colab_aliases_and_reject_unassigned() {
        let dir = crate::storage::tests::temp_root("project-delegate-alias");
        let store = ThreadStore::open(&dir).unwrap();
        let feed = store.ensure_project_thread("p", None).unwrap();
        std::fs::write(
            dir.join("projects.json"),
            br#"[{"id":"p","providers":["qwen4_colab","claude","codex"]}]"#,
        )
        .unwrap();
        let make = |provider: &str| {
            store.create_delegate(
                crate::threads::NewDelegate {
                    id: None,
                    parent_thread_id: feed.id.clone(),
                    provider: provider.into(),
                    model: "auto".into(),
                    worktree: None,
                },
                chrono::Utc::now(),
            )
        };
        for provider in ["colab", "codex"] {
            assert!(make(provider).is_ok(), "{provider}");
        }
        for provider in ["gemini", "qwen4"] {
            assert!(
                matches!(make(provider), Err(crate::threads::StoreError::InvalidInput(m)) if m == "project_provider_not_assigned"),
                "{provider}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
