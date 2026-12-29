//! Validate and normalize the reviewed file, so equal requests hash equally.

use super::repo;
use crate::{http::peer_export::portable, runner::AgentProvider};
use fw_contract::onboarding::{ONBOARDING_SCHEMA_VERSION, OnboardingDesired};
use std::collections::BTreeSet;

const MAX_RUNNERS: usize = 16;
const MAX_MODELS: usize = 64;
const MAX_PROJECTS: usize = 64;
const MAX_SENDERS: usize = 8;
const MAX_TEXT: usize = 120;

/// The runner key of a transport that linked computers may use, or `None` for a local runner.
pub(crate) fn remote_provider(raw: &str) -> Option<&'static str> {
    match AgentProvider::parse(raw).ok()? {
        provider @ (AgentProvider::Claude | AgentProvider::Codex | AgentProvider::Agy) => {
            Some(provider.as_str())
        }
        _ => None,
    }
}

/// The model catalog's name for a runner key.
pub(crate) fn catalog_id(provider: &str) -> &str {
    match provider {
        "claude" => "claudeAgent",
        "agy" | "gemini" => "antigravity",
        other => other,
    }
}

fn text(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_TEXT
        && raw.trim() == raw
        && !raw.chars().any(char::is_control)
}

/// Sort the list. Fails when it repeats a value.
fn unique(list: &mut [String]) -> bool {
    list.sort();
    list.windows(2).all(|pair| pair[0] != pair[1])
}

fn all_unique<'a>(values: impl IntoIterator<Item = &'a str>) -> bool {
    let mut seen = BTreeSet::new();
    values.into_iter().all(|value| seen.insert(value.to_ascii_lowercase()))
}

pub(super) fn normalize(mut desired: OnboardingDesired) -> Result<OnboardingDesired, &'static str> {
    if desired.schema_version != ONBOARDING_SCHEMA_VERSION {
        return Err("unsupported_schema_version");
    }
    runners(&mut desired)?;
    projects(&mut desired)?;
    incoming(&mut desired)?;
    Ok(desired)
}

fn runners(desired: &mut OnboardingDesired) -> Result<(), &'static str> {
    if desired.runners.len() > MAX_RUNNERS {
        return Err("too_many_runners");
    }
    for runner in &mut desired.runners {
        if !text(&runner.provider) || !text(&runner.instance) {
            return Err("invalid_runner");
        }
        match remote_provider(&runner.provider) {
            // Only the built-in instance maps to the program that would run the work.
            Some(provider) if remote_provider(&runner.instance) == Some(provider) => {
                runner.instance = catalog_id(provider).into();
                runner.provider = provider.into();
            }
            None if runner.instance == runner.provider => {}
            _ => return Err("unsupported_instance"),
        }
        if runner.models.len() > MAX_MODELS
            || runner.models.iter().any(|model| {
                !text(model) || crate::model_catalog_routes::is_denied_model(model)
            })
        {
            return Err("invalid_model");
        }
        if !unique(&mut runner.models) {
            return Err("duplicate_model");
        }
    }
    desired.runners.sort_by(|a, b| a.provider.cmp(&b.provider));
    if !all_unique(desired.runners.iter().map(|r| r.provider.as_str())) {
        return Err("duplicate_runner");
    }
    Ok(())
}

fn projects(desired: &mut OnboardingDesired) -> Result<(), &'static str> {
    if desired.projects.len() > MAX_PROJECTS {
        return Err("too_many_projects");
    }
    for project in &mut desired.projects {
        if !text(&project.root) {
            return Err("invalid_root");
        }
        project.repo = repo::canonical(&project.repo).ok_or("invalid_repo")?;
        if crate::threads::validate_project_id(&project.preferred_id).is_err()
            || crate::design_docs::validate_project_id(&project.preferred_id).is_err()
        {
            return Err("invalid_project_id");
        }
        if !text(&project.name) || !portable(&project.name) {
            return Err("invalid_project_name");
        }
    }
    desired.projects.sort_by(|a, b| a.root.cmp(&b.root));
    let list = &desired.projects;
    if !all_unique(list.iter().map(|p| p.root.as_str())) {
        return Err("duplicate_root");
    }
    if !all_unique(list.iter().map(|p| p.repo.as_str())) {
        return Err("duplicate_repo");
    }
    if !all_unique(list.iter().map(|p| p.preferred_id.as_str())) {
        return Err("duplicate_project_id");
    }
    Ok(())
}

fn incoming(desired: &mut OnboardingDesired) -> Result<(), &'static str> {
    let incoming = &mut desired.incoming;
    if incoming.senders.len() > MAX_SENDERS {
        return Err("too_many_senders");
    }
    for sender in &mut incoming.senders {
        sender.make_ascii_lowercase();
        if !crate::workload_balancer::linked::valid_host(sender) {
            return Err("invalid_sender");
        }
    }
    if !unique(&mut incoming.senders) {
        return Err("duplicate_sender");
    }
    for provider in &mut incoming.providers {
        *provider = remote_provider(provider).ok_or("provider_local_only")?.into();
    }
    if !unique(&mut incoming.providers) {
        return Err("duplicate_provider");
    }
    if incoming.providers.iter().any(|provider| {
        !desired.runners.iter().any(|r| r.provider == *provider && !r.models.is_empty())
    }) {
        return Err("incoming_runner_required");
    }
    if !unique(&mut incoming.roots) {
        return Err("duplicate_root");
    }
    if incoming.roots.iter().any(|root| !desired.projects.iter().any(|p| p.root == *root)) {
        return Err("unknown_incoming_root");
    }
    if !incoming.allow {
        return Ok(());
    }
    if !desired.role.receives() {
        return Err("role_does_not_receive");
    }
    if incoming.senders.is_empty() {
        return Err("incoming_sender_required");
    }
    if incoming.providers.is_empty() {
        return Err("incoming_provider_required");
    }
    if incoming.roots.is_empty() && !incoming.portable && !incoming.schedules {
        return Err("incoming_scope_required");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn sample() -> Value {
        json!({
            "schema_version": 1, "role": "receive_read_only",
            "runners": [{"provider":"codex","instance":"codex","models":["gpt-b","gpt-a"]}],
            "projects": [{"root":"src","repo":"git@github.com:Example/Repo.git","preferred_id":"orbis-d2","name":"Orbis"}],
            "incoming": {"allow":true,"senders":["Main.example.org"],"providers":["openai"],"roots":["src"]}
        })
    }

    fn run(value: Value) -> Result<OnboardingDesired, &'static str> {
        normalize(serde_json::from_value(value).expect("shape"))
    }

    #[test]
    fn equal_requests_normalize_to_one_form() {
        let desired = run(sample()).unwrap();
        assert_eq!(desired.runners[0].models, ["gpt-a", "gpt-b"]);
        assert_eq!(desired.projects[0].repo, "github.com/example/repo");
        assert_eq!(desired.incoming.senders, ["main.example.org"]);
        assert_eq!(desired.incoming.providers, ["codex"]);
        let again = normalize(desired.clone()).unwrap();
        assert_eq!(again, desired);

        let mut aliased = sample();
        aliased["runners"][0] = json!({"provider":"gemini","instance":"antigravity","models":["m"]});
        aliased["incoming"]["providers"] = json!(["antigravity"]);
        let aliased = run(aliased).unwrap();
        assert_eq!((aliased.runners[0].provider.as_str(), aliased.runners[0].instance.as_str()), ("agy", "antigravity"));
        assert_eq!(aliased.incoming.providers, ["agy"]);
    }

    #[test]
    fn invalid_requests_name_the_problem() {
        let cases: [(&str, Value, &str); 14] = [
            ("/schema_version", json!(2), "unsupported_schema_version"),
            ("/role", json!("send_only"), "role_does_not_receive"),
            ("/runners/0/instance", json!("codex-work"), "unsupported_instance"),
            ("/runners/0/models", json!(["a", "a"]), "duplicate_model"),
            ("/runners/0/models", json!([]), "incoming_runner_required"),
            ("/projects/0/repo", json!("https://token@github.com/a/b"), "invalid_repo"),
            ("/projects/0/preferred_id", json!("../x"), "invalid_project_id"),
            ("/projects/0/name", json!(" "), "invalid_project_name"),
            ("/incoming/senders", json!(["localhost"]), "invalid_sender"),
            ("/incoming/senders", json!([]), "incoming_sender_required"),
            ("/incoming/senders", json!(["a.example.org", "A.example.org"]), "duplicate_sender"),
            ("/incoming/providers", json!(["harness-a"]), "provider_local_only"),
            ("/incoming/roots", json!(["other"]), "unknown_incoming_root"),
            ("/incoming/roots", json!([]), "incoming_scope_required"),
        ];
        for (pointer, value, code) in cases {
            let mut request = sample();
            *request.pointer_mut(pointer).unwrap() = value;
            assert_eq!(run(request).unwrap_err(), code, "{pointer}");
        }
        let mut twice = sample();
        let runner = twice["runners"][0].clone();
        twice["runners"].as_array_mut().unwrap().push(runner);
        assert_eq!(run(twice).unwrap_err(), "duplicate_runner");
        let mut twice = sample();
        let mut project = twice["projects"][0].clone();
        project["root"] = json!("other");
        twice["projects"].as_array_mut().unwrap().push(project);
        assert_eq!(run(twice).unwrap_err(), "duplicate_repo");
        let mut extra = sample();
        extra["incoming"]["surprise"] = json!(true);
        assert!(serde_json::from_value::<OnboardingDesired>(extra).is_err());
    }
}
