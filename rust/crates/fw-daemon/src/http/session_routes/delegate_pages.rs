//! Slim, paged delegate lists. A row carries what a list shows. Task packets,
//! receipts, checkpoints and whole summaries stay on `GET /v1/delegates/{id}`.
use super::*;
use crate::threads::DelegateKey;

#[cfg(test)]
mod tests;

const DEFAULT_ROWS: usize = 100;
const MAX_ROWS: usize = 500;

struct ListQuery {
    limit: usize,
    cursor: Option<DelegateKey>,
    full: bool,
}

fn list_query(query: Option<&str>) -> Result<ListQuery, &'static str> {
    let query = query.unwrap_or_default();
    let (mut limit, mut cursor, mut view) = (None, None, None);
    for pair in query.split('&').filter(|_| !query.is_empty()) {
        let (name, value) = pair.split_once('=').ok_or("invalid_query")?;
        let repeated = match name {
            "limit" => {
                let parsed = value
                    .parse::<usize>()
                    .ok()
                    .filter(|n| {
                        (1..=MAX_ROWS).contains(n) && value.bytes().all(|b| b.is_ascii_digit())
                    })
                    .ok_or("invalid_limit")?;
                limit.replace(parsed).is_some()
            }
            "cursor" => {
                let key = DelegateKey::decode(value).ok_or("invalid_delegate_list_cursor")?;
                cursor.replace(key).is_some()
            }
            "view" if matches!(value, "summary" | "full") => view.replace(value).is_some(),
            "view" => return Err("invalid_view"),
            _ => return Err("unknown_query_parameter"),
        };
        if repeated {
            return Err("duplicate_query_parameter");
        }
    }
    let full = view == Some("full");
    if full && cursor.is_some() {
        return Err("invalid_delegate_list_cursor");
    }
    Ok(ListQuery {
        limit: limit.unwrap_or(DEFAULT_ROWS),
        cursor,
        full,
    })
}

pub(super) fn list(
    head: &Head<'_>,
    svc: &SessionService,
    balancer: Option<&crate::workload_balancer::WorkloadBalancer>,
) -> Response {
    let query = match list_query(head.query) {
        Ok(query) => query,
        Err(code) => return error(400, code),
    };
    let balancer = balancer.filter(|b| b.linked());
    let page = if query.full {
        full_page(svc, balancer, query.limit)
    } else {
        slim_page(svc, balancer, &query)
    };
    match page {
        Ok(body) => tagged_json(
            head,
            serde_json::to_vec(&sanitize(&body)).expect("serializable delegate list"),
            "private, no-cache",
        ),
        Err(e) => map_service_error(e),
    }
}

/// The delegate index, or `None` when the store cannot be read.
pub(super) fn index(svc: &SessionService) -> Option<std::sync::Arc<crate::threads::DelegateIndex>> {
    svc.read_store().ok()?.delegate_index().ok()
}

/// Whole records of the newest runs, for a caller that needs packets or receipts.
fn full_page(
    svc: &SessionService,
    balancer: Option<&crate::workload_balancer::WorkloadBalancer>,
    limit: usize,
) -> Result<Value, ServiceError> {
    let mut rows: Vec<_> = svc
        .list_delegates(limit)?
        .into_iter()
        .map(|d| json!(here(d)))
        .collect();
    if let Some(b) = balancer {
        b.extend_delegates(&mut rows, limit);
    }
    Ok(json!({"schema_version": SCHEMA_VERSION, "delegates": rows}))
}

fn slim_page(
    svc: &SessionService,
    balancer: Option<&crate::workload_balancer::WorkloadBalancer>,
    query: &ListQuery,
) -> Result<Value, ServiceError> {
    let index = svc.read_store()?.delegate_index()?;
    let peers = balancer.map(|b| b.peer_delegates()).unwrap_or_default();
    let total = index.total() + peers.len();
    let after = query.cursor.as_ref();
    // One extra row tells whether another page follows.
    let mut rows: Vec<(DelegateKey, Value)> = index
        .after(after)
        .take(query.limit + 1)
        .map(|row| (row.key(), json!(here(row))))
        .collect();
    rows.extend(peers.into_iter().filter_map(|row| {
        let key = DelegateKey::new(row["updated_at"].as_str()?, row["id"].as_str()?);
        after.is_none_or(|after| key > *after).then_some((key, row))
    }));
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let has_more = rows.len() > query.limit;
    rows.truncate(query.limit);
    let next = rows
        .last()
        .filter(|_| has_more)
        .map(|(key, _)| key.encode());
    let rows: Vec<_> = rows.into_iter().map(|(_, row)| row).collect();
    Ok(json!({
        "schema_version": SCHEMA_VERSION, "delegates": rows,
        "total": total, "has_more": has_more, "next_cursor": next,
    }))
}

/// Exact subthread counts with the running and newest rows, or one older page.
/// A failed lookup must neither hide the transcript nor claim the parent has no workers.
pub(super) fn attach_children(
    body: &mut Value,
    svc: &SessionService,
    id: &str,
    query: &SubthreadQuery,
) {
    let Ok(index) = svc
        .read_store()
        .and_then(|store| Ok(store.delegate_index()?))
    else {
        body["delegates_unavailable"] = json!(true);
        return;
    };
    let page = index.children(id, query.cursor.as_ref(), query.limit, MAX_SUBTHREADS);
    body["delegates"] = json!(page.rows.into_iter().map(here).collect::<Vec<_>>());
    body["subthread_total"] = json!(page.total);
    body["subthread_running"] = json!(page.running);
    body["subthreads_has_more"] = json!(page.next.is_some());
    body["subthreads_next_cursor"] = json!(page.next.map(|key| key.encode()));
}
