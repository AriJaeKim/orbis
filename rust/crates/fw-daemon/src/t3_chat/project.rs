use super::*;
use crate::dispatch_eval::ml_isolation::handoff_has_ml;

pub(crate) struct Export {
    pub(super) source_ml: bool,
    pub(super) bytes: Vec<u8>,
    pub(super) clean_summary: Option<String>,
}

pub(super) fn start(
    db: &Connection,
    project: &str,
    message: Option<String>,
    source: Option<String>,
    export: impl FnOnce(&str) -> Result<Export, Response>,
) -> Result<Export, Response> {
    let sql = "SELECT 1 FROM projection_projects
        WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL";
    match db.prepare(sql).and_then(|mut stmt| stmt.exists([project])) {
        Ok(true) => {}
        Ok(false) => return Err(error(404, "t3_project_not_found")),
        Err(_) => return Err(error(503, "t3_state_unavailable")),
    }
    match (message, source) {
        (Some(m), None) if !m.trim().is_empty() => Ok(Export { bytes: m.into_bytes(), source_ml: false, clean_summary: None }),
        (None, Some(source)) => export(&source),
        _ => Err(error(400, "invalid_request")),
    }
}

pub(crate) fn project_export(
    thread: &crate::threads::ThreadRecord,
    ml_isolation: bool,
    build: impl FnOnce() -> Result<Vec<u8>, Response>,
) -> Result<Export, Response> {
    let denied = || error(409, "claude_ml_context_excluded");
    let (history, active) = thread.verified_history().map_err(|_| denied())?;
    use crate::dispatch_eval::ml_isolation::marker;
    let source_ml = marker(&thread.title)
        || thread.project_id.as_deref().is_some_and(marker)
        || thread.messages.iter().enumerate().any(|(index, message)| {
            handoff_has_ml(&message.content, thread.audited_snapshot(index))
                || message.metadata.as_ref().is_some_and(|v| marker(&v.to_string()))
        });
    if ml_isolation && source_ml {
        return Err(denied());
    }
    let bytes = build()?;
    // Only the active snapshot can occupy the portable summary. Check its
    // post-redaction form as well and leave every other JSON field in scope.
    let mut clean_summary = None;
    if active && thread.audited_snapshot(thread.messages.len() - history.len()) {
        let packet: Value = serde_json::from_slice(&bytes).map_err(|_| denied())?;
        let summary = packet["summary"].as_str().ok_or_else(denied)?;
        if handoff_has_ml(summary, true) {
            if ml_isolation {
                return Err(denied());
            }
        } else {
            clean_summary = Some(format!(r#""summary":{}"#, packet["summary"]));
        }
    }
    Ok(Export { source_ml, bytes, clean_summary })
}
