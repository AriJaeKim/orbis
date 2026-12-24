//! List rows for owned threads that T3 no longer lists.
use super::*;

/// Append the rows. Returns the snapshots checked, or `None` if T3 could not be read.
pub(super) fn detached_rows(
    dir: &Path,
    records: &Links,
    rows: &mut Vec<Value>,
    db: Option<&rusqlite::Connection>,
) -> Option<cached::Checks> {
    let mut checks = Vec::new();
    let mut complete = true;
    // A live page may omit active threads on later pages. Only a failed
    // list request can use local history alone to determine membership.
    let sql = format!("SELECT 1{} AND t.thread_id=?1", t3_chat::ACTIVE);
    let mut active = match db.map(|db| db.prepare(&sql)).transpose() {
        Ok(statement) => statement,
        Err(_) => return None,
    };
    for (id, link) in records {
        if !owns_history(id, link) || (db.is_some() && rows.iter().any(|t| t["id"] == *id)) {
            continue;
        }
        if let Some(stmt) = &mut active {
            let exists = stmt.exists([id]);
            complete &= exists.is_ok();
            if !matches!(exists, Ok(false)) {
                continue;
            }
        }
        let readable = cached::has_history(dir, id);
        checks.push((id.clone(), readable));
        if !readable {
            continue;
        }
        let mut row = images::public_row(link);
        row["id"] = json!(id);
        row["source"] = json!("t3");
        row["detached"] = json!(true);
        crate::host_label::stamp(&mut row);
        row["status"] = json!("detached");
        if row["title"].is_null() {
            row["title"] = row["original_title"].clone()
        }
        rows.push(row);
    }
    complete.then_some(checks)
}
