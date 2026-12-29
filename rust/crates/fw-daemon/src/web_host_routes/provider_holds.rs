//! Feature-request sink and provider hold checks.

use super::*;
use fw_contract::settings::ProviderPacingMode;

/// [`crate::feature_requests::DispatchSink`] backed by a [`PromptExecutor`] (such as
/// [`HarnessPromptExecutor`]). Dispatches queued feature requests through `"auto"`
/// provider routing for the item's `project_id`.
pub struct PromptExecutorFeatureRequestSink {
    pub(super) executor: Arc<dyn PromptExecutor>,
    routes: crate::http::schedule_dispatch::Routes,
}

impl PromptExecutorFeatureRequestSink {
    #[must_use]
    pub fn new(executor: Arc<dyn PromptExecutor>) -> Self {
        Self {
            executor,
            routes: Default::default(),
        }
    }

    /// Where to read the target thread's permission limit.
    #[must_use]
    pub(crate) fn with_routes(mut self, routes: crate::http::schedule_dispatch::Routes) -> Self {
        self.routes = routes;
        self
    }
}

impl crate::feature_requests::DispatchSink for PromptExecutorFeatureRequestSink {
    fn dispatch(
        &self,
        record: &crate::feature_requests::FeatureRequestRecord,
    ) -> Result<crate::feature_requests::DispatchReceipt, String> {
        let mut prompt = record.prompt.clone();
        self.executor
            .append_project_rules(Some(&record.project_id), &mut prompt);
        let req = ResolvedPromptRequest {
            prompt,
            provider: "auto".to_owned(),
            model: None,
            effort: None,
            project: Some(record.project_id.clone()),
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
            agy_mode: HeadlessMode::resolve(None, false, None).limit(
                crate::http::schedule_dispatch::target_thread_limit(
                    &self.routes,
                    record.target_thread_id.as_deref(),
                ),
            ),
        };
        match self.executor.execute(&req) {
            Ok(_out) => Ok(crate::feature_requests::DispatchReceipt {
                target_thread_id: record.target_thread_id.clone(),
            }),
            Err(err) => Err(err.to_string()),
        }
    }
}

pub(super) fn provider_aliases(provider: ProviderKind) -> &'static [&'static str] {
    match provider {
        ProviderKind::Claude => &["claude", "anthropic"],
        ProviderKind::Codex => &["codex", "openai"],
        ProviderKind::Antigravity => &["antigravity", "gemini", "agy"],
        ProviderKind::Bonsai => &["bonsai"],
        ProviderKind::Qwen4 => provider_name_aliases("qwen4"),
    }
}

pub(super) fn value_is_hold_mode(val: &Value) -> bool {
    val.as_str()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("hold"))
}

pub(super) fn value_is_burn_mode(val: &Value) -> bool {
    val.as_str()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("burn"))
}

pub(crate) use crate::ports::provider::provider_name_aliases;

/// Only an operator mode may override a meter's pacing recommendation.
pub(crate) fn never_hold(status: &Value, toggles: Option<&ToggleState>, provider: &str) -> bool {
    let explicit = explicit_pacing_modes(toggles, provider);
    if explicit.is_empty() {
        return pacing_modes_in_effect(status, None, provider)
            .into_iter()
            .any(ProviderPacingMode::skips_meter_pacing);
    }
    explicit
        .into_iter()
        .all(|mode| mode.is_some_and(ProviderPacingMode::skips_meter_pacing))
}

/// Saved modes across the provider's aliases. A mode this build does not know stays as None.
fn explicit_pacing_modes(
    toggles: Option<&ToggleState>,
    provider: &str,
) -> Vec<Option<ProviderPacingMode>> {
    let Some(state) = toggles else {
        return Vec::new();
    };
    std::iter::once(provider)
        .chain(provider_name_aliases(provider).iter().copied())
        .filter_map(|key| state.provider_pacing.get(key)?.mode.as_deref())
        .map(ProviderPacingMode::parse)
        .collect()
}

/// Saved alias modes win over the modes in `status`.
pub(crate) fn pacing_modes_in_effect(
    status: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
) -> Vec<ProviderPacingMode> {
    let explicit = explicit_pacing_modes(toggles, provider);
    if !explicit.is_empty() {
        return explicit.into_iter().flatten().collect();
    }
    std::iter::once(provider)
        .chain(provider_name_aliases(provider).iter().copied())
        .filter_map(|key| status["provider_pacing_modes"][key].as_str())
        .filter_map(ProviderPacingMode::parse)
        .collect()
}

pub(crate) fn endpoint_is_held(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
) -> bool {
    held_with_modes(status, providers, toggles, provider, status)
}

pub(crate) fn held_with_modes(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
    effective_modes: &Value,
) -> bool {
    let aliases = provider_name_aliases(provider);
    let has_toggle = toggles.is_some_and(|t| {
        std::iter::once(provider)
            .chain(aliases.iter().copied())
            .any(|key| t.provider_pacing.get(key).is_some_and(|p| p.mode.is_some()))
    });
    let check_name = |k: &str| {
        if value_is_hold_mode(&effective_modes["provider_pacing_modes"][k])
            || (!has_toggle && value_is_hold_mode(&status["provider_pacing_modes"][k]))
        {
            return true;
        }
        if let Some(meters) = status.get("meters").and_then(Value::as_object)
            && meters.get(k).is_some_and(|m| {
                m.get("hold") == Some(&Value::Bool(true))
                    || (m.get("pacing_mode").is_some_and(value_is_hold_mode)
                        && !never_hold(effective_modes, toggles, provider))
            })
        {
            return true;
        }
        if let Some(map) = providers.as_object()
            && map.get(k).is_some_and(|p| {
                p.get("hold") == Some(&Value::Bool(true))
                    || p.get("pacing_mode").is_some_and(value_is_hold_mode)
            })
        {
            return true;
        }
        if let Some(t) = toggles
            && t.provider_pacing
                .get(k)
                .and_then(|p| p.mode.as_deref())
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("hold"))
        {
            return true;
        }
        false
    };
    if aliases.is_empty() {
        check_name(provider)
    } else {
        aliases.iter().any(|k| check_name(k))
    }
}

/// Applies explicit `hold` pacing modes (from status, providers, and live toggles) onto a
/// cloned providers map so [`crate::dispatch_eval::evaluate_at`] skips every held provider
/// alongside capped, disabled, stale, and limit-reached providers.
pub(super) fn providers_with_hold_overlay(status: &Value, providers: &Value) -> Value {
    providers_with_effective_holds(status, providers, None)
}

#[test]
fn qwen_hold_disables_all_local_aliases() {
    let result = providers_with_effective_holds(
        &serde_json::json!({"provider_pacing_modes":{"qwen4":"hold"}}),
        &serde_json::json!({}),
        None,
    );
    for alias in provider_name_aliases("qwen4") {
        assert_eq!(result[*alias]["enabled"], false);
    }
}

pub(super) fn providers_with_effective_holds(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
) -> Value {
    let mut map = providers.as_object().cloned().unwrap_or_default();
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
        ProviderKind::Bonsai,
        ProviderKind::Qwen4,
    ] {
        if endpoint_is_held(status, providers, toggles, provider.as_str()) {
            for &alias in provider_aliases(provider) {
                let entry = map
                    .entry(alias.to_owned())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("enabled".to_owned(), Value::Bool(false));
                } else {
                    let mut obj = Map::new();
                    obj.insert("enabled".to_owned(), Value::Bool(false));
                    *entry = Value::Object(obj);
                }
            }
        }
    }
    Value::Object(map)
}

pub(crate) fn apply_pacing_holds_to_policy(
    policy: &mut AutoRoutePolicy,
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
) {
    let qwen_held = endpoint_is_held(status, providers, toggles, "qwen4");
    let bonsai_held = endpoint_is_held(status, providers, toggles, "bonsai");
    let colab_held = endpoint_is_held(status, providers, toggles, "colab");
    if qwen_held || bonsai_held {
        let mut expanded = Vec::new();
        for item in &policy.allowed_providers {
            if item == "local" {
                if !qwen_held {
                    expanded.push("qwen4".to_owned());
                }
                if !bonsai_held {
                    expanded.push("bonsai".to_owned());
                }
            } else if (item == "qwen4" && qwen_held) || (item == "bonsai" && bonsai_held) {
                continue;
            } else {
                expanded.push(item.clone());
            }
        }
        policy.allowed_providers = expanded;
    }
    if colab_held {
        policy.allowed_providers.retain(|p| p != "colab");
    }
}

pub(super) fn provider_is_burn_or_catch_up_active(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: ProviderKind,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    crate::dispatch_eval::usage::catch_up_burn_active(
        status, status, providers, toggles, provider.as_str(), now,
    ) || provider_is_burn_mode(status, providers, toggles, provider)
}

pub(super) fn provider_is_burn_mode(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: ProviderKind,
) -> bool {
    let aliases = provider_aliases(provider);
    if let Some(modes) = status
        .get("provider_pacing_modes")
        .and_then(Value::as_object)
        && aliases
            .iter()
            .any(|k| modes.get(*k).is_some_and(value_is_burn_mode))
    {
        return true;
    }
    if let Some(meters) = status.get("meters").and_then(Value::as_object)
        && aliases.iter().any(|k| {
            meters
                .get(*k)
                .is_some_and(|m| m.get("pacing_mode").is_some_and(value_is_burn_mode))
        })
    {
        return true;
    }
    if let Some(map) = providers.as_object()
        && aliases.iter().any(|k| {
            map.get(*k).is_some_and(|p| {
                p.get("burn_mode") == Some(&Value::Bool(true))
                    || p.get("pacing_mode").is_some_and(value_is_burn_mode)
            })
        })
    {
        return true;
    }
    if let Some(t) = toggles
        && aliases.iter().any(|k| {
            t.provider_pacing
                .get(*k)
                .and_then(|p| p.mode.as_deref())
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("burn"))
                || t.providers.get(*k).is_some_and(|s| s.burn_mode)
        })
    {
        return true;
    }
    false
}
