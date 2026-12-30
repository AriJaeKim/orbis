//! Verify the selected recipient and any turn that could receive an in-flight steer.
use super::{ACTIVE, DeliveryMode, Path, open};
use crate::wake_inbox::mailbox::verified_binding;

// Opaque upload names reveal nothing about their content. Use the bridge
// message limit per file and never classify a truncated prefix as clean.
pub(super) fn restricted_upload(path: &Path) -> bool {
    let Ok(bytes) = crate::storage::read(path, super::MAX_BODY) else {
        return true;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return true;
    };
    text.chars().any(|c| c.is_control() && !c.is_whitespace())
        || crate::dispatch_eval::ml_isolation::marker(text)
}

pub(crate) fn thread_binding(dir: &Path, id: &str, mode: DeliveryMode) -> Option<(String, String)> {
    let db = open(dir).ok()?;
    let sql = format!("SELECT t.payload_json {ACTIVE} AND t.thread_id=?1");
    let raw: String = db.query_row(&sql, [id], |row| row.get(0)).ok()?;
    let selected = binding(&raw)?;
    if mode != DeliveryMode::Queue {
        // Use the same read transaction. A queued successor must not mask the active run.
        let mut stmt = db
            .prepare(
                "SELECT provider, provider_instance_id, payload_json
            FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND completed_at IS NULL",
            )
            .ok()?;
        let mut rows = stmt.query([id]).ok()?;
        while let Some(row) = rows.next().ok()? {
            let (_, model) = binding(&row.get::<_, String>(2).ok()?)?;
            for col in [0, 1] {
                if let Some(provider) = row.get::<_, Option<String>>(col).ok()?
                    && !verified_binding(&provider, &model)
                {
                    return None;
                }
            }
        }
    }
    Some(selected)
}

type PageBindings = std::collections::HashMap<String, Option<(String, String)>>;

/// Keep payloads out of the page aggregate. Parse the original bytes one at
/// a time on the same read snapshot, so duplicate JSON keys remain visible.
pub(super) fn page_bindings(
    db: &rusqlite::Connection,
    ids: &[&str],
) -> rusqlite::Result<PageBindings> {
    let mut bindings = PageBindings::new();
    if ids.is_empty() {
        return Ok(bindings);
    }
    let mut stmt = db.prepare(
        "SELECT thread_id, payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut rows = stmt.query([serde_json::json!(ids).to_string()])?;
    while let Some(row) = rows.next()? {
        let id = row.get::<_, String>(0)?;
        // Reject ambiguous projection IDs too, even on a damaged database.
        bindings
            .entry(id)
            .and_modify(|v| *v = None)
            .or_insert_with(|| row.get_ref(1).ok()?.as_str().ok().and_then(binding));
    }
    Ok(bindings)
}

pub(super) fn binding(raw: &str) -> Option<(String, String)> {
    // Preserve duplicate keys for strict validation, including the top-level instance.
    let payload = fw_core::json::parse_strict(raw.as_bytes(), Default::default()).ok()?;
    let selection = payload.get("modelSelection")?;
    let model = selection.get("model")?.as_str()?;
    if payload
        .get("executedModel")
        .is_some_and(|v| !v.is_null() && v != model)
    {
        return None;
    }
    let mut provider = None;
    for field in [
        payload.get("providerInstanceId"),
        payload.get("provider"),
        payload.get("driverKind"),
        selection.get("instanceId"),
        selection.get("providerInstanceId"),
        selection.get("provider"),
        selection.get("driverKind"),
    ]
    .into_iter()
    .flatten()
    {
        // Allowed ML models are disjoint across provider families. This accepts
        // provider aliases (e.g. codex_2 and codex) while rejecting contradictory fields.
        let value = field.as_str()?;
        if !verified_binding(value, model) {
            return None;
        }
        provider.get_or_insert(value);
    }
    Some((provider?.to_owned(), model.to_owned()))
}
