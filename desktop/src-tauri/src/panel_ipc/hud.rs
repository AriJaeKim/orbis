//! Only the seven displayed readings cross IPC. Each reader supplies its last applied
//! frame, so a dropped reply or another reader cannot advance its baseline.
use super::{panel_deadline, request_object_client_deadline, DaemonClientError, DaemonErrorCode, LocalApi};
use serde_json::{json, Value};

pub(super) const ROUTE: &str = "/v1/glasses/hud";
const MAX_FRAME_BYTES: usize = 511;

pub(super) fn read(api: &LocalApi, previous: Option<&Value>) -> Result<Value, DaemonClientError> {
    if previous.is_some_and(|v| !v.is_object() || v.to_string().len() > MAX_FRAME_BYTES) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let reply = request_object_client_deadline(api, "GET", ROUTE, None, true, panel_deadline(ROUTE))?;
    project(&Value::Object(reply), previous)
}

fn percent(value: &Value, verified: &Value) -> Option<f64> {
    value.as_f64().filter(|pct| verified == true && (0.0..=100.0).contains(pct))
}

fn project(hud: &Value, previous: Option<&Value>) -> Result<Value, DaemonClientError> {
    let providers = hud["providers"].as_array()
        .ok_or_else(|| DaemonClientError::new(DaemonErrorCode::MalformedResponse))?;
    let pending = match (&hud["approvalsVerified"], &hud["nextApprovalAlert"]) {
        (Value::Bool(true), Value::String(text)) if !text.trim().is_empty() => Some(true),
        (Value::Bool(true), Value::Null) if hud.get("nextApprovalAlert").is_some() => Some(false),
        _ => None,
    };
    let mut frame = json!({
        "streams": hud["activeStreams"].as_u64().and_then(|v| u32::try_from(v).ok()),
        "ram": percent(&hud["ramHeadroomPct"], &hud["ramVerified"]),
        "disk": hud["diskHeadroomGb"].as_f64().filter(|_| hud["diskVerified"] == true),
        "pending": pending,
    });
    for name in ["Claude", "Codex", "Gemini"] {
        let mut entries = providers.iter().filter(|p| p["provider"] == name);
        let pct = entries.next().and_then(|p| percent(&p["usedPct"], &p["verified"]));
        frame[name] = if entries.next().is_none() { json!(pct) } else { Value::Null };
    }
    if let Some(previous) = previous {
        // JavaScript encodes 5.0 as 5. Missing keys differ from explicit null clears.
        frame.as_object_mut().unwrap().retain(|key, value| {
            !previous.get(key).is_some_and(|old| {
                old == value || (old.is_number() && old.as_f64() == value.as_f64())
            })
        });
    }
    if frame.to_string().len() > MAX_FRAME_BYTES {
        return Err(DaemonClientError::new(DaemonErrorCode::ResponseTooLarge));
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn largest_readings_and_untrusted_strings_cannot_expand_the_frame() {
        let secret = "private🔒".repeat(2000);
        let providers: Vec<_> = ["Claude", "Codex", "Gemini"].map(|name| json!({
            "provider": name, "verified": true, "usedPct": f64::MIN_POSITIVE, "statusLabel": secret
        })).into();
        let mut hud = json!({
            "providers": providers, "ramVerified": true, "ramHeadroomPct": f64::MIN_POSITIVE,
            "diskVerified": true, "diskHeadroomGb": -f64::MAX, "activeStreams": u32::MAX,
            "nextApprovalAlert": secret, "approvalsVerified": true, "token": secret
        });
        let frame = project(&hud, None).unwrap();
        let bytes = serde_json::to_vec(&frame).unwrap();
        assert!(bytes.len() < 512);
        assert!(!frame.to_string().contains("private"));
        assert_eq!(frame["pending"], true);
        hud["providers"].as_array_mut().unwrap().reverse();
        assert_eq!(serde_json::to_vec(&project(&hud, None).unwrap()).unwrap(), bytes);
        assert_eq!(project(&hud, Some(&frame)).unwrap(), json!({}));
    }

    #[test]
    fn unknown_is_a_clear_and_verified_zero_is_a_reading() {
        let mut hud = json!({"providers": [{"provider":"Claude","usedPct":0,"verified":true}],
            "ramVerified":false, "ramHeadroomPct":0, "diskVerified":true, "diskHeadroomGb":-2,
            "activeStreams":0, "approvalsVerified":true, "nextApprovalAlert":null});
        let frame = project(&hud, None).unwrap();
        assert_eq!(frame, json!({"Claude":0.0,"Codex":null,"Gemini":null,"streams":0,
            "ram":null,"disk":-2.0,"pending":false}));
        hud["providers"][0]["usedPct"] = json!(101);
        hud["activeStreams"] = Value::Null;
        hud["approvalsVerified"] = json!(false);
        assert_eq!(project(&hud, Some(&frame)).unwrap(), json!({"Claude":null,"streams":null,"pending":null}));
    }
}
