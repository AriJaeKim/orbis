//! `/v1/schedules/incidents`: list schedule incidents, and acknowledge or resolve one.

use super::*;
use crate::schedules::ScheduleStore;
use fw_contract::schedule_incidents::{
    ScheduleIncidentStatus, ScheduleIncidentsResponse, UpdateScheduleIncident,
};

pub(super) const MAX_INCIDENT_BODY_BYTES: usize = 256;

pub(super) fn respond_schedule_incidents(
    res: Resource<'_>,
    head: &Head<'_>,
    store: &ScheduleStore,
    now_ms: i64,
) -> Response {
    if head.query.is_some() {
        return error(400, "query_not_supported");
    }
    match (res, head.method) {
        (Resource::ScheduleIncidents, "GET" | "HEAD") => match store.incidents() {
            Ok(incidents) => {
                let reply = ScheduleIncidentsResponse {
                    schema_version: SCHEMA_VERSION,
                    unresolved_count: incidents
                        .iter()
                        .filter(|row| row.status != ScheduleIncidentStatus::Resolved)
                        .count(),
                    incidents,
                };
                json_response(200, &json!(reply))
            }
            Err(err) => map_schedule_error(err),
        },
        (Resource::ScheduleIncident(id), "PATCH") => {
            let input: UpdateScheduleIncident =
                match parse_json_body_with_limit(head.body, MAX_INCIDENT_BODY_BYTES) {
                    Ok(input) => input,
                    Err(response) => return response,
                };
            match store.update_incident(id, input.status, now_ms) {
                Ok(incident) => schedule_response(200, "incident", &incident),
                Err(err) => map_schedule_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}
