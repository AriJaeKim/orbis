//! Running and newest subthreads of a T3 thread, with a keyset cursor for older ones.
use super::*;

/// Newest finished subthreads sent by default, on top of the running ones.
const DEFAULT_ROWS: usize = 20;
/// Bound on a requested page, and on the running rows of a first page.
const MAX_ROWS: usize = 100;

/// Sort position of the last row already sent: running flag, `updated_at`, ID.
#[derive(serde::Serialize, Deserialize)]
pub(super) struct Key(bool, Value, String);

#[derive(Default)]
pub(super) struct Query {
    limit: Option<usize>,
    cursor: Option<Key>,
}

impl Query {
    pub(super) fn set_limit(&mut self, value: &str) -> Result<(), &'static str> {
        let n = value.parse().ok().filter(|n| (1..=MAX_ROWS).contains(n));
        match n {
            Some(n) if self.limit.replace(n).is_none() => Ok(()),
            _ => Err("invalid_subthreads_limit"),
        }
    }

    pub(super) fn set_cursor(&mut self, value: &str) -> Result<(), &'static str> {
        let key = (value.len() <= MAX_CURSOR_BYTES)
            .then(|| hex::decode(value).ok())
            .flatten()
            .and_then(|raw| serde_json::from_slice::<Key>(&raw).ok())
            .filter(|key| key.1.is_i64() || key.1.is_string());
        if key.is_none() || self.cursor.is_some() {
            return Err("invalid_subthreads_cursor");
        }
        self.cursor = key;
        Ok(())
    }
}

/// Maximum length read for a remote delegate's host label or environment ID.
pub(in crate::t3_chat) const REMOTE_HOST_CHARS: i64 = 128;

/// Labels a T3 subagent row with its remote execution host when present, falling back to this host only for local runs.
pub(in crate::t3_chat) fn stamp_host(row: &mut Value) {
    let remote_host = row
        .get("remote_host")
        .and_then(Value::as_str)
        .and_then(crate::host_label::short)
        .filter(|host| !host.eq_ignore_ascii_case("local") && !host.eq_ignore_ascii_case("auto"))
        .map(str::to_owned);
    let remote_env = row
        .get("remote_environment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty() && !id.chars().any(char::is_control))
        .map(str::to_owned);
    if let Some(fields) = row.as_object_mut() {
        match remote_host {
            Some(host) => {
                fields.insert("remote_host".into(), json!(host));
                fields.insert("host_name".into(), json!(host));
                fields.insert("target_node".into(), json!(host));
            }
            None => {
                fields.remove("remote_host");
            }
        }
        match remote_env {
            Some(env_id) => {
                fields.insert("remote_environment_id".into(), json!(env_id));
            }
            None => {
                fields.remove("remote_environment_id");
            }
        }
        if !fields.contains_key("host_name") && !fields.contains_key("remote_environment_id") {
            crate::host_label::stamp(row);
        }
    }
}

/// Adds the subthread rows, the exact counts and the next cursor to a thread.
pub(super) fn attach(
    db: &Connection,
    id: &str,
    query: &Query,
    data: &mut Value,
) -> rusqlite::Result<()> {
    let (total, running): (i64, i64) = db.query_row(
        "SELECT count(*),coalesce(sum(completed_at IS NULL),0)
         FROM orchestration_v2_projection_subagents WHERE thread_id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let limit = query.limit.unwrap_or(DEFAULT_ROWS) as i64;
    let take = match query.cursor {
        None => running.min(MAX_ROWS as i64) + limit,
        Some(_) => limit,
    };
    let after = query.cursor.as_ref();
    let at = after.map(|Key(_, at, _)| match at.as_i64() {
        Some(n) => rusqlite::types::Value::Integer(n),
        None => rusqlite::types::Value::Text(at.as_str().unwrap_or_default().to_owned()),
    });
    // Order by keys alone, then parse JSON only for the rows on this page.
    let mut agents = rows(
        db,
        "WITH page AS MATERIALIZED (
           SELECT rowid AS r,completed_at IS NULL AS live,updated_at AS at,subagent_id AS id
           FROM orchestration_v2_projection_subagents
           WHERE thread_id=?1 AND (?2 IS NULL OR (completed_at IS NULL,updated_at,subagent_id)<(?2,?3,?4))
           ORDER BY 2 DESC,3 DESC,4 DESC LIMIT ?5)
         SELECT json_object('id',subagent_id,'title',substr(json_extract(payload_json,'$.title'),1,?6),
           'status',status,'child_thread_id',child_thread_id,
           'model',substr(json_extract(payload_json,'$.model'),1,?7),
           'started_at',substr(json_extract(payload_json,'$.startedAt'),1,?7),
           'remote_host',substr(json_extract(payload_json,'$.remoteChild.label'),1,?8),
           'remote_environment_id',substr(json_extract(payload_json,'$.remoteChild.environmentId'),1,?8),
           'updated_at',updated_at,'completed_at',completed_at)
         FROM page JOIN orchestration_v2_projection_subagents s ON s.rowid=page.r
         ORDER BY page.live DESC,page.at DESC,page.id DESC",
        params![
            id,
            after.map(|key| key.0),
            at,
            after.map(|key| &key.2),
            take + 1,
            MAX_TITLE_CHARS + REDACTION_LOOKAHEAD,
            SUBAGENT_FIELD_CHARS,
            REMOTE_HOST_CHARS
        ],
    )?;
    let more = agents.len() as i64 > take;
    agents.truncate(take as usize);
    let next = agents.last().filter(|_| more).map(|last| {
        let id = last["id"].as_str().unwrap_or_default().to_owned();
        let key = Key(
            last["completed_at"].is_null(),
            last["updated_at"].clone(),
            id,
        );
        hex::encode(json!(key).to_string())
    });
    for agent in &mut agents {
        redact_field(&mut agent["title"], MAX_TITLE_CHARS);
        stamp_host(agent);
    }
    data["subagents_truncated"] = json!(total > agents.len() as i64);
    data["subagents"] = Value::Array(agents);
    data["subagents_total"] = json!(total);
    data["subthread_total"] = json!(total);
    data["subthread_running"] = json!(running);
    data["subthreads_has_more"] = json!(more);
    data["subthreads_next_cursor"] = json!(next);
    Ok(())
}
