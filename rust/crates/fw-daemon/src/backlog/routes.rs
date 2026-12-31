use super::*;
use crate::http::{
    Head, Response, decode_query_component, error, json_response, parse_json_body_with_limit,
};
use serde_json::json;

fn filter(query: Option<&str>) -> Result<snapshot::Filter> {
    let mut f = snapshot::Filter::default();
    for pair in query.into_iter().flat_map(|q| q.split('&')) {
        let (key, value) = pair.split_once('=').ok_or(Error::Invalid)?;
        let mut v = decode_query_component(value).map_err(|_| Error::Invalid)?;
        let slot = match key {
            "status" if active(&v) || matches!(v.as_str(), "done" | "dropped") => &mut f.status,
            "source" if intake::valid_source(&v) => &mut f.source,
            "priority" if valid_priority(&v) => &mut f.priority,
            "repo" => {
                v = normalize_repo(&v)?;
                &mut f.repo
            }
            "limit" if f.limit.is_none() => {
                let limit = v.parse().map_err(|_| Error::Invalid)?;
                if !(1..=snapshot::MAX_LIST_LIMIT).contains(&limit) {
                    return Err(Error::Invalid);
                }
                f.limit = Some(limit);
                continue;
            }
            "cursor" if f.cursor.is_none() && f.offset.is_none() => {
                f.cursor = Some(snapshot::Cursor::parse(&v)?);
                continue;
            }
            "offset" if f.offset.is_none() && f.cursor.is_none() => {
                let offset = v.parse().map_err(|_| Error::Invalid)?;
                if !(0..=snapshot::MAX_LIST_OFFSET).contains(&offset) {
                    return Err(Error::Invalid);
                }
                f.offset = Some(offset);
                continue;
            }
            _ => return Err(Error::Invalid),
        };
        if slot.replace(v).is_some() {
            return Err(Error::Invalid);
        }
    }
    Ok(f)
}
pub(super) fn failure(err: Error) -> Response {
    match err {
        Error::Invalid => error(400, "invalid_backlog_request"),
        Error::Conflict => error(409, "backlog_conflict"),
        Error::StaleFenceEpoch(epoch) => json_response(409, &json!({
            "error": "stale_fence_epoch", "incoming": epoch.incoming, "current": epoch.current,
        })),
        Error::StaleFencingToken => json_response(409, &json!({"error": "stale_fencing_token"})),
        Error::Missing => error(404, "backlog_not_found"),
        Error::Unavailable => error(503, "backlog_unavailable"),
    }
}
fn with_ledger<T>(
    store: Option<&crate::feature_requests::FeatureRequestStore>,
    action: impl FnOnce(&mut Ledger) -> Result<T>,
) -> Result<T> {
    let path = store.ok_or(Error::Unavailable)?.path();
    let shared = Ledger::shared(path.parent().ok_or(Error::Unavailable)?)?;
    let mut db = shared.lock().map_err(|_| Error::Unavailable)?;
    action(&mut db)
}
pub(crate) fn save_prompt(
    mutated: &mut bool,
    store: &crate::feature_requests::FeatureRequestStore,
    repo: String,
    title: String,
    thread: Option<String>,
) -> Response {
    let e = Entry {
        repo,
        title,
        source: Some("composer_backlog".into()),
        notes: thread,
        ..Entry::default()
    };
    add(Some(store), e, 202, mutated).unwrap_or_else(failure)
}
fn add(
    store: Option<&crate::feature_requests::FeatureRequestStore>,
    e: Entry,
    status: u16,
    mutated: &mut bool,
) -> Result<Response> {
    let (id, item) = with_ledger(store, |db| {
        let id = db.upsert(&e)?;
        *mutated = true;
        let item = snapshot::item(&db.0, &id)?;
        Ok((id, item))
    })?;
    Ok(json_response(
        status,
        &json!({"ok":true,"backlogged":true,"item":item,"id":id}),
    ))
}
pub(crate) fn respond(
    head: &Head,
    store: Option<&crate::feature_requests::FeatureRequestStore>,
) -> Response {
    handle(head, store).unwrap_or_else(failure)
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Mutation {
    Create(Box<Entry>),
    Transition(Transition),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transition {
    id: String,
    action: String,
}

fn handle(
    head: &Head,
    store: Option<&crate::feature_requests::FeatureRequestStore>,
) -> Result<Response> {
    if head.path.ends_with("/status-summary") {
        let body = with_ledger(store, Ledger::summary)?.into_bytes();
        return Ok(Response {
            status: 200,
            headers: vec![
                ("Content-Type", "text/markdown; charset=utf-8".into()),
                ("Cache-Control", "no-store".into()),
                ("X-Content-Type-Options", "nosniff".into()),
                ("Connection", "close".into()),
            ],
            body,
        });
    }
    let path = store.ok_or(Error::Unavailable)?.path();
    let dir = path.parent().ok_or(Error::Unavailable)?;
    if is_lease_path(head.path) {
        return Ok(authority::respond(head, dir));
    }
    // A replica's deadline may be stale until the leader adopts the current log.
    if !authority::refill_held(dir) {
        with_ledger(store, |db| distributed_claims::sweep_expired(db, Utc::now()))?;
    }
    if head.method == "POST" {
        let limit = crate::feature_requests::MAX_FEATURE_REQUEST_BODY_BYTES;
        if head.path == "/v1/backlog/propose" {
            let proposal = parse_json_body_with_limit(head.body, limit).map_err(|_| Error::Invalid)?;
            let (status, result) = with_ledger(store, |db| db.propose(proposal))?;
            return Ok(json_response(status, &result));
        }
        if let Some(path) = head.path.strip_suffix("/promote") {
            let id = path.rsplit('/').next().ok_or(Error::Invalid)?;
            let change = if head.body.is_empty() {
                intake::Promotion::default()
            } else {
                parse_json_body_with_limit(head.body, limit).map_err(|_| Error::Invalid)?
            };
            let item = with_ledger(store, |db| db.promote(id, change))?;
            return Ok(json_response(200, &json!({"ok":true,"item":item})));
        }
        if let Some(path) = head.path.strip_suffix("/dismiss") {
            let id = path.rsplit('/').next().ok_or(Error::Invalid)?;
            let change = parse_json_body_with_limit(head.body, limit).map_err(|_| Error::Invalid)?;
            let item = with_ledger(store, |db| db.dismiss(id, change))?;
            return Ok(json_response(200, &json!({"ok":true,"item":item})));
        }
        if let Some(path) = head.path.strip_suffix("/close") {
            let id = path.rsplit('/').next().ok_or(Error::Invalid)?;
            let c = parse_json_body_with_limit(head.body, limit).map_err(|_| Error::Invalid)?;
            with_ledger(store, |db| db.close(id, c))?;
            return Ok(json_response(200, &json!({"ok":true,"id":id})));
        }
        let e = parse_json_body_with_limit(head.body, limit).map_err(|_| Error::Invalid)?;
        let change = match e {
            Mutation::Create(entry) => return add(store, *entry, 200, &mut false),
            Mutation::Transition(change) => change,
        };
        let (from, to) = match change.action.as_str() {
            "unblock" => ("blocked", "todo"),
            "approve" => ("todo", "in_progress"),
            _ => return Err(Error::Invalid),
        };
        with_ledger(store, |db| {
            db.write(|tx| {
                let now = Utc::now().to_rfc3339();
                if tx.execute(
                    "UPDATE backlog_items SET status=?,updated_at=? \
                     WHERE id=? AND status=? AND terminal_receipt_json IS NULL AND claim_lease_id IS NULL",
                    params![to, now, change.id, from],
                )? != 1
                {
                    return Err(Error::Conflict);
                }
                event(tx, &change.id, &now, &change.action)
            })
        })?;
        return Ok(json_response(200, &json!({"ok":true,"id":change.id})));
    }
    let f = filter(head.query)?;
    let listed = with_ledger(store, |db| snapshot::list(&mut db.0, f))?;
    Ok(json_response(200, &listed))
}
