use super::{Head, Resource, Response, decode_query_component, error};

pub(super) struct EstopInput {
    pub reason: Option<String>,
    pub expected: Option<(String, String)>,
}

// Legacy clients clear without a query. Never turn a malformed conditional
// request into an unconditional clear. Older daemons reject all queries here.
fn stop_identity(query: &str) -> Option<(String, String)> {
    let (at, by) = query.strip_prefix("activated_at=")?.split_once("&activated_by=")?;
    if at.contains('&') || by.contains('&') || at.is_empty() || by.is_empty() {
        return None;
    }
    Some((decode_query_component(at).ok()?, decode_query_component(by).ok()?))
}

pub(super) fn parse(resource: Resource<'_>, head: &Head<'_>) -> Result<EstopInput, Response> {
    let invalid = || error(400, "invalid_estop_request");
    let expected = match (resource, head.method, head.query) {
        (Resource::Estop, "DELETE", Some(query)) => Some(stop_identity(query).ok_or_else(invalid)?),
        (_, _, Some(_)) => return Err(error(400, "estop_query_not_allowed")),
        _ => None,
    };
    let reason = if head.method == "POST" && !head.body.is_empty() {
        serde_json::from_slice::<fw_contract::operations::EstopRequest>(head.body)
            .map_err(|_| invalid())?
            .reason
    } else {
        None
    };
    Ok(EstopInput { reason, expected })
}
