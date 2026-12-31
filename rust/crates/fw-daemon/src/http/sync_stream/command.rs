//! Only revision-checked theme changes are admitted on this channel.
//! Sensitive operations require the dedicated, online HTTP owner checks.
use super::*;
use crate::runtime::admission::{AdmissionGate, WorkKind};
use crate::{idempotency_receipts::Claim, ui_theme};
use sha2::{Digest, Sha256};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    client_request_id: String,
    patch: Value,
}

pub(super) struct Caller {
    token: BearerToken,
    events: crate::sse::EventBus,
    headers: Zeroizing<Vec<u8>>,
    source: String,
    root: Option<PathBuf>,
    pub(super) dir: Option<PathBuf>,
    secure: bool,
    remote: bool,
    cookie_ui: bool,
    demo: bool,
    toggles: Option<ToggleStore>,
    gate: Option<AdmissionGate>,
    live: Option<crate::live_routes::LiveServices>,
}

impl Caller {
    pub(super) fn new(
        server: &LoopbackServer,
        head: &Head<'_>,
        raw: &[u8],
        peer: SocketAddr,
        demo: bool,
    ) -> Self {
        let rw = server.rw_options.as_ref();
        let live = server.live_services.as_ref();
        Self {
            events: server.events.clone(),
            token: server
                .token
                .clone()
                .expect("preflight requires a configured token"),
            headers: Zeroizing::new(raw.to_owned()),
            source: peer.ip().to_string(),
            root: rw
                .map(|r| r.daemon_dir.clone())
                .or_else(|| server.web_host.core_dir.clone()),
            dir: panels::state_dir(
                rw,
                live,
                server.modular_choices.as_ref(),
                server.rag_policy.as_ref(),
            )
            .map(ToOwned::to_owned),
            secure: head.secure_cookie,
            remote: peer_verify::is_remote_or_forwarded(peer.ip().is_loopback(), head, raw),
            cookie_ui: server.web_host.has_web_ui(),
            demo: demo || server.web_host.demo_mode,
            toggles: server.toggles.clone(),
            gate: rw.map(|r| r.restart.gate().clone()),
            live: live.cloned(),
        }
    }

    fn authorize(&self, body: &[u8]) -> Result<String, Response> {
        if self.demo {
            return Err(error(403, "demo_read_only"));
        }
        // Resolve the original credential afresh, never the upgrade's scoped token.
        let mut head = parse_head(&self.headers)?;
        head.secure_cookie = self.secure;
        let now = Utc::now().timestamp().max(0) as u64;
        let root = self.root.as_deref();
        let scoped = pairing_routes::scope(
            Some(&self.token),
            root,
            &head,
            &self.headers,
            &self.source,
            now,
        )?
        .or_else(|| auth::scoped(&self.token, root, &head, &self.headers, &self.source, now));
        let token = scoped.as_ref().unwrap_or(&self.token);
        preflight_head(&head, Some(token), false, false, self.cookie_ui, false)?;
        head.method = "PATCH";
        head.path = ui_theme::UI_THEME_PATH;
        head.content_length = Some(body.len() as u64);
        head.body = body;
        let res = preflight_head(&head, Some(token), false, false, self.cookie_ui, false)?;
        // A signed GET is never evidence of a signature over a mutation.
        let request = b"PATCH /v1/ui/theme HTTP/1.1\r\n\r\n";
        head.body_start = request.len();
        peer_verify::guard(
            self.toggles.as_ref(),
            Some(res),
            &head,
            request,
            self.remote,
            Some(token),
        )?;
        // Header spelling, spacing and unrelated cookies must not change
        // the durable receipt namespace for an authenticated principal.
        let identity = match token.browser {
            auth::Browser::Session(hash) | auth::Browser::Device(hash) => hash,
            _ => token.digest,
        };
        Ok(format!("obp/theme/{}", hex::encode(identity)))
    }

    fn patch(&self, payload: &[u8]) -> Result<Response, Response> {
        let limits = fw_core::json::Limits {
            max_bytes: ui_theme::MAX_BODY_BYTES + 512,
            max_depth: 12,
        };
        let value = fw_core::json::parse_strict(payload, limits)
            .map_err(|_| error(400, "invalid_sync_command"))?;
        let Patch {
            client_request_id: key,
            patch,
        } = serde_json::from_value(value).map_err(|_| error(400, "invalid_sync_command"))?;
        if !valid_client_request_id(&key) || !patch["expected_revision"].is_u64() {
            return Err(error(400, "key_and_revision_required"));
        }
        let body = serde_json::to_vec(&patch).expect("JSON value");
        let scope = self.authorize(&body)?;
        let dir = self
            .dir
            .as_deref()
            .ok_or_else(|| error(503, "endpoint_unavailable"))?;
        let _permit = self
            .gate
            .as_ref()
            .map(|g| g.enter_accepted(WorkKind::Callback));
        let hash = hex::encode(Sha256::digest(&body));
        let claim = Claim::begin(dir, &scope, &key, &hash)?;
        let response = ui_theme::patch_with_events(dir, &body, Some(&self.events));
        if response.status != 200 {
            claim.release()?;
            return Err(response);
        }
        let result: Value = serde_json::from_slice(&response.body)
            .map_err(|_| error(503, "invalid_theme_receipt"))?;
        let receipt = json!({"client_request_id": key, "revision": result["revision"]});
        if let Some(live) = &self.live {
            live.invalidate_live_cache();
        }
        claim.complete(200, &receipt)?;
        Ok(json_response(200, &receipt))
    }

    pub(super) fn execute(&self, frame: &obp::Frame) -> Response {
        if frame.domain != obp::ENTITIES || frame.codec != obp::CODEC_RAW {
            return error(403, "unsupported_sync_command");
        }
        self.patch(&frame.payload)
            .unwrap_or_else(|response| response)
    }
}
