use super::*;

pub(in crate::web_host_routes) fn format_candidate_label(provider: &str, model: Option<&str>) -> String {
    match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => format!("{provider}/{m}"),
        None => provider.to_owned(),
    }
}

pub(in crate::web_host_routes) fn loopback_model_override(requested_model: &Option<String>) -> Option<String> {
    requested_model.clone().filter(|m| {
        infer_provider_from_model(m).is_none_or(|p| is_local_provider(p) || p == "colab")
    })
}

pub(in crate::web_host_routes) fn model_for_fallback_provider(
    selected_provider: &str,
    selected_model: Option<String>,
    requested_model: Option<&str>,
) -> Option<String> {
    match requested_model.and_then(infer_provider_from_model) {
        Some(inferred) if inferred != selected_provider => selected_model,
        Some(_) => requested_model.map(str::to_owned).or(selected_model),
        None => selected_model.or_else(|| requested_model.map(str::to_owned)),
    }
}

impl ResolvedPromptRequest {
    // Preserve the original path and prompt signals when adding late steers, retrieval and history.
    pub(crate) fn inspect_outbound(&self, policy: &mut AutoRoutePolicy) {
        let task = policy.task.get_or_insert_with(|| {
            DispatchEvalRequest::inferred(&policy.category, &[])
        });
        task.inspect_prompt(&self.prompt);
        if self.history.iter().any(ChatMessage::has_ml_context) {
            task.touches_ml = Some(true);
        }
    }
}
