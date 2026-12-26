#![forbid(unsafe_code)]

use super::*;
use crate::threads::{
    ThreadKey,
    bookmark::{
        BOOKMARK_SCHEMA_VERSION, MAX_JSON_BYTES, ThreadBookmarkRestoreRequest,
        ThreadBookmarkSaveRequest, bookmark_restore_state,
    },
};
use fw_contract::thread_bookmark::{ThreadBookmarkResponse, ThreadBookmarkSaveResponse};

pub(super) fn parse_thread_key(raw: &str) -> Result<ThreadKey, Response> {
    decode_query_component(raw)
        .ok()
        .and_then(|id| ThreadKey::parse(&id).ok())
        .ok_or_else(|| error(400, "invalid_id"))
}

pub(super) fn respond_bookmark(
    svc: &SessionService,
    raw: &str,
    head: &Head<'_>,
    now: DateTime<Utc>,
) -> Response {
    let key = match parse_thread_key(raw) {
        Ok(key) => key,
        Err(resp) => return resp,
    };
    if head.method == "POST" {
        let input: ThreadBookmarkSaveRequest =
            match parse_json_body_with_limit(head.body, MAX_JSON_BYTES) {
                Ok(req) => req,
                Err(resp) => return resp,
            };
        let store = svc.thread_store();
        let Ok(store) = store.lock() else {
            return crate::http_guards::internal_error_response();
        };
        let verified = match store.save_bookmark(&key, input.into(), now) {
            Ok(verified) => verified,
            Err(err) => return map_service_error(err.into()),
        };
        let response = ThreadBookmarkSaveResponse {
            schema_version: BOOKMARK_SCHEMA_VERSION,
            thread_key: verified.bookmark.thread_key.clone(),
            content_sha256: verified.bookmark.content_sha256.clone(),
            markdown_sha256: verified.markdown_sha256.clone(),
            paths: verified.paths(),
            markdown_preview: verified.markdown_preview(),
            bookmark: verified.bookmark,
        };
        return json_response(200, &json!(response));
    }

    let store = svc.thread_store();
    let Ok(store) = store.lock() else {
        return crate::http_guards::internal_error_response();
    };
    let (profile, verified) = match store.load_bookmark_with_profile(&key) {
        Ok(pair) => pair,
        Err(err) => return map_service_error(err.into()),
    };
    let restore_state = bookmark_restore_state(&profile, verified.as_ref());
    let response = match verified {
        Some(verified) => {
            let paths = verified.paths();
            ThreadBookmarkResponse {
                schema_version: BOOKMARK_SCHEMA_VERSION,
                thread_key: key.as_str().to_owned(),
                content_sha256: Some(verified.bookmark.content_sha256.clone()),
                markdown_sha256: Some(verified.markdown_sha256.clone()),
                markdown_path: Some(paths.markdown_path.clone()),
                markdown_preview: Some(verified.markdown_preview()),
                paths: Some(paths),
                bookmark: Some(verified.bookmark),
                restore_state,
            }
        }
        None => ThreadBookmarkResponse {
            schema_version: BOOKMARK_SCHEMA_VERSION,
            thread_key: key.as_str().to_owned(),
            bookmark: None,
            content_sha256: None,
            markdown_sha256: None,
            markdown_path: None,
            markdown_preview: None,
            paths: None,
            restore_state,
        },
    };
    json_response(200, &json!(response))
}

pub(super) fn respond_restore(
    svc: &SessionService,
    raw: &str,
    head: &Head<'_>,
    now: DateTime<Utc>,
) -> Response {
    let key = match parse_thread_key(raw) {
        Ok(key) => key,
        Err(resp) => return resp,
    };
    let request = if head.body.is_empty() {
        ThreadBookmarkRestoreRequest::default()
    } else {
        match parse_json_body_with_limit(head.body, MAX_THREAD_PATCH_BODY_BYTES) {
            Ok(req) => req,
            Err(resp) => return resp,
        }
    };
    let store = svc.thread_store();
    let Ok(store) = store.lock() else {
        return crate::http_guards::internal_error_response();
    };
    let _restore_lock = match key.as_str().strip_prefix("orbis:") {
        Some(id) => match store.try_lock_thread_restore(id) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => return error(409, "restore_already_in_flight"),
            Err(err) => return map_service_error(err.into()),
        },
        None => None,
    };
    match store.restore_bookmark(&key, request.expected_sha256.as_deref(), now) {
        Ok(bundle) => json_response(200, &json!(bundle)),
        Err(err) => map_service_error(err.into()),
    }
}

#[cfg(test)]
mod tests;
