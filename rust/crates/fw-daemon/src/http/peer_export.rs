//! The peer receives only the original task and checked routing fields. Local
//! grounding is never parsed back out of a rendered prompt.
use super::*;
use fw_core::{redact::scrub_for_export, secrets::redact_rule};

const MAX_DELTA_BYTES: usize = 4096;
pub(crate) fn portable(text: &str) -> bool {
    if redact_rule(text) != text || scrub_for_export(text, None) != text {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    if [
        "transcript",
        "personal memory",
        "personal memories",
        "memory_global",
        "memory_project",
        "project memory",
        "project rules",
        "rule store",
        "grants.md",
        "system prompt",
        "conversation history",
        "assistant:",
        "assistant :",
        "system :",
        "tool :",
        "role=",
        "rules:",
        "password:",
        "api_key:",
        "access_token:",
        "secret:",
        "user :",
        "personal_memory",
        "system_prompt",
        "project_rules",
        "api-key:",
        "password :",
        "secret :",
        "private key",
        "personal:",
        "memory:",
        "user:",
        "tool:",
        "system:",
        "\"role\"",
        "<|",
        "-----begin",
        "file://",
        "authorization:",
        "password=",
        "api_key=",
        "token=",
        "secret=",
    ]
    .iter()
    .any(|s| lower.contains(s))
    {
        return false;
    }
    let path = lower.replace('\\', "/");
    !path.contains(":/")
        && !path.contains("//")
        && !path.contains("../")
        && !path
            .split(|c: char| c.is_whitespace() || "'\"()[]{}=,:<>".contains(c))
            .any(|s| s.starts_with('/'))
}

pub(super) fn filter(input: &mut CreateDelegateBody) -> Result<(), Response> {
    input.prompt_context = None;
    // Never silently change a worktree, write scope, acceptance condition or
    // permission. If those fields aren't portable, require local placement.
    let invalid = || error(409, "peer_export_denied");
    if input.repo_path.is_some() || input.worktree.is_some() {
        return Err(invalid());
    }
    let fields = [
        Some(&input.prompt),
        Some(&input.provider),
        Some(&input.parent_thread_id),
        input.id.as_ref(),
        input.remote_project_id.as_ref(),
        input.client_request_id.as_ref(),
        input.model.as_ref(),
        input.batch_group_id.as_ref(),
        input.base_branch.as_ref(),
        input.parent_run_id.as_ref(),
        input.seat_id.as_ref(),
    ];
    if !fields
        .into_iter()
        .flatten()
        .chain(&input.required_capabilities)
        .chain(input.touched_paths.iter().flatten())
        .all(|s| portable(s))
    {
        return Err(invalid());
    }
    if let Some(packet) = &mut input.task_packet {
        packet.evidence_refs.clear();
        if ![
            Some(&packet.task_id),
            Some(&packet.objective),
            packet.scope.project.as_ref(),
            packet.scope.base_sha.as_ref(),
        ]
        .into_iter()
        .flatten()
        .chain(&packet.scope.write_paths)
        .chain(&packet.acceptance)
        .all(|s| portable(s))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

#[derive(serde::Serialize)]
#[serde(transparent)]
pub(crate) struct Export(CreateDelegateBody);
impl Export {
    pub(crate) fn handoff(&self) -> bool {
        self.0.remote_project_id.is_some()
    }

    pub(super) fn checked(mut input: CreateDelegateBody) -> Result<Self, Response> {
        filter(&mut input)?;
        Ok(Self(input))
    }
}

// Peers are untrusted even over authenticated TLS. Project a receipt, never
// forward a command, worktree, restart payload or free-form summary.
pub(crate) fn receipt(data: &Value) -> Value {
    let mut out = json!({"schema_version":SCHEMA_VERSION,"command_plan":null,"delegate":{}});
    for key in [
        "id",
        "parent_thread_id",
        "provider",
        "model",
        "state",
        "started_at",
        "updated_at",
        "execution_role",
    ] {
        if let Some(s) = data["delegate"][key]
            .as_str()
            .filter(|s| s.len() <= 128 && portable(s))
        {
            out["delegate"][key] = json!(s);
        }
    }
    if let Some(delta) = data.get("learning_delta")
        && let Some(clean) = learning_delta(delta)
    {
        out["learning_delta"] = clean;
    }
    out
}

fn learning_delta(data: &Value) -> Option<Value> {
    let row = data.as_object()?;
    if row.len() != 2
        || row.get("tag")?.as_str()? != "sanitized_pattern"
        || data.to_string().len() > MAX_DELTA_BYTES
    {
        return None;
    }
    let learning = row.get("learning")?.as_str()?;
    if learning.trim().is_empty() || learning.chars().any(char::is_control) || !portable(learning) {
        return None;
    }
    Some(data.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn body() -> CreateDelegateBody {
        serde_json::from_value(
            json!({"parent_thread_id":"p","provider":"codex","prompt":"Check src/main.rs",
        "prompt_context":"private transcript"}),
        )
        .unwrap()
    }

    #[test]
    fn strips_context_and_rejects_nonportable_tasks_before_serialization() {
        let clean = Export::checked(body()).ok().unwrap();
        assert!(
            !serde_json::to_string(&clean)
                .unwrap()
                .contains("transcript")
        );
        for value in [
            "D:\\synthetic\\file",
            "/opt/private",
            "\\\\server\\share",
            "Bearer exampleCredential123",
            "Assistant: private",
            "Project Rules\nhidden",
            "personal memory: private",
            "token=abcd",
        ] {
            let mut req = body();
            req.prompt = value.into();
            assert!(Export::checked(req).is_err(), "{value}");
            let mut req = body();
            req.touched_paths = Some(vec![value.into()]);
            assert!(Export::checked(req).is_err());
        }
    }

    #[test]
    fn delta_is_optional_bounded_and_never_promoted() {
        let mut data = json!({"delegate":{"id":"d","worktree":"private","summary":"private"},"transcript":"private",
            "learning_delta":{"tag":"sanitized_pattern","learning":"Test empty lists"}});
        let out = receipt(&data);
        assert!(!out.to_string().contains("private"));
        assert_eq!(out["learning_delta"], data["learning_delta"]);
        for value in [
            "\u{03c0}".repeat(2048),
            "user: private".into(),
            "API_KEY=synthetic".into(),
            "/tmp/input".into(),
        ] {
            data["learning_delta"]["learning"] = json!(value);
            assert!(receipt(&data).get("learning_delta").is_none());
        }
    }
}
