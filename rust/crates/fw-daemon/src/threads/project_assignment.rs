use crate::threads::ThreadStore;
use serde_json::Value;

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
    if ids.is_empty()
        && let Some(raw) = row["target"]
            .get("provider")
            .or_else(|| row.get("default_provider"))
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

impl ThreadStore {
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
        let path = self
            .threads_dir
            .parent()
            .and_then(|dir| dir.parent())
            .ok_or("unsafe_project_store")?
            .join("projects.json");
        if !crate::storage::regular_exists_no_follow(&path).map_err(|_| "unsafe_project_store")? {
            return Ok(None);
        }
        let bytes =
            crate::storage::read(&path, 16 * 1024 * 1024).map_err(|_| "invalid_project_store")?;
        let rows: Vec<Value> =
            serde_json::from_slice(&bytes).map_err(|_| "invalid_project_store")?;
        Ok(rows.into_iter().find(|r| r["id"] == id))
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
            br#"[{"id":"p","target":{"provider":"Claude"}}]"#,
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
