//! `GET /v1/onboarding/discover`: what this computer could offer, and what stands in the way.

use super::{
    Context,
    facts::{self, Facts},
    policy, repo,
};
use crate::toggles::FleetCapability;
use fw_contract::onboarding::{
    ONBOARDING_SCHEMA_VERSION, OnboardingDiscovery, OnboardingIdentity,
    OnboardingProjectCandidate, OnboardingRoot, OnboardingRunnerCandidate, OnboardingRunnerKind,
};
use fw_http_proto::Response;
use std::time::{Duration, Instant};

const MAX_ROOTS: usize = 64;
const REPOSITORY_BUDGET: Duration = Duration::from_secs(2);
const PROVIDERS: [&str; 3] = ["codex", "claude", "agy"];

pub(super) fn discover(ctx: &Context<'_>) -> Result<OnboardingDiscovery, Response> {
    let facts = Facts::read(ctx)?;
    let shared = &facts.sharing.shared_project_ids;
    let mut reasons = Vec::new();
    if ctx.roots.is_none_or(|roots| roots.roots.is_empty()) {
        reasons.push("workspace_roots_missing".to_owned());
    }
    if facts.links.is_none() {
        reasons.push("peer_links_unavailable".to_owned());
    }
    let providers: Vec<_> = PROVIDERS.iter().map(|p| facts::provider(ctx, p)).collect();
    let mut runners: Vec<_> = providers
        .iter()
        .map(|p| OnboardingRunnerCandidate {
            id: p.provider.clone(),
            name: match p.provider.as_str() {
                "codex" => "Codex",
                "claude" => "Claude",
                _ => "Antigravity",
            }
            .into(),
            kind: OnboardingRunnerKind::Builtin,
            enabled: Some(p.policy_allowed && p.transport_ready),
            installed: p.installed,
            remote_eligible: p.remote_eligible,
            reasons: p.reasons.clone(),
        })
        .collect();
    runners.extend(facts::local_runners(ctx).into_iter().map(
        |(id, name, enabled, installed, local_llm)| OnboardingRunnerCandidate {
            id,
            name,
            kind: if local_llm {
                OnboardingRunnerKind::LocalLlm
            } else {
                OnboardingRunnerKind::CustomHarness
            },
            enabled: Some(enabled),
            installed,
            remote_eligible: false,
            reasons: vec!["provider_local_only".into()],
        },
    ));
    let known = facts.stored.policy();
    Ok(OnboardingDiscovery {
        schema_version: ONBOARDING_SCHEMA_VERSION,
        host: crate::host::name().into(),
        revision: facts.revision(ctx)?,
        state: facts.stored.state(),
        role: known.map(|p| p.role),
        incoming: known.map(|p| p.incoming.clone()),
        roots: roots(ctx, &facts),
        projects: facts
            .rows
            .iter()
            .filter_map(|row| {
                let id = row["id"].as_str()?;
                Some(OnboardingProjectCandidate {
                    id: id.into(),
                    name: row["name"].as_str().unwrap_or(id).into(),
                    root: ctx.roots.and_then(|r| policy::root_name(row, r)).map(str::to_owned),
                    repo_tag: row["repoTag"].as_str().filter(|t| !t.is_empty()).and_then(|t| {
                        // A tag may hold a raw remote with credentials. Show only safe forms.
                        repo::canonical(t).or_else(|| {
                            crate::http::peer_export::portable(t).then(|| t.to_owned())
                        })
                    }),
                    archived: row["archived"] == true,
                    shared: shared.iter().any(|s| s == id),
                })
            })
            .collect(),
        identities: identities(ctx, &facts),
        providers,
        runners,
        reasons,
    })
}

fn roots(ctx: &Context<'_>, facts: &Facts) -> Vec<OnboardingRoot> {
    let Some(roots) = ctx.roots else { return Vec::new() };
    let policy = crate::file_policy::load(ctx.policy_dir).ok();
    let deadline = Instant::now() + REPOSITORY_BUDGET;
    let mut list = Vec::new();
    for (name, path) in roots.roots.iter().take(MAX_ROOTS) {
        let mut entry = OnboardingRoot {
            name: name.clone(),
            repo: None,
            project_id: facts
                .rows
                .iter()
                .find(|row| {
                    row["archived"] != true && policy::root_name(row, roots) == Some(name.as_str())
                })
                .and_then(|row| row["id"].as_str())
                .map(str::to_owned),
            linked_worktree: false,
            reasons: Vec::new(),
        };
        let mut reason = |code: &str| entry.reasons.push(code.to_owned());
        if !path.is_dir() {
            reason("root_unavailable");
        } else if policy.as_ref().is_none_or(|p| !roots.permits_project(name, p)) {
            reason("root_protected");
        } else if Instant::now() >= deadline {
            reason("repository_not_inspected");
        } else if let Some(identity) = repo::inspect(path) {
            for (found, code) in [
                (!identity.origin_present, "project_origin_missing"),
                (
                    identity.origin_present && identity.origin.is_none(),
                    "project_remote_untrusted",
                ),
                (identity.conflicting, "project_remote_conflict"),
                (identity.multiple_checkouts, "project_multiple_checkouts"),
            ] {
                if found {
                    reason(code);
                }
            }
            entry.linked_worktree = identity.linked_worktree;
            entry.repo = identity.origin;
        } else {
            reason("repository_unavailable");
        }
        list.push(entry);
    }
    list
}

fn identities(ctx: &Context<'_>, facts: &Facts) -> Vec<OnboardingIdentity> {
    facts
        .links
        .iter()
        .flatten()
        .map(|(name, link)| {
            let keys = [name.as_str(), link.ip.as_str()];
            let pinned = policy::pinned_at(ctx.dir, name).is_some();
            let services_allowed = facts.sharing.effective(&keys, FleetCapability::Services);
            let mut reasons = Vec::new();
            if !pinned {
                reasons.push("sender_not_pinned".to_owned());
            }
            if !services_allowed {
                reasons.push("service_sharing_disabled".to_owned());
            }
            OnboardingIdentity {
                node_id: name.clone(),
                pinned,
                services_allowed,
                schedules_allowed: facts.sharing.effective(&keys, FleetCapability::Schedules),
                eligible: reasons.is_empty(),
                reasons,
            }
        })
        .collect()
}

/// The catalog keeps T3's provider names. Every runner here must have one.
#[cfg(test)]
#[test]
fn built_in_runners_have_a_catalog() {
    use super::desired;
    for provider in PROVIDERS {
        assert_eq!(desired::remote_provider(provider), Some(provider));
        assert!(crate::model_catalog_routes::PROVIDERS.contains(&desired::catalog_id(provider)));
    }
}
