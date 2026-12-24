use super::*;
use crate::{t3_chat, threads::ThreadMessage};
use std::path::Path;

const MESSAGE_LIMIT: i64 = 32;
const CONTENT_CHARS: i64 = 4096;

fn read(
    dir: &Path,
    req: &ThreadRagQuery,
    known: &HashSet<String>,
) -> rusqlite::Result<Vec<ThreadRecord>> {
    let db = t3_chat::open(dir)?;
    let mut list = db.prepare(&format!(
        "SELECT t.thread_id,t.project_id,substr(t.title,1,512),CAST(t.updated_at AS TEXT)
         {} AND (?1 IS NULL OR t.project_id=?1) AND (?2 IS NULL OR t.thread_id=?2)
         ORDER BY t.updated_at DESC,t.thread_id LIMIT ?3",
        t3_chat::ACTIVE
    ))?;
    let mut messages = db.prepare(
        "SELECT message_id,role,substr(json_extract(payload_json,'$.text'),1,?2),CAST(created_at AS TEXT)
         FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND role IN ('user','assistant')
         ORDER BY created_at DESC,message_id LIMIT ?3")?;
    let project = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let id = req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut rows = list.query(rusqlite::params![project, id, THREAD_CANDIDATES as i64])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        if known.contains(&id) {
            continue;
        }
        let history = messages
            .query_map(rusqlite::params![id, CONTENT_CHARS, MESSAGE_LIMIT], |m| {
                Ok(ThreadMessage {
                    id: m.get(0)?,
                    role: m.get(1)?,
                    content: m.get(2)?,
                    created_at: m.get(3)?,
                    finish_reason: None,
                    partial: false,
                    kind: None,
                    metadata: None,
                })
            })?
            .filter_map(Result::ok)
            .collect();
        records.push(ThreadRecord {
            pending_title: false,
            id,
            project_id: row.get(1)?,
            title: row.get(2)?,
            updated_at: row.get(3)?,
            provider: String::new(),
            model: String::new(),
            created_at: String::new(),
            messages: history,
            clear_events: vec![],
            role: None,
            permission_ceiling: None,
            effort: None,
            pinned: false,
            settled: false,
            starred: false,
            archived: false,
        });
    }
    Ok(records)
}

pub(super) fn search(
    threads: &mut Vec<ThreadRecord>,
    delegates: &[DelegateRun],
    req: &ThreadRagQuery,
    known: &HashSet<String>,
    path: Option<&Path>,
) -> Result<ThreadRagSearchResult, &'static str> {
    let start = threads.len();
    if let Some(dir) = path.and_then(Path::parent)
        && let Ok(records) = read(dir, req, known)
    {
        threads.extend(records);
    }
    let mut result = search_records(threads, delegates, req)?;
    for hit in &mut result.hits {
        if threads[start..].iter().any(|t| t.id == hit.thread_id) {
            hit.source = "t3".into();
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_rag_live_mixed_deduplicated_and_scoped() {
        let (dir, store) = super::super::tests::temp_store();
        let path = dir.join("statev2.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(r#"CREATE TABLE projection_projects(project_id,deleted_at,archived_at);
        INSERT INTO projection_projects VALUES('p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_threads(thread_id,project_id,title,updated_at,deleted_at,archived_at);
        INSERT INTO orchestration_v2_projection_threads VALUES('local','p','title',1,NULL,NULL),('remote','p','title',2,NULL,NULL);
        CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,payload_json,created_at);
        INSERT INTO orchestration_v2_projection_messages VALUES('a','local','user','{"text":"quartzite"}',1),('b','remote','assistant','{"text":"quartzite"}',2);"#).unwrap();
        let req = parse_query_params("q=quartzite&project=p").unwrap();
        let mut local = read(&dir, &req, &HashSet::new()).unwrap().pop().unwrap();
        local.title = "Orbis".into();
        let known = HashSet::from([local.id.clone()]);
        let mut threads = vec![local];
        let result = search(&mut threads, &[], &req, &known, Some(&path)).unwrap();
        assert_eq!(result.indexed_threads, 2);
        assert_eq!(result.hits.len(), 2);
        assert!(
            result
                .hits
                .iter()
                .any(|h| h.source == "orbis" && h.thread_title == "Orbis")
        );
        assert!(
            result
                .hits
                .iter()
                .any(|h| h.source == "t3" && h.thread_id == "remote")
        );
        for q in ["q=quartzite&project=x", "q=quartzite&thread_id=local"] {
            assert!(
                read(&dir, &parse_query_params(q).unwrap(), &known)
                    .unwrap()
                    .is_empty()
            );
        }
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
        threads.truncate(1);
        assert_eq!(
            search(&mut threads, &[], &req, &known, Some(&path))
                .unwrap()
                .hits
                .len(),
            1
        );
        drop((db, store));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn thread_rag_missing_db_is_not_created() {
        let (dir, store) = super::super::tests::temp_store();
        let path = dir.join("statev2.sqlite");
        let req = parse_query_params("q=quartzite").unwrap();
        assert!(
            search(&mut vec![], &[], &req, &HashSet::new(), Some(&path))
                .unwrap()
                .hits
                .is_empty()
        );
        assert!(!path.exists());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
