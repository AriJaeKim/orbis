//! Private-bearer-only `/v1/experiments*` HTTP responders for the hill-climb engine.
//!
//! `http.rs` only classifies the path, enforces the private bearer before any body is
//! read, and hands the request here with the daemon state directory.
#![forbid(unsafe_code)]

use crate::experiment_engine::{
    EXPERIMENTS_SCHEMA_VERSION, EpochResult, ExperimentError, ExperimentFields, ExperimentStore,
};
use crate::http::{Head, Response, SCHEMA_VERSION, error, json_response};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

/// Collection route: list and create experiments.
pub const EXPERIMENTS_PATH: &str = "/v1/experiments";
/// Global default-off settings route.
pub const EXPERIMENTS_SETTINGS_PATH: &str = "/v1/experiments/settings";
/// Item route prefix: `/v1/experiments/{id}`.
pub const EXPERIMENTS_ITEM_PREFIX: &str = "/v1/experiments/";
/// Action suffix: `POST /v1/experiments/{id}/record-epoch`.
pub const RECORD_EPOCH_SUFFIX: &str = "/record-epoch";
/// Body cap for every experiment route (one epoch may carry many per-case scores).
pub const MAX_EXPERIMENT_BODY_BYTES: usize = 2 << 20;
/// Allowed methods per route, for 405 `Allow` headers.
pub const COLLECTION_ALLOW: &str = "GET, HEAD, POST";
pub const SETTINGS_ALLOW: &str = "GET, HEAD, PUT";
pub const ITEM_ALLOW: &str = "GET, HEAD, PUT, DELETE";
pub const RECORD_EPOCH_ALLOW: &str = "POST";
// Reserve nesting room for the document, history and baseline wrappers.
const MAX_REQUEST_DEPTH: usize = 32;
const EXPECTED_REVISION_KEY: &str = "expected_revision";

/// Which experiment route was matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route<'a> {
    Collection,
    Settings,
    Item(&'a str),
    RecordEpoch(&'a str),
}

impl<'a> Route<'a> {
    pub(crate) fn item(rest: &'a str) -> Option<Self> {
        let single = |id: &str| !id.is_empty() && !id.contains('/');
        if let Some(id) = rest.strip_suffix(RECORD_EPOCH_SUFFIX) {
            return single(id).then_some(Self::RecordEpoch(id));
        }
        single(rest).then_some(Self::Item(rest))
    }

    /// `Allow` header value for this route.
    pub(crate) const fn allow(self) -> &'static str {
        match self {
            Self::Collection => COLLECTION_ALLOW,
            Self::Settings => SETTINGS_ALLOW,
            Self::Item(_) => ITEM_ALLOW,
            Self::RecordEpoch(_) => RECORD_EPOCH_ALLOW,
        }
    }

    /// Whether `method` is allowed on this route.
    pub(crate) fn allows(self, method: &str) -> bool {
        self.allow().split(", ").any(|m| m == method)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsBody {
    expected_revision: u64,
    enabled: bool,
}

fn store_error(err: ExperimentError) -> Response {
    let (status, code) = err.status_and_code();
    match err {
        ExperimentError::RevisionConflict { current } => json_response(
            status,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": { "code": code },
                "current_revision": current,
            }),
        ),
        ExperimentError::UnsupportedSchema(seen) => json_response(
            status,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": { "code": code },
                "store_schema_version": seen,
                "supported_schema_version": EXPERIMENTS_SCHEMA_VERSION,
            }),
        ),
        _ => error(status, code),
    }
}

fn parse_body<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Response> {
    let value = parse_strict(
        body,
        Limits {
            max_bytes: MAX_EXPERIMENT_BODY_BYTES,
            max_depth: MAX_REQUEST_DEPTH,
        },
    )
    .map_err(|_| error(400, "invalid_json"))?;
    if !value.is_object() {
        return Err(error(400, "invalid_json"));
    }
    serde_json::from_value(value).map_err(|_| error(400, "invalid_json"))
}

/// Split `expected_revision` from an edit body so the rest maps onto the editable fields.
fn parse_edit(body: &[u8]) -> Result<(u64, ExperimentFields), Response> {
    let mut value: Value = parse_body(body)?;
    let expected = value
        .as_object_mut()
        .and_then(|obj| obj.remove(EXPECTED_REVISION_KEY))
        .ok_or_else(|| error(400, "missing_expected_revision"))?
        .as_u64()
        .ok_or_else(|| error(400, "invalid_expected_revision"))?;
    let fields = serde_json::from_value(value).map_err(|_| error(400, "invalid_json"))?;
    Ok((expected, fields))
}

fn query_expected_revision(query: Option<&str>) -> Result<u64, Response> {
    let (key, value) = query
        .ok_or_else(|| error(400, "missing_expected_revision"))?
        .split_once('=')
        .ok_or_else(|| error(400, "invalid_query"))?;
    if key != EXPECTED_REVISION_KEY || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(error(400, "invalid_query"));
    }
    value
        .parse()
        .map_err(|_| error(400, "invalid_expected_revision"))
}

fn ok(status: u16, body: Value) -> Response {
    let mut body = body;
    if let Some(obj) = body.as_object_mut() {
        obj.insert("schema_version".into(), json!(SCHEMA_VERSION));
    }
    json_response(status, &body)
}

/// Respond to an authenticated, method-checked experiment request.
pub(crate) fn respond(
    head: &Head,
    route: Route<'_>,
    state_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    let Some(state_dir) = state_dir else {
        return error(503, "experiment_store_unavailable");
    };
    if head.method != "DELETE" && head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "invalid_query");
    }
    let store = ExperimentStore::new(state_dir);
    let result = match (route, head.method) {
        (Route::Collection, "GET" | "HEAD") => store.list(now).map(|(settings, experiments)| {
            ok(200, json!({ "settings": settings, "count": experiments.len(), "experiments": experiments }))
        }),
        (Route::Collection, "POST") => match parse_body::<ExperimentFields>(head.body) {
            Ok(fields) => store.create(fields, now).map(|exp| ok(201, json!({ "experiment": exp }))),
            Err(resp) => return resp,
        },
        (Route::Settings, "GET" | "HEAD") => {
            store.list(now).map(|(settings, _)| ok(200, json!({ "settings": settings })))
        }
        (Route::Settings, "PUT") => match parse_body::<SettingsBody>(head.body) {
            Ok(body) => store
                .put_settings(body.expected_revision, body.enabled, now)
                .map(|settings| ok(200, json!({ "settings": settings }))),
            Err(resp) => return resp,
        },
        (Route::Item(id), "GET" | "HEAD") => {
            store.get(id, now).map(|exp| ok(200, json!({ "experiment": exp })))
        }
        (Route::Item(id), "PUT") => match parse_edit(head.body) {
            Ok((expected, fields)) => store
                .update(id, expected, fields, now)
                .map(|exp| ok(200, json!({ "experiment": exp }))),
            Err(resp) => return resp,
        },
        (Route::Item(id), "DELETE") => match query_expected_revision(head.query) {
            Ok(expected) => store.delete(id, expected, now).map(|(reset, exp)| {
                ok(200, json!({ "deleted": !reset, "reset": reset, "experiment": exp }))
            }),
            Err(resp) => return resp,
        },
        (Route::RecordEpoch(id), "POST") => match parse_body::<EpochResult>(head.body) {
            Ok(input) => store
                .record_epoch(id, input, now)
                .map(|(exp, record)| ok(200, json!({ "record": record, "experiment": exp }))),
            Err(resp) => return resp,
        },
        _ => return crate::http::error_with_allow(405, "method_not_allowed", Some(route.allow())),
    };
    result.unwrap_or_else(store_error)
}

#[cfg(test)]
#[path = "experiment_routes_tests.rs"]
mod tests;
