use super::*;
use crate::http::{Head, Response, error, json_response};
use fw_core::json::{Limits, parse_strict};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    model_id: Option<String>,
    provider_id: Option<String>,
    family: Option<String>,
    capabilities: Option<Value>,
    efficiency_profile: Option<Value>,
    pinned_by_user: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    model_id: Option<String>,
    provider_id: Option<String>,
}

fn body<T: serde::de::DeserializeOwned>(head: &Head) -> Result<T> {
    let value = parse_strict(head.body, Limits::default()).map_err(|_| Error::Invalid)?;
    if !value.is_object() {
        return Err(Error::Invalid);
    }
    serde_json::from_value(value).map_err(|_| Error::Invalid)
}
fn apply(m: &mut Model, c: Change) -> Result<()> {
    if c.model_id.is_some_and(|id| id != m.model_id)
        || c.provider_id.is_some_and(|id| id != m.provider_id)
    {
        return Err(Error::Invalid);
    }
    let mut edited = false;
    if let Some(f) = c.family {
        m.family = f;
        edited = true
    }
    if let Some(caps) = c.capabilities {
        let mut raw = json!(m.capabilities);
        for (k, v) in caps.as_object().ok_or(Error::Invalid)? {
            raw[k] = v.clone();
        }
        let mut updated: Capabilities = serde_json::from_value(raw).map_err(|_| Error::Invalid)?;
        if !updated.valid() {
            return Err(Error::Invalid);
        }
        if updated.supports_reasoning_effort == Some(false) {
            updated.supported_effort_levels = None;
        }
        if updated != m.capabilities {
            m.capabilities = updated;
            m.provenance = Provenance::Unknown;
            edited = true;
        }
    }
    let mut profile = json!(m.efficiency_profile);
    let mut pin = c.pinned_by_user;
    if let Some(p) = c.efficiency_profile {
        for (k, v) in p.as_object().ok_or(Error::Invalid)? {
            if k == "pinned_by_user" && pin.is_none() {
                pin = Some(v.as_bool().ok_or(Error::Invalid)?);
            } else if k.starts_with("recommended_") {
                profile[k] = v.clone();
                edited = true
            } else {
                return Err(Error::Invalid);
            }
        }
    }
    if let Some(value) = pin.or(edited.then_some(true)) {
        profile["pinned_by_user"] = json!(value)
    }
    m.efficiency_profile = serde_json::from_value(profile).map_err(|_| Error::Invalid)?;
    if !m.valid() {
        return Err(Error::Invalid);
    }
    if pin == Some(false) {
        m.refresh()
    }
    Ok(())
}
fn handle(head: &Head, registry: &ModelRegistry, now: DateTime<Utc>) -> Result<Value> {
    let provider = match head.query {
        None => None,
        Some(q) => Some(
            q.strip_prefix("provider_id=")
                .filter(|p| valid_id(p))
                .ok_or(Error::Invalid)?,
        ),
    };
    match head.method {
        "GET" | "HEAD" => {
            let models: Vec<_> = registry
                .list()?
                .iter()
                .filter(|m| provider.is_none_or(|p| m.provider_id == p))
                .map(Model::view)
                .collect();
            Ok(json!({"schema_version": VERSION, "models": models}))
        }
        "POST" if head.path.ends_with("/probe") => {
            let s: Selection = body(head)?;
            if s.provider_id
                .as_deref()
                .is_some_and(|p| !valid_id(p) || provider.is_some_and(|q| q != p))
            {
                return Err(Error::Invalid);
            }
            let provider = s.provider_id.as_deref().or(provider);
            let model = match s.model_id {
                Some(id) if valid_id(&id) => registry.probe(&id, provider, now)?,
                Some(_) => return Err(Error::Invalid),
                None => registry.probe_pending(provider, now)?,
            };
            Ok(model.view())
        }
        "POST" => {
            let c: Change = body(head)?;
            let id = c.model_id.as_deref().ok_or(Error::Invalid)?;
            let p = c.provider_id.as_deref().ok_or(Error::Invalid)?;
            if id == "probe" || !valid_id(p) || !valid_id(id) || provider.is_some_and(|q| q != p) {
                return Err(Error::Invalid);
            }
            let mut m = Model::new(p, id, now);
            m.source = Source::UserCustom;
            m.provenance = Provenance::Unknown;
            apply(&mut m, c)?;
            registry.edit(|doc| {
                if doc.index(&m.model_id, Some(&m.provider_id)).is_ok() {
                    return Err(Error::Conflict);
                }
                let v = m.view();
                doc.models.push(m);
                Ok(v)
            })
        }
        "PUT" | "DELETE" => {
            let id = head
                .path
                .strip_prefix("/v1/models/registry/")
                .filter(|s| valid_id(s))
                .ok_or(Error::Invalid)?;
            registry.edit(|doc| {
                let i = doc.index(id, provider)?;
                if head.method == "DELETE" {
                    if doc.models[i].source != Source::UserCustom {
                        return Err(Error::Conflict);
                    }
                    doc.models.remove(i);
                    return Ok(json!({"deleted":true}));
                }
                apply(&mut doc.models[i], body(head)?)?;
                Ok(doc.models[i].view())
            })
        }
        _ => Err(Error::Invalid),
    }
}
pub(crate) fn respond(
    head: &Head,
    registry: Option<&ModelRegistry>,
    now: DateTime<Utc>,
) -> Response {
    match registry
        .ok_or(Error::Unavailable)
        .and_then(|r| handle(head, r, now))
    {
        Ok(v) => json_response(200, &v),
        Err(Error::Invalid) => error(400, "invalid_model"),
        Err(Error::Missing) => error(404, "model_not_found"),
        Err(Error::Conflict) => error(409, "model_conflict"),
        Err(Error::NoRunner) => error(503, "model_probe_unavailable"),
        Err(Error::Budget) => error(429, "model_probe_budget"),
        Err(Error::Failed) => error(502, "model_probe_failed"),
        Err(Error::Unavailable) => error(503, "model_registry_unavailable"),
    }
}
