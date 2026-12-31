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

/// Input requirements derived from prompt attachments while keeping raw media
/// bytes distinct from text transcripts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AttachmentRequirements {
    pub(crate) has_image: bool,
    pub(crate) has_raw_media: bool,
    pub(crate) has_transcript_only: bool,
}

fn starts_with_ignore_ascii_case(value: &str, prefix: &str) -> bool {
    value
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn has_extension(name: &str, exts: &[&str]) -> bool {
    Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            exts.contains(&lower.as_str())
        })
}

fn has_raw_media_data_url(attachment: &Value, prefixes: &[&str]) -> bool {
    attachment["data_url"]
        .as_str()
        .is_some_and(|url| prefixes.iter().any(|p| starts_with_ignore_ascii_case(url, p)))
}

fn has_mime_prefix(attachment: &Value, prefixes: &[&str]) -> bool {
    ["type", "mime", "mime_type", "content_type"]
        .into_iter()
        .any(|key| {
            attachment[key].as_str().is_some_and(|mime| {
                let lower = mime.to_ascii_lowercase();
                prefixes.iter().any(|p| lower.starts_with(p))
            })
        })
}

const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "svg", "ico", "avif", "heic",
    "heif",
];
const AV_EXTS: &[&str] = &[
    "mp3", "wav", "m4a", "aac", "ogg", "opus", "flac", "mp4", "webm", "mov", "mkv", "avi",
];

fn is_transcript_representation(attachment: &Value) -> bool {
    const MEDIA_URLS: &[&str] = &["data:image/", "data:audio/", "data:video/"];
    if has_raw_media_data_url(attachment, MEDIA_URLS)
        || ["saved_path", "upload_id"].into_iter().any(|key| {
            attachment[key].as_str().is_some_and(|path| {
                has_extension(path, IMAGE_EXTS) || has_extension(path, AV_EXTS)
            })
        })
    {
        return false;
    }
    let explicit_kind = ["type", "kind"].into_iter().any(|key| {
        attachment[key]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case("transcript"))
    });
    let text_mime = has_mime_prefix(attachment, &["text/"]);
    let has_text_body = ["transcript", "text", "content"].into_iter().any(|key| {
        attachment[key]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    });
    explicit_kind || text_mime || has_text_body && !has_mime_prefix(attachment, &["image/", "audio/", "video/"])
}

pub(crate) fn classify_attachments(attachments: &[Value]) -> AttachmentRequirements {
    let mut out = AttachmentRequirements::default();
    let mut saw_transcript = false;
    for attachment in attachments {
        let req = classify_attachment(attachment);
        out.has_image |= req.has_image;
        out.has_raw_media |= req.has_raw_media;
        saw_transcript |= req.has_transcript_only;
    }
    out.has_transcript_only = saw_transcript && !out.has_raw_media;
    out
}

fn classify_attachment(attachment: &Value) -> AttachmentRequirements {
    if is_transcript_representation(attachment) {
        return AttachmentRequirements {
            has_image: false,
            has_raw_media: false,
            has_transcript_only: true,
        };
    }
    let name_has = |exts: &[&str]| {
        ["name", "filename", "upload_id", "saved_path"]
            .into_iter()
            .any(|key| attachment[key].as_str().is_some_and(|n| has_extension(n, exts)))
            || attachment.as_str().is_some_and(|n| has_extension(n, exts))
    };
    let is_image = has_mime_prefix(attachment, &["image/"])
        || has_raw_media_data_url(attachment, &["data:image/"])
        || name_has(IMAGE_EXTS);
    if is_image {
        return AttachmentRequirements {
            has_image: true,
            has_raw_media: true,
            has_transcript_only: false,
        };
    }
    let is_av = has_mime_prefix(attachment, &["audio/", "video/"])
        || has_raw_media_data_url(attachment, &["data:audio/", "data:video/"])
        || name_has(AV_EXTS);
    if is_av {
        return AttachmentRequirements {
            has_image: false,
            has_raw_media: true,
            has_transcript_only: false,
        };
    }
    AttachmentRequirements::default()
}

pub(crate) fn is_image_attachment(attachment: &Value) -> bool {
    classify_attachment(attachment).has_image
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
    policy.requirements.requires_vision = true;
    policy.requirements.requires_raw_media = true;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_do_not_hide_stored_media() {
        for key in ["saved_path", "upload_id"] {
            for path in ["frame.png", "clip.WAV", "clip.mp4"] {
                let req = classify_attachments(&[json!({(key):path, "transcript":"caption"})]);
                assert!(req.has_raw_media && !req.has_transcript_only);
                assert_eq!(req.has_image, path == "frame.png");
            }
        }
    }

    #[test]
    fn separates_raw_media_requirements_from_text_transcripts() {
        let ocr_transcript = json!({
            "name": "screenshot.png",
            "mime_type": "text/plain",
            "transcript": "button says Save"
        });
        assert!(!is_image_attachment(&ocr_transcript));
        assert_eq!(
            classify_attachments(std::slice::from_ref(&ocr_transcript)),
            AttachmentRequirements {
                has_image: false,
                has_raw_media: false,
                has_transcript_only: true,
            }
        );

        let typed_transcript = json!({"type": "transcript", "name": "meeting.wav", "content": "hi"});
        assert_eq!(
            classify_attachments(&[typed_transcript]),
            AttachmentRequirements {
                has_image: false,
                has_raw_media: false,
                has_transcript_only: true,
            }
        );

        let raw_audio = json!({
            "name": "note.m4a",
            "mime_type": "audio/mp4",
            "data_url": "data:audio/mp4;base64,AAAA"
        });
        assert!(!is_image_attachment(&raw_audio));
        assert_eq!(
            classify_attachments(std::slice::from_ref(&raw_audio)),
            AttachmentRequirements {
                has_image: false,
                has_raw_media: true,
                has_transcript_only: false,
            }
        );

        // Raw media payload always takes precedence over an accompanying transcript field.
        let image_with_transcript = json!({
            "name": "shot.png",
            "data_url": "DATA:IMAGE/PNG;base64,iVBORw0KGgo=",
            "transcript": "caption text"
        });
        assert!(is_image_attachment(&image_with_transcript));
        assert_eq!(
            classify_attachments(&[ocr_transcript, image_with_transcript]),
            AttachmentRequirements {
                has_image: true,
                has_raw_media: true,
                has_transcript_only: false,
            }
        );
    }
}
