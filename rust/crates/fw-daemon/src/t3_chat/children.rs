//! Read-only chat links. Keep native thread IDs separate from T3's namespace.
use super::*;

pub(crate) fn recent_children(live: Option<&LiveServices>) -> Option<Vec<Value>> {
    let db = open(live?.bridge_userdata.as_deref()?).ok()?;
    children(&db).ok()
}

fn children(db: &Connection) -> rusqlite::Result<Vec<Value>> {
    let sql = format!(
        "SELECT json_object('id',t.thread_id,
        'parent_thread_id',json_extract(t.payload_json,'$.lineage.parentThreadId'),
        'title',substr(t.title,1,?1),'source','t3','updated_at',t.updated_at,
        'model',json_extract(t.payload_json,'$.modelSelection.model'),
        'provider',json_extract(t.payload_json,'$.providerInstanceId'))
        {ACTIVE} AND json_extract(t.payload_json,'$.lineage.relationshipToParent')='subagent'
        ORDER BY t.updated_at DESC,t.thread_id LIMIT ?2"
    );
    let mut result = rows(
        db,
        &sql,
        [MAX_TITLE_CHARS + REDACTION_LOOKAHEAD, PAGE as i64],
    )?;
    result.retain_mut(|row| {
        let (Some(id), Some(parent)) = (row["id"].as_str(), row["parent_thread_id"].as_str())
        else {
            return false;
        };
        if !valid(id) || !valid(parent) || id == parent {
            return false;
        }
        let (child, parent) = (format!("t3:{id}"), format!("t3:{parent}"));
        row["id"] = child.into();
        row["parent_thread_id"] = parent.into();
        redact_field(&mut row["title"], MAX_TITLE_CHARS);
        true
    });
    Ok(result)
}

#[test]
fn only_visible_children_are_linked() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE projection_projects(project_id,deleted_at,archived_at);
        INSERT INTO projection_projects VALUES('p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,updated_at,payload_json,archived_at,deleted_at);").unwrap();
    for (id, relation, deleted) in [
        ("thread:delegated-task:x%3A1", "subagent", None),
        ("gone", "subagent", Some(1)),
        ("fork", "fork", None),
    ] {
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES(?1,'Review','p',1,?2,NULL,?3)",
            params![
                id,
                json!({"lineage":{"parentThreadId":"main","relationshipToParent":relation}})
                    .to_string(),
                deleted
            ],
        )
        .unwrap();
    }
    let result = children(&db).unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0]["id"], "t3:thread:delegated-task:x%3A1");
    assert_eq!(result[0]["parent_thread_id"], "t3:main");
}
