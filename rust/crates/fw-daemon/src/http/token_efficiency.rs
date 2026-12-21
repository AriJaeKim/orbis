//! Local provider config installer. Only allowlisted fields leave this module.
use super::{
    MAX_HOOKS_EDIT_BODY_BYTES, Resource, Response, error, json_response, parse_json_body_with_limit,
};
use crate::storage;
use EfficiencyProvider::{Claude, Codex, Gemini};
use fw_contract::token_efficiency::*;
use serde_json::{Value, json};
use std::path::Path;

mod config;
mod store;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Response>;

pub(super) fn respond(
    res: Resource<'_>,
    query: Option<&str>,
    body: &[u8],
    home: Option<&Path>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(home) = home.filter(|p| storage::verify_local_path(p, false).is_ok()) else {
        return error(503, "home_unavailable");
    };
    let _guard = storage::PROVIDER_CONFIG_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    execute(
        res,
        body,
        &store::Store::new(home, |key| std::env::var_os(key)),
    )
    .unwrap_or_else(|response| response)
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T> {
    let raw: Value = parse_json_body_with_limit(body, MAX_HOOKS_EDIT_BODY_BYTES)?;
    if !raw.is_object()
        || ["claude", "codex"]
            .iter()
            .any(|key| raw.get(key).is_some_and(|v| !v.is_object()))
    {
        return Err(error(400, "invalid_request"));
    }
    serde_json::from_value(raw).map_err(|_| error(400, "invalid_request"))
}

fn execute(res: Resource<'_>, body: &[u8], store: &store::Store<'_>) -> Result<Response> {
    let report = match res {
        Resource::EfficiencyStatus => json!(EfficiencyStatus {
            providers: [Claude, Codex, Gemini]
                .into_iter()
                .map(|p| store.inspect(p))
                .collect(),
            rtk_available: crate::subprocess_runner::resolve_bare_program_in_path(
                "rtk",
                std::env::var_os("PATH").as_deref()
            )
            .is_ok(),
        }),
        Resource::EfficiencyApply => {
            let req: EfficiencyApply = parse(body)?;
            if !req.valid() {
                return Err(error(400, "invalid_settings"));
            }
            json!(store.apply(req)?)
        }
        Resource::EfficiencyRollback => {
            let req = parse(body)?;
            json!(store.rollback(req)?)
        }
        _ => return Err(error(404, "not_found")),
    };
    Ok(json_response(200, &report))
}
