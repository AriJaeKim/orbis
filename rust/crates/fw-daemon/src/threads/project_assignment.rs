use crate::threads::ThreadStore;
use serde_json::Value;

pub(crate) fn canonical(raw: &str) -> Result<String, &'static str> {
    let id = raw.trim().to_ascii_lowercase();
    Ok(match id.as_str() {
        "agy" | "antigravity" => "gemini".into(),
        "local" | "qwen4 local" => "qwen4".into(),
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
        rows.iter()
            .find(|r| r["id"] == id)
            .map(assignment)
            .transpose()
    }
}

pub(crate) fn select(
    ids: &[String],
    mut eligible: impl FnMut(&str) -> bool,
) -> Result<&str, &'static str> {
    if ids.is_empty() {
        return Ok("auto");
    }
    ids.iter()
        .map(String::as_str)
        .find(|id| eligible(id))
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
        assert_eq!(select(&ids, |_| true), Ok("claude"));
        assert_eq!(
            select(&ids, |p| p == "codex"),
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
            assert_eq!(select(&assignment(&row).unwrap(), |_| false), Ok("auto"));
        }
    }
    #[test]
    fn project_list_respects_order_and_rejects_invalid_entries() {
        let ids = assignment(&json!({"assigned_providers":["Claude","agy"]})).unwrap();
        assert_eq!(select(&ids, |p| p != "claude"), Ok("gemini"));
        for list in [
            json!(["auto", "claude"]),
            json!(["claude", 42]),
            json!(["../bad"]),
        ] {
            assert!(assignment(&json!({"providers":list})).is_err());
        }
    }
}
