//! `/v1/updater/restart-*`: restart the daemon once its running work has finished.
#![forbid(unsafe_code)]

use crate::runtime::{
    drain::{DRAIN_DEADLINE_DEFAULT_S, Event, OnDeadline, Rejection},
    restart::{ControlError, RestartControl},
};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, error, error_with_allow, json_response};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::path::Path;

pub(crate) const RESTART_WHEN_IDLE_PATH: &str = "/v1/updater/restart-when-idle";
const RESTART_CANCEL_PATH: &str = "/v1/updater/restart-cancel";
const RESTART_FORCE_PATH: &str = "/v1/updater/restart-force";
const MAX_BODY_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartRoute {
    WhenIdle,
    Cancel,
    Force,
}

impl RestartRoute {
    pub(crate) fn from_path(path: &str) -> Option<Self> {
        Some(match path {
            RESTART_WHEN_IDLE_PATH => Self::WhenIdle,
            RESTART_CANCEL_PATH => Self::Cancel,
            RESTART_FORCE_PATH => Self::Force,
            _ => return None,
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WhenIdleBody {
    deadline_s: Option<u64>,
    on_deadline: OnDeadline,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelBody {
    request_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForceBody {
    request_id: String,
    #[serde(default)]
    interrupt_running_work: bool,
}

fn body<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Response> {
    let limits = Limits {
        max_bytes: MAX_BODY_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(bytes, limits).map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

fn event(route: RestartRoute, bytes: &[u8]) -> Result<Event, Response> {
    Ok(match route {
        RestartRoute::WhenIdle => {
            let body = if bytes.is_empty() {
                WhenIdleBody::default()
            } else {
                body(bytes)?
            };
            Event::Begin {
                request_id: crate::storage::nonce()
                    .map_err(|_| error(503, "endpoint_unavailable"))?,
                deadline_s: body.deadline_s.unwrap_or(DRAIN_DEADLINE_DEFAULT_S),
                on_deadline: body.on_deadline,
            }
        }
        RestartRoute::Cancel => Event::Cancel {
            request_id: body::<CancelBody>(bytes)?.request_id,
        },
        RestartRoute::Force => {
            let body: ForceBody = body(bytes)?;
            if !body.interrupt_running_work {
                return Err(error(400, "interrupt_running_work_required"));
            }
            Event::Force {
                request_id: body.request_id,
            }
        }
    })
}

/// Handles the three restart actions after bearer-auth preflight.
pub(crate) fn respond(
    route: RestartRoute,
    head: &Head<'_>,
    control: Option<(&RestartControl, &Path)>,
) -> Response {
    if head.query.is_some_and(|query| !query.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    let Some((control, dir)) = control else {
        return error(503, "endpoint_unavailable");
    };
    let event = match event(route, head.body) {
        Ok(event) => event,
        Err(response) => return response,
    };
    let id = match &event {
        Event::Begin { request_id, .. }
        | Event::Cancel { request_id }
        | Event::Force { request_id } => request_id.clone(),
        _ => unreachable!("only request events are built from a body"),
    };
    let refused = match control.request(event) {
        Ok(()) => {
            let status = if route == RestartRoute::Cancel {
                200
            } else {
                202
            };
            return json_response(
                status,
                &json!({"request_id": id, "restart": control.view(Some(dir))}),
            );
        }
        Err(ControlError::Unsupported) => error(409, "restart_unsupported"),
        Err(ControlError::Rejected(rejection)) => match rejection {
            Rejection::InvalidDeadline => return error(400, "invalid_deadline"),
            Rejection::AlreadyDraining => error(409, "restart_in_progress"),
            Rejection::NotDraining => error(409, "restart_not_draining"),
            Rejection::RequestMismatch => error(409, "restart_request_mismatch"),
            Rejection::TooLate => error(409, "restart_committed"),
        },
    };
    with_restart(refused, Some((control, dir)))
}

/// Adds the `restart` object to a JSON body and keeps its status, so a daemon whose
/// updater is disabled, removed or absent still reports its restart state.
pub(crate) fn with_restart(
    response: Response,
    control: Option<(&RestartControl, &Path)>,
) -> Response {
    // A malformed request says nothing about this daemon.
    if matches!(response.status, 400 | 405) {
        return response;
    }
    let Some((control, dir)) = control else {
        return response;
    };
    let Ok(Value::Object(mut fields)) = serde_json::from_slice(&response.body) else {
        return response;
    };
    fields.insert("restart".into(), control.view(Some(dir)));
    json_response(response.status, &Value::Object(fields))
}

#[cfg(test)]
mod tests;
