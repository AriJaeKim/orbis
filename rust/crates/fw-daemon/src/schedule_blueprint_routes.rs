//! `/v1/schedules/blueprints`: list, edit and instantiate schedule templates.

use super::super::*;
use crate::schedules::blueprints::{self, Blueprint, BlueprintError, Custom};
use crate::schedules::{ScheduleService, ScheduleStatus};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Instantiate {
    #[serde(default, deserialize_with = "crate::http::client_request_id")]
    client_request_id: Option<String>,
    #[serde(default)]
    values: Map<String, Value>,
    #[serde(default)]
    status: Option<ScheduleStatus>,
}

pub(super) fn respond(
    res: Resource<'_>,
    head: &Head<'_>,
    service: &ScheduleService,
    now_ms: i64,
) -> Response {
    if head.query.is_some_and(|query| !query.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    handle(res, head, service, now_ms).unwrap_or_else(|err| match err {
        Failure::Response(response) => response,
        Failure::Blueprint(err) => map_error(err),
    })
}

enum Failure {
    Response(Response),
    Blueprint(BlueprintError),
}

impl From<BlueprintError> for Failure {
    fn from(err: BlueprintError) -> Self {
        Self::Blueprint(err)
    }
}

fn body<T: serde::de::DeserializeOwned>(head: &Head<'_>) -> Result<T, Failure> {
    parse_json_body_with_limit(head.body, MAX_SCHEDULE_WRITE_BODY_BYTES).map_err(Failure::Response)
}

fn handle(
    res: Resource<'_>,
    head: &Head<'_>,
    service: &ScheduleService,
    now_ms: i64,
) -> Result<Response, Failure> {
    let custom = service.store().state_dir().map(Custom::new);
    let writable = || custom.as_ref().ok_or(BlueprintError::Unavailable);
    Ok(match (res, head.method) {
        (Resource::ScheduleBlueprints, "GET" | "HEAD") => {
            // A damaged custom file is reported, never presented as empty.
            let (saved, custom_status) = match custom.as_ref().map(Custom::list) {
                Some(Ok(items)) => (items, "ok"),
                Some(Err(_)) => (Vec::new(), "unavailable"),
                None => (Vec::new(), "unavailable"),
            };
            let rows: Vec<Value> = blueprints::builtins()
                .iter()
                .map(|item| row(item, true))
                .chain(saved.iter().map(|item| row(item, false)))
                .collect();
            json_response(
                200,
                &json!({"schema_version": SCHEMA_VERSION, "blueprints": rows, "custom_status": custom_status}),
            )
        }
        (Resource::ScheduleBlueprints, "POST") => {
            let saved = writable()?.create(body(head)?)?;
            saved_response(201, &saved)
        }
        (Resource::ScheduleBlueprint(key), "PUT") => {
            let saved = writable()?.replace(key, body(head)?)?;
            saved_response(200, &saved)
        }
        (Resource::ScheduleBlueprint(key), "DELETE") => {
            writable()?.delete(key)?;
            json_response(200, &json!({"schema_version": SCHEMA_VERSION, "deleted": true, "key": key}))
        }
        (Resource::ScheduleBlueprintInstantiate(key), "POST") => {
            let input: Instantiate = body(head)?;
            let found = match blueprints::builtins().into_iter().find(|item| item.key == key) {
                Some(found) => found,
                None => writable()?.find(key)?,
            };
            let create =
                blueprints::render(&found, &input.values, input.client_request_id, input.status)?;
            match service.store().submit(create, now_ms) {
                Ok(schedule) => schedule_response(201, "schedule", &schedule),
                Err(err) => map_schedule_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    })
}

fn row(blueprint: &Blueprint, builtin: bool) -> Value {
    let mut row = json!(blueprint);
    row["builtin"] = builtin.into();
    row
}

fn saved_response(status: u16, blueprint: &Blueprint) -> Response {
    json_response(
        status,
        &json!({"schema_version": SCHEMA_VERSION, "blueprint": row(blueprint, false)}),
    )
}

fn map_error(err: BlueprintError) -> Response {
    match err {
        BlueprintError::Invalid => error(400, "invalid_blueprint"),
        BlueprintError::NotFound => error(404, "not_found"),
        BlueprintError::Builtin => error(409, "blueprint_builtin"),
        BlueprintError::Exists => error(409, "blueprint_exists"),
        BlueprintError::Full => error(409, "blueprint_limit_reached"),
        BlueprintError::Unavailable => error(503, "blueprints_store_unavailable"),
        BlueprintError::Fields(fields) => {
            let fields: Vec<Value> = fields
                .into_iter()
                .map(|(field, reason)| json!({"field": field, "reason": reason}))
                .collect();
            json_response(
                422,
                &json!({"schema_version": SCHEMA_VERSION, "error": {"code": "blueprint_fields"}, "fields": fields}),
            )
        }
    }
}
