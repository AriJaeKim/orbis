//! Vision-capable provider checks for image attachments.

use super::*;

pub(super) const VISION_UNAVAILABLE_CODE: &str = "vision_provider_unavailable";
pub(super) const VISION_UNAVAILABLE_MESSAGE: &str =
    "image attachments require a vision-capable provider (Claude, Codex, or Gemini)";

pub(super) const VISION_UNAVAILABLE_DETAIL: &str = "vision_provider_unavailable: image attachments require a vision-capable provider (Claude, Codex, or Gemini)";

pub(crate) fn vision_unavailable() -> PromptError {
    PromptError::Unavailable(VISION_UNAVAILABLE_DETAIL.to_owned())
}

pub(crate) fn vision_error_response(err: &PromptError) -> Response {
    if matches!(err, PromptError::ForbiddenModel(_)) {
        return error(400, "forbidden_model");
    }
    json_response(503, &json!({
        "schema_version": SCHEMA_VERSION,
        "ok": false,
        "error": { "code": VISION_UNAVAILABLE_CODE, "message": VISION_UNAVAILABLE_MESSAGE }
    }))
}

pub(crate) fn is_vision_provider(provider: &str) -> bool {
    matches!(provider, "claude" | "codex" | "gemini" | "antigravity" | "agy")
        || fw_core::providers::codex_api_id(provider).is_some()
}

pub(crate) fn is_image_attachment(attachment: &Value) -> bool {
    let has_image_extension = |name: &str| {
        Path::new(name)
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" |
                "svg" | "ico" | "avif" | "heic" | "heif"
            ))
    };
    ["type", "mime", "mime_type", "content_type"].into_iter().any(|key| {
        attachment[key].as_str().is_some_and(|mime| mime.to_ascii_lowercase().starts_with("image/"))
    }) || attachment["data_url"].as_str().is_some_and(|url| url.starts_with("data:image/"))
        || ["name", "filename", "upload_id", "saved_path"].into_iter().any(|key| {
            attachment[key].as_str().is_some_and(has_image_extension)
        })
        || attachment.as_str().is_some_and(has_image_extension)
}

pub(crate) fn select_vision_candidate_from_map(
    status: &Value,
    providers: &Value,
    executor: Option<&dyn PromptExecutor>,
    task_policy: &AutoRoutePolicy,
    risk: RiskLevel,
    toggles: Option<&ToggleState>,
    now: DateTime<Utc>,
) -> Result<TaskRoute, PromptError> {
    // Override tier preference for vision, retaining task, isolation and managed policy.
    let mut policy = task_policy.clone();
    policy.is_high_risk = false;
    policy.allowed_providers = ["claude", "codex", "antigravity"]
        .into_iter()
        .filter(|provider| {
            executor.is_some_and(|exec| {
                exec.vision_provider_available(provider)
                    || (*provider == "antigravity" && exec.vision_provider_available("gemini"))
            })
        })
        .map(str::to_owned)
        .collect();
    let route = select_cloud_candidate(
        status,
        providers,
        risk,
        Some(&policy),
        toggles,
        true,
        now,
    )
    .map_err(|code| match code {
        "forbidden_model" => PromptError::ForbiddenModel(code.into()),
        _ => vision_unavailable(),
    })?;
    let mut selected = route.provider.as_str().to_owned();
    if selected == "antigravity"
        && executor.is_some_and(|exec| {
            !exec.vision_provider_available("antigravity")
                && exec.vision_provider_available("gemini")
        })
    {
        selected = "gemini".to_owned();
    }
    Ok(TaskRoute {
        provider: selected,
        model: route.model,
        effort: route.effort,
        alternatives: Vec::new(),
    })
}
