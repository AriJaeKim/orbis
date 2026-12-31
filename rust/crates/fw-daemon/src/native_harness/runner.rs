use super::DEFAULT_REQUEST_TIMEOUT;
use super::error::{
    NativeHarnessError, extract_http_error_summary, sanitize_error, sanitize_error_text,
};
use super::payload::{
    NativeChatRequest, build_chat_completions_payload, validate_chat_request,
};
use super::response::{NativeChatResponse, parse_chat_completions_response};
use super::secrets::{EnvSecretProvider, SecretProvider};
use super::transport::{ChatTransport, ChatTransportRequest, LoopbackHttpTransport};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

// Keep only bounded fingerprints, never prompt text or tool arguments.
#[derive(Clone)]
struct PrefixSnapshot {
    digest: String,
    system: Vec<[u8; 32]>,
    tools: Vec<[u8; 32]>,
}

pub(super) fn fingerprint(value: &Value) -> [u8; 32] {
    // Hash the bytes in wire order, including object key order.
    Sha256::digest(value.to_string()).into()
}

// A patch describes the new sequence in order. [start,count] copies a run from
// the immutable base, objects are literal replacements/additions. Omitted old
// positions disappear. null keeps the entire sequence and [] clears it.
pub(super) fn positional_patch(old: &[[u8; 32]], new: &[[u8; 32]], values: &[Value]) -> Value {
    if old == new {
        return Value::Null;
    }
    let positions: BTreeMap<_, _> = old.iter().enumerate().map(|(i, h)| (h, i)).collect();
    let mut edits = Vec::new();
    let mut i = 0;
    while i < new.len() {
        if let Some(&start) = positions.get(&new[i]) {
            let count = old[start..]
                .iter()
                .zip(&new[i..])
                .take_while(|(a, b)| a == b)
                .count();
            edits.push(json!([start, count]));
            i += count;
        } else {
            edits.push(values[i].clone());
            i += 1;
        }
    }
    Value::Array(edits)
}

/// Direct native OpenAI-compatible chat-completions runner.
pub struct NativeHarnessRunner {
    transport: Arc<dyn ChatTransport>,
    prefixes: std::sync::Mutex<BTreeMap<String, PrefixSnapshot>>,
    secrets: Arc<dyn SecretProvider>,
    allowed_origins: Vec<String>,
    request_timeout: Duration,
}

impl fmt::Debug for NativeHarnessRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeHarnessRunner")
            .field("allowed_origins_count", &self.allowed_origins.len())
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

impl NativeHarnessRunner {
    /// Construct a runner with explicit [`ChatTransport`] and [`SecretProvider`] implementations.
    pub fn new(transport: Arc<dyn ChatTransport>, secrets: Arc<dyn SecretProvider>) -> Self {
        Self {
            transport,
            prefixes: std::sync::Mutex::default(),
            secrets,
            allowed_origins: Vec::new(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }

    /// Construct a runner configured with [`LoopbackHttpTransport::default()`] and
    /// [`EnvSecretProvider`].
    pub fn loopback_default() -> Self {
        Self::new(
            Arc::new(LoopbackHttpTransport::default()),
            Arc::new(EnvSecretProvider),
        )
    }

    /// Construct a runner with a custom transport and default [`EnvSecretProvider`].
    pub fn with_transport(transport: impl ChatTransport + 'static) -> Self {
        Self::new(Arc::new(transport), Arc::new(EnvSecretProvider))
    }

    /// Construct a runner with a custom transport and custom secret provider.
    pub fn with_transport_and_secrets(
        transport: impl ChatTransport + 'static,
        secrets: impl SecretProvider + 'static,
    ) -> Self {
        Self::new(Arc::new(transport), Arc::new(secrets))
    }

    /// Configure an explicit operator-approved `allowed_origins` list for cloud BYOK targets.
    pub fn with_allowed_origins(
        mut self,
        origins: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.allowed_origins = origins.into_iter().map(Into::into).collect();
        self
    }

    /// Configure the absolute end-to-end deadline passed to the transport for each call
    /// (defaults to [`DEFAULT_REQUEST_TIMEOUT`]).
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    // Full frames keep ordinary messages/tools plus a receipt descriptor.
    // Delta frames carry only the dynamic tail and the two positional patches.
    fn prepare_prefix(
        &self,
        request: &NativeChatRequest,
        payload: &mut Value,
    ) -> Option<(String, PrefixSnapshot)> {
        let id = request
            .prompt_window
            .as_deref()
            .filter(|s| !s.trim().is_empty())?;
        let window = format!(
            "{:x}",
            Sha256::digest(
                json!([
                    id,
                    request.target.base_url(),
                    request.target.model(),
                    request.target.api_key_env(),
                ])
                .to_string()
            )
        );
        let receipt = self.transport.prefix_receipt(&window)?;
        // Use the compiled wire boundary, including any provider content blocks.
        let messages = payload["messages"].as_array()?;
        let count = messages.iter().take_while(|m| m["role"] == "system").count();
        let (digest, system, tools, frame, is_delta) = {
            let payload_tools: &[Value] = payload
                .get("tools")
                .and_then(Value::as_array)
                .map_or(&[], Vec::as_slice);
            // Bound metadata independently of the byte budget (many tiny messages).
            if count + payload_tools.len() > 1024 {
                return None;
            }
            let system_messages = messages.get(..count)?;
            let system: Vec<_> = system_messages.iter().map(fingerprint).collect();
            let tools: Vec<_> = payload_tools.iter().map(fingerprint).collect();
            let mut hash = Sha256::new();
            hash.update(b"v1");
            hash.update(window.as_bytes());
            hash.update((count as u64).to_be_bytes());
            for h in system.iter().chain(&tools) {
                hash.update(h);
            }
            let digest = format!("v1:{:x}", hash.finalize());
            let mut frame = json!({"window":window, "digest":digest});
            let previous = self.prefixes.lock().ok()?.get(&window).cloned();
            let is_delta = if let Some(old) = previous.filter(|s| s.digest == receipt) {
                frame["base"] = json!(receipt);
                frame["system"] = positional_patch(&old.system, &system, system_messages);
                frame["tools"] = positional_patch(&old.tools, &tools, payload_tools);
                true
            } else {
                false
            };
            (digest, system, tools, frame, is_delta)
        };
        if is_delta {
            payload["messages"].as_array_mut()?.drain(..count);
            payload.as_object_mut()?.remove("tools");
        }
        payload["fw_prefix"] = frame;
        Some((
            window,
            PrefixSnapshot {
                digest,
                system,
                tools,
            },
        ))
    }

    /// Execute one non-streaming `/v1/chat/completions` call against `request.target`.
    pub fn complete(
        &self,
        request: &NativeChatRequest,
    ) -> Result<NativeChatResponse, NativeHarnessError> {
        self.complete_until(request, self.deadline()?, &|| false, &mut || {}, None)
    }

    pub(crate) fn deadline(&self) -> Result<Instant, NativeHarnessError> {
        Instant::now().checked_add(self.request_timeout).ok_or_else(|| {
            NativeHarnessError::InvalidConfig("invalid request timeout".into())
        })
    }

    /// The caller shares one deadline across all candidates in a loopback dispatch.
    pub(crate) fn complete_until(
        &self,
        request: &NativeChatRequest,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
        handoff: &mut dyn FnMut(),
        hermes: Option<&super::hermes::Policy>,
    ) -> Result<NativeChatResponse, NativeHarnessError> {
        let endpoint = request
            .target
            .validate_with_allowed_origins(&self.allowed_origins)?;
        // A generic local target must not silently opt into the Hermes listener.
        if endpoint.is_loopback() && endpoint.port() == 8642 && hermes.is_none() {
            return Err(NativeHarnessError::InvalidConfig("Hermes is disabled".into()));
        }
        if hermes.is_some() && (!endpoint.is_loopback() || !request.tools.is_empty()
            || !self.transport.forbids_cross_origin_redirects()) {
            return Err(NativeHarnessError::UnsupportedTransport("unsafe Hermes target".into()));
        }
        let is_openrouter = endpoint.origin() == "https://openrouter.ai";
        validate_chat_request(request)?;

        if request.target.api_key_env().is_some()
            && !self.transport.forbids_cross_origin_redirects()
        {
            return Err(NativeHarnessError::UnsupportedTransport(
                "BYOK transport must certify it forbids cross-origin redirects".into(),
            ));
        }

        if !endpoint.is_loopback() && !self.transport.validates_resolved_peer_addresses() {
            return Err(NativeHarnessError::UnsupportedTransport(
                "remote BYOK transport must certify it validates resolved peer IP addresses".into(),
            ));
        }

        let authorization_bearer = match request.target.api_key_env() {
            None => request.bearer_token.clone(),
            Some(env_var) => {
                // Never propagate raw error text from an arbitrary SecretProvider.
                let maybe_secret = self.secrets.get_secret(env_var).map_err(|err| match err {
                    NativeHarnessError::MissingSecret { .. } => NativeHarnessError::MissingSecret {
                        env_var: env_var.to_owned(),
                    },
                    _ => NativeHarnessError::InvalidConfig(format!(
                        "failed to load API key from environment variable {env_var}"
                    )),
                })?;
                let secret = maybe_secret.ok_or_else(|| NativeHarnessError::MissingSecret {
                    env_var: env_var.to_owned(),
                })?;
                Some(secret)
            }
        };

        let mut payload = build_chat_completions_payload(request)?;
        let pending = self.prepare_prefix(request, &mut payload);
        let body_json = serde_json::to_vec(&payload).map_err(|e| {
            NativeHarnessError::InvalidConfig(format!("failed to serialize request payload: {e}"))
        })?;

        let transport_req = ChatTransportRequest {
            deadline: deadline.min(self.deadline()?),
            ..ChatTransportRequest::new(endpoint, body_json, authorization_bearer)
        };

        if hermes.is_some_and(|policy| !policy.admit(request.target.model())) {
            return Err(NativeHarnessError::TransportIo("Hermes dispatch denied".into()));
        }
        if cancelled() {
            return Err(NativeHarnessError::TransportIo("prompt interrupted".into()));
        }
        if Instant::now() >= transport_req.deadline {
            return Err(NativeHarnessError::TransportIo("HTTP request deadline exceeded".into()));
        }
        let resp = self
            .transport
            .post_with_handoff(&transport_req, cancelled, handoff)
            .map_err(|err| sanitize_error(err, transport_req.authorization_bearer.as_ref()))?;

        // Fail closed on a transport that ignored the byte limit or deadline, before the
        // status branch so oversized error bodies never become ordinary HTTP status errors.
        if resp.body.len() > transport_req.max_response_bytes {
            return Err(NativeHarnessError::ResponseTooLarge {
                limit: transport_req.max_response_bytes,
            });
        }
        if Instant::now() > transport_req.deadline {
            return Err(NativeHarnessError::TransportIo(
                "HTTP request deadline exceeded".into(),
            ));
        }

        if resp.status != 200 {
            let raw_msg = extract_http_error_summary(resp.status, &resp.body);
            let safe_msg =
                sanitize_error_text(&raw_msg, transport_req.authorization_bearer.as_ref());
            return Err(NativeHarnessError::HttpStatus {
                status: resp.status,
                message: safe_msg,
            });
        }

        let response = if transport_req.endpoint.is_loopback() && request.tools.is_empty() {
            super::response::parse_response(&resp.body, request.target.model(), false, true)
        } else {
            parse_chat_completions_response(&resp.body, request.target.model(), is_openrouter)
        }.map_err(|err| sanitize_error(err, transport_req.authorization_bearer.as_ref()))?;
        if cancelled() {
            return Err(NativeHarnessError::TransportIo("prompt interrupted".into()));
        }
        if let Some((key, snapshot)) = pending
            && let Ok(mut cache) = self.prefixes.lock()
        {
            if cache.len() >= 64 && !cache.contains_key(&key) {
                cache.pop_first();
            }
            cache.insert(key, snapshot);
        }
        Ok(response)
    }
}
