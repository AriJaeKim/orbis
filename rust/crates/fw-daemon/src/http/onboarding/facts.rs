//! What this computer reports about itself. Reads only: no sign-in, model call or refresh.

use super::{Context, desired, policy::Stored};
use crate::{
    model_catalog_routes::{LocalProbe, ModelCatalogProbe, is_denied_model},
    toggles::FleetSharingConfig,
    workload_balancer::PeerEndpoint,
};
use fw_contract::onboarding::{OnboardingModel, OnboardingProvider};
use fw_http_proto::{Response, error};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

const MAX_MODELS: usize = 256;

/// Everything a plan depends on, read once.
pub(super) struct Facts {
    pub stored: Stored,
    pub sharing: FleetSharingConfig,
    pub tags: Vec<String>,
    pub rows: Vec<Value>,
    /// `None` when the saved links can't be read.
    pub links: Option<BTreeMap<String, PeerEndpoint>>,
}

impl Facts {
    pub(super) fn read(ctx: &Context<'_>) -> Result<Self, Response> {
        let mut tags = ctx.balancer.local_capabilities()?;
        tags.sort();
        Ok(Self {
            stored: Stored::load(ctx.dir),
            sharing: ctx
                .toggles
                .load()
                .map_err(|_| error(503, "settings_unavailable"))?
                .fleet_sharing,
            tags,
            rows: crate::http::projects::read_projects(&ctx.dir.join("projects.json"))?,
            links: ctx.balancer.sync_links(),
        })
    }

    /// Changes whenever a stored setting this feature reads changes. Load never affects it.
    pub(super) fn revision(&self, ctx: &Context<'_>) -> Result<String, Response> {
        let trust = crate::peer_identity::trust::PeerTrustStore::snapshot(ctx.dir)
            .map_err(|_| error(503, "peer_trust_unavailable"))?;
        let pins: Vec<_> = trust
            .peers
            .iter()
            .map(|p| json!([p.peer_id, p.revoked, p.pinned_at_secs]))
            .collect();
        let rows: Vec<_> = self
            .rows
            .iter()
            .map(|r| json!([r["id"], r["workspace"], r["repoTag"], r["archived"]]))
            .collect();
        Ok(digest(&json!({
            "policy": [self.stored.state(), self.stored.policy().map(|p| p.revision)],
            "pending": self.stored.policy().and_then(|p| p.pending.as_ref()).map(|j| &j.body_hash),
            "sharing": self.sharing,
            "tags": self.tags,
            "projects": rows,
            "roots": ctx.roots.map(|r| r.names()),
            "pins": pins,
        })))
    }
}

/// SHA-256 of a JSON value. Object keys serialize in a fixed order.
pub(super) fn digest(value: &Value) -> String {
    hex::encode(Sha256::digest(value.to_string()))
}

/// The local model catalog. Tests point it at a folder in their own state directory.
pub(crate) fn probe(_dir: Option<&Path>) -> Option<LocalProbe> {
    #[cfg(test)]
    if let Some(home) = _dir.map(|dir| dir.join(TEST_HOME)).filter(|home| home.is_dir()) {
        return Some(LocalProbe::new(home.join("t3"), home.join("codex")));
    }
    LocalProbe::from_env()
}

#[cfg(test)]
pub(crate) const TEST_HOME: &str = "test-model-home";

fn cli_installed(_dir: &Path, id: &str) -> bool {
    #[cfg(test)]
    if _dir.join(TEST_HOME).is_dir() {
        return true;
    }
    crate::http::provider_cli_installed(id)
}

/// A usage reading or the provider list says the sign-in is missing or expired.
fn signed_out(ctx: &Context<'_>, provider: &str, registry_id: &str) -> bool {
    [provider, registry_id, desired::catalog_id(provider)].iter().any(|key| {
        [&ctx.providers[key], &ctx.status["meters"][key]].iter().any(|entry| {
            ["authenticated", "login_valid", "auth_ok"].iter().any(|field| entry[*field] == false)
        })
    })
}

/// One built-in runner, checked the same way `/v1/providers/auth`, the model catalog and
/// dispatch check it.
pub(super) fn provider(ctx: &Context<'_>, provider: &'static str) -> OnboardingProvider {
    let catalog_id = desired::catalog_id(provider);
    // Usage and registry entries call this runner `antigravity`.
    let registry_id = if provider == "agy" { "antigravity" } else { provider };
    let installed = cli_installed(ctx.dir, registry_id);
    let registry = ctx.skill_dir.map(|dir| {
        fw_core::providers::inspect(fw_core::providers::Source::SkillDir(dir), |name| {
            std::env::var_os(name).is_some()
        })
    });
    let entry = registry.as_ref().filter(|r| r.ok).and_then(|r| r.providers.get(registry_id));
    let authenticated = if signed_out(ctx, provider, registry_id) {
        Some(false)
    } else {
        entry.map(|p| match p.auth_mode.as_str() {
            "subscription" => p.enabled && installed,
            "none" => p.enabled,
            _ => p.enabled && (p.unmetered || p.api_key_present),
        })
    };
    let policy_allowed = crate::managed::check(provider).is_ok();
    let transport_ready = ctx.sessions.check_delegate_transport(provider).is_ok();
    let admitted = crate::web_host_routes::schedule_runner::admission::available(
        ctx.status,
        ctx.providers,
        provider,
        false,
    );
    let discovery = probe(Some(ctx.dir)).and_then(|p| p.discover(catalog_id, false));
    let registered = crate::model_registry::ModelRegistry::new(ctx.dir).list().unwrap_or_default();
    let models: Vec<_> = discovery
        .iter()
        .flat_map(|d| &d.models)
        .filter(|m| !is_denied_model(&m.id))
        .take(MAX_MODELS)
        .map(|m| OnboardingModel {
            id: m.id.clone(),
            label: m.label.clone(),
            retired: m.sundowned
                || registered.iter().any(|r| r.model_id == m.id && r.sundowned),
            context_window_tokens: m.capabilities.context_window_tokens,
            max_output_tokens: m.capabilities.max_output_tokens,
            supports_tools: m.capabilities.supports_tools,
            supports_vision: m.capabilities.supports_vision,
        })
        .collect();
    let usable_model = models.iter().any(|m| !m.retired);
    let mut reasons = Vec::new();
    for (failed, code) in [
        (!installed, "provider_not_installed"),
        (authenticated == Some(false), "provider_not_authenticated"),
        (authenticated.is_none(), "provider_auth_unknown"),
        (!policy_allowed, "managed_provider_denied"),
        (!transport_ready, "provider_transport_unavailable"),
        (!admitted, "provider_admission_held"),
        (!usable_model, "catalog_missing"),
    ] {
        if failed {
            reasons.push(code.to_owned());
        }
    }
    let local_eligible = policy_allowed && transport_ready && authenticated != Some(false);
    OnboardingProvider {
        provider: provider.into(),
        catalog_id: catalog_id.into(),
        instance: catalog_id.into(),
        installed: Some(installed),
        authenticated,
        policy_allowed,
        transport_ready,
        admitted,
        catalog_fetched_at: discovery.as_ref().map(|d| d.fetched_at.to_rfc3339()),
        local_eligible,
        remote_eligible: local_eligible && authenticated == Some(true) && usable_model,
        models,
        reasons,
    }
}

/// Runners that stay on this computer: `(id, name, enabled, installed, is_local_llm)`.
pub(super) fn local_runners(ctx: &Context<'_>) -> Vec<(String, String, bool, Option<bool>, bool)> {
    let mut runners = Vec::new();
    if let Some(store) = ctx.custom_providers {
        let reply = crate::custom_harnesses::respond(Some(store), "GET", None, b"");
        let body: Value = serde_json::from_slice(&reply.body).unwrap_or_default();
        for row in body["harnesses"].as_array().into_iter().flatten().take(64) {
            if let (Some(id), Some(name)) =
                (row["harness"]["id"].as_str(), row["harness"]["name"].as_str())
            {
                runners.push((
                    id.into(),
                    name.into(),
                    row["harness"]["enabled"] == true,
                    row["installed"].as_bool(),
                    false,
                ));
            }
        }
    }
    if crate::storage::regular_exists_no_follow(&ctx.dir.join("local-llm.json")).unwrap_or(false) {
        runners.push(("local-llm".into(), "Local LLM".into(), true, None, true));
    }
    runners
}
