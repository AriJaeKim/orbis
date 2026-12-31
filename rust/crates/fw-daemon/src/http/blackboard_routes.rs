//! Authenticated topic delivery. SSE is a wake-up hint, never a delivery cursor.
use super::*;
use crate::collab_blackboard::{
    BlackboardCursor, BlackboardError, BlackboardStore, DEFAULT_QUERY_LIMIT, MAX_QUERY_LIMIT,
    NewEntry,
};
use crate::sse::{EventBus, LiveEvent};
use crate::workspace_routes::percent_decode;
use serde::Deserialize;
use std::path::Path;

// Allow JSON escaping of a full 16 KiB body. The store validates decoded lengths.
pub(super) const MAX_POST_BYTES: usize = 128 * 1024;
pub(super) const MAX_ACK_BYTES: usize = 4096;
// Leave room for the envelope in a default 256 KiB MCP answer.
const MAX_PAGE_BYTES: usize = 192 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Post {
    topic: String,
    author: String,
    kind: String,
    body: String,
    ttl_ms: Option<i64>,
    idempotency_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ack {
    topic: String,
    reader: String,
    cursor: BlackboardCursor,
}

fn failure(err: BlackboardError) -> Response {
    use BlackboardError::*;
    match err {
        IdempotencyConflict => error(409, "idempotency_conflict"),
        InvalidCursor => error(400, "invalid_cursor"),
        InvalidIdempotencyKey => error(400, "invalid_idempotency_key"),
        InvalidReader => error(400, "invalid_reader"),
        InvalidTopic => error(400, "invalid_topic"),
        InvalidAuthor => error(400, "invalid_author"),
        InvalidKind => error(400, "invalid_kind"),
        InvalidBody => error(400, "invalid_body"),
        InvalidTtl => error(400, "invalid_ttl"),
        LoopBreakerTripped(_) => error(429, "loop_breaker_tripped"),
        InvalidTimestamp | InvalidConfig | StoreUnavailable => error(503, "blackboard_unavailable"),
    }
}

pub(super) fn respond(
    res: Resource<'_>,
    head: &Head,
    dir: Option<&Path>,
    now_ms: i64,
    events: Option<&EventBus>,
) -> Response {
    let Some(dir) = dir else {
        return error(503, "blackboard_unavailable");
    };
    let store = BlackboardStore::for_state_dir(dir);
    let result = if head.method != "POST" {
        read(&store, head.query.unwrap_or_default(), now_ms)
    } else if head.query.is_some() {
        Err(error(400, "invalid_query"))
    } else if res == Resource::BlackboardAck {
        acknowledge(&store, head.body)
    } else {
        post(&store, head.body, now_ms, events)
    };
    result.unwrap_or_else(|response| response)
}

fn parse_object<T: serde::de::DeserializeOwned>(
    raw: &[u8],
    code: &'static str,
) -> Result<T, Response> {
    let invalid = || error(400, code);
    let value: serde_json::Value = serde_json::from_slice(raw).map_err(|_| invalid())?;
    if !value.is_object()
        || value
            .get("cursor")
            .is_some_and(|cursor| !cursor.is_object())
    {
        return Err(invalid());
    }
    // Decode the original bytes so duplicate fields still fail.
    serde_json::from_slice(raw).map_err(|_| invalid())
}

fn post(
    store: &BlackboardStore,
    raw: &[u8],
    now_ms: i64,
    events: Option<&EventBus>,
) -> Result<Response, Response> {
    let post: Post = parse_object(raw, "invalid_request")?;
    let input = NewEntry {
        topic: &post.topic,
        author: &post.author,
        kind: &post.kind,
        body: &post.body,
        ttl_ms: post.ttl_ms,
    };
    let (entry, inserted) = match post.idempotency_key {
        Some(key) => store.append_idempotent_with_outcome(&input, now_ms, &key),
        None => store.append(&input, now_ms).map(|entry| (entry, true)),
    }
    .map_err(failure)?;
    if inserted && let Some(bus) = events {
        bus.publish(LiveEvent::BlackboardPosted {
            topic: entry.topic.clone(),
            id: entry.id,
        });
    }
    Ok(json_response(200, &json!(entry)))
}

fn acknowledge(store: &BlackboardStore, raw: &[u8]) -> Result<Response, Response> {
    let ack: Ack = parse_object(raw, "invalid_request")?;
    let cursor = store
        .ack(&ack.topic, &ack.reader, ack.cursor)
        .map_err(failure)?;
    Ok(json_response(200, &json!({"cursor":cursor})))
}

fn read(store: &BlackboardStore, query: &str, now_ms: i64) -> Result<Response, Response> {
    let invalid = || error(400, "invalid_query");
    let (mut topic, mut reader, mut cursor, mut limit) = (None, None, None, None);
    for pair in query.split('&') {
        let (name, raw) = pair.split_once('=').ok_or_else(invalid)?;
        let value = percent_decode(raw).map_err(|_| invalid())?;
        match name {
            "topic" if topic.is_none() => topic = Some(value),
            "reader" if reader.is_none() => reader = Some(value),
            "cursor" | "after_cursor" if cursor.is_none() => {
                cursor = Some(parse_object::<BlackboardCursor>(
                    value.as_bytes(),
                    "invalid_cursor",
                )?);
            }
            "limit" if limit.is_none() => {
                limit = Some(
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=MAX_QUERY_LIMIT).contains(n))
                        .ok_or_else(invalid)?,
                );
            }
            _ => return Err(invalid()),
        }
    }
    let topic = topic.ok_or_else(invalid)?;
    let after = match (cursor, reader) {
        (Some(cursor), reader) => {
            if let Some(reader) = reader {
                BlackboardStore::validate_reader(&reader).map_err(failure)?;
            }
            cursor
        }
        (None, Some(reader)) => store.read_cursor(&topic, &reader).map_err(failure)?,
        (None, None) => BlackboardCursor::default(),
    };
    let limit = limit.unwrap_or(DEFAULT_QUERY_LIMIT);
    let mut items = store
        .query_topic_after(&topic, after, limit + 1, now_ms)
        .map_err(failure)?;
    let mut has_more = items.len() > limit;
    items.truncate(limit);
    let mut bytes = 0;
    let mut encoded = Vec::new();
    for (index, item) in items.iter().enumerate() {
        encoded.clear();
        serde_json::to_writer(&mut encoded, item).map_err(|_| error(500, "internal_error"))?;
        bytes += encoded.len() + 1;
        if bytes > MAX_PAGE_BYTES && index > 0 {
            items.truncate(index);
            has_more = true;
            break;
        }
    }
    let next = items.last().map_or(after, |item| item.cursor);
    // The store caps even a lookahead request at MAX_QUERY_LIMIT.
    if !has_more && items.len() == MAX_QUERY_LIMIT {
        has_more = !store
            .query_topic_after(&topic, next, 1, now_ms)
            .map_err(failure)?
            .is_empty();
    }
    Ok(json_response(
        200,
        &json!({"items":items,"next_cursor":next,"has_more":has_more}),
    ))
}
