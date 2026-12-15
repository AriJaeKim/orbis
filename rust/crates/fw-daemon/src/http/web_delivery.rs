//! Deliver the dashboard, bundled assets, APK and health probe.

use super::*;

pub(super) fn respond(
    res: Resource<'_>,
    head: &Head,
    web_host: Option<&WebHostConfig>,
    token: Option<&BearerToken>,
    environment: RuntimeEnvironment,
) -> Option<Response> {
    Some(match res {
        Resource::WebUiIndex => respond_web_ui_index_with_token(
            head.query,
            web_host,
            token,
            head.accept_encoding.as_deref(),
            head.if_none_match,
            head.secure_cookie,
        ),
        Resource::WebUiSpaFallback => respond_web_ui_spa_fallback_with_token(
            web_host,
            token,
            head.accept_encoding.as_deref(),
            head.if_none_match,
            head.secure_cookie,
        ),
        Resource::WebUiAsset(asset_rel) => respond_web_ui_asset_conditional(
            asset_rel,
            head.query,
            web_host,
            head.accept_encoding.as_deref(),
            head.if_none_match,
            head.if_modified_since,
        ),
        Resource::WebUiVendorThree(name) => {
            let (encoding, tag) = (head.accept_encoding.as_deref(), head.if_none_match);
            respond_vendor_three(name, head.query, web_host, encoding, tag)
        }
        Resource::ApkDownload => respond_apk_download(head.query, web_host),
        Resource::ApkDownloadNamed(filename) => {
            respond_apk_download_for_filename(Some(filename), head.query, web_host)
        }
        Resource::ApkManifest => respond_apk_manifest(head.query, web_host),
        Resource::Healthz => respond_healthz(head.query, environment),
        _ => return None,
    })
}
