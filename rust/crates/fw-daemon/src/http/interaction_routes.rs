//! Handle attachments, device interactions, previews and clarification.

use super::*;

pub(super) fn respond(
    res: Resource<'_>,
    head: &Head,
    web_host: Option<&WebHostConfig>,
    effective_daemon_dir: Option<&std::path::Path>,
    preview_sessions: Option<&PreviewSessionStore>,
    clarify_backend: Option<&Arc<dyn crate::clarify::ClarifyBackend>>,
    now: DateTime<Utc>,
) -> Option<Response> {
    let web_host = web_host.map(|config| config as &dyn crate::uploads::UploadConfig);
    Some(match res {
        Resource::Attachments | Resource::Transcribe => crate::attachments_routes::respond(
            res == Resource::Transcribe,
            head.content_type,
            head.query,
            head.body,
            web_host,
            now,
        ),
        Resource::Devices => crate::device_routes::respond_list(head.query),
        Resource::DeviceScreenshot(id) => crate::device_routes::respond_screenshot(
            id,
            head.query,
            head.body,
            web_host,
            effective_daemon_dir,
            now,
        ),
        Resource::DeviceAction(id) => {
            crate::device_routes::respond_action(id, head.query, head.body)
        }
        Resource::PreviewHtmlValidate => {
            crate::preview_routes::respond_html_validate(head.query, head.body)
        }
        Resource::PreviewStatus
        | Resource::PreviewOpen
        | Resource::PreviewScreenshot
        | Resource::PreviewSnapshot
        | Resource::PreviewFetch => {
            let ephemeral;
            let store = match preview_sessions {
                Some(store) => store,
                None => {
                    ephemeral = PreviewSessionStore::new();
                    &ephemeral
                }
            };
            match res {
                Resource::PreviewStatus => crate::preview_routes::respond_status(head.query, store),
                Resource::PreviewOpen => {
                    crate::preview_routes::respond_open(head.query, head.body, store, now)
                }
                Resource::PreviewScreenshot => crate::preview_routes::respond_screenshot(
                    head.query,
                    head.body,
                    store,
                    web_host,
                    effective_daemon_dir,
                    now,
                ),
                Resource::PreviewSnapshot => {
                    crate::preview_routes::respond_snapshot(head.query, head.body, store)
                }
                Resource::PreviewFetch => {
                    crate::preview_routes::respond_fetch(head.query, head.body)
                }
                _ => unreachable!(),
            }
        }
        Resource::Clarify => crate::clarify::respond(head, clarify_backend.map(|b| b.as_ref())),
        _ => return None,
    })
}
