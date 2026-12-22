use super::*;
use crate::model_registry::{Budget, Capabilities, Error, ModelProbeRunner, Observation};
use crate::web_host_routes::{
    PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) struct CatalogProbe(pub PathBuf);

pub(crate) fn candidate(dir: &Path, id: &str) -> Option<CustomProviderRecord> {
    if crate::runner::targets::reserved_target(id) {
        return None;
    }
    CustomProviderStore::new(dir)
        .get(id)
        .ok()?
        .filter(|p| p.kind.requires_base_url())
}

/// Reuse the registry URL parser. Aliases cannot bypass managed loopback slots
/// or the separate Colab budget and warm-server credential checks.
pub(crate) fn supports_text_delegate(base: &str) -> bool {
    validation::parse_validated_url(base).is_ok_and(|url| {
        url.scheme == validation::UrlScheme::Http
            && url.is_loopback
            && !matches!(url.port, 8089 | 8096..=8101)
    })
}

fn send(
    kind: CustomProviderKind,
    base: &str,
    env: Option<&str>,
    body: Option<Value>,
    timeout: Duration,
    handoff: &mut dyn FnMut(),
    stopped: &dyn Fn() -> bool,
) -> Result<TransportResponse, Error> {
    let base = validate_provider_base_url(kind, base).map_err(|_| Error::Failed)?;
    let key = match env {
        Some(name) => Some(EnvSecretLookup.lookup(name).ok_or(Error::Failed)?),
        None => None,
    };
    let (method, url, body) = match body {
        Some(v) => (
            HttpMethod::Post,
            ingest::build_completion_url(kind, &base),
            v.to_string().into_bytes(),
        ),
        None => (HttpMethod::Get, ingest::build_models_url(&base), Vec::new()),
    };
    let request = TransportRequest {
        method,
        url,
        body,
        headers: ingest::build_auth_headers(kind, key.as_deref()),
        timeout,
        max_response_bytes: MAX_TRANSPORT_RESPONSE_BYTES,
    };
    let mut response = LoopbackIngestTransport
        .execute_with_handoff(&request, handoff, stopped)
        .map_err(|_| Error::Failed)?;
    if !(200..300).contains(&response.status) {
        return Err(Error::Failed);
    }
    if let Some(secret) = key {
        response.body = String::from_utf8_lossy(&response.body)
            .replace(&secret, "[REDACTED]")
            .into_bytes();
    }
    Ok(response)
}

#[cfg(test)]
#[test]
fn rejected_or_refused_provider_never_takes_ownership() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let refused = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    for base in ["invalid", &refused] {
        let result = send(
            CustomProviderKind::OpenaiCompatible,
            base,
            None,
            Some(json!({})),
            Duration::from_secs(3),
            &mut || panic!("no request write attempted"),
            &|| false,
        );
        assert!(result.is_err());
    }
}

impl ModelProbeRunner for CatalogProbe {
    fn catalog_only(&self) -> bool {
        true
    }
    fn run(&self, provider: &str, id: &str, budget: Budget) -> Result<Observation, Error> {
        let response = if let Some(p) = candidate(&self.0, provider) {
            send(
                p.kind,
                &p.base_url,
                p.api_key_env.as_deref(),
                None,
                budget.timeout,
                &mut || {},
                &|| false,
            )?
        } else {
            let endpoints = crate::web_host_routes::default_loopback_prompt_endpoints();
            let base = match provider {
                "ollama" => "http://127.0.0.1:11434",
                _ => {
                    &endpoints
                        .iter()
                        .filter(|ep| ep.provider == provider)
                        .min_by_key(|ep| ep.model != id)
                        .ok_or(Error::Failed)?
                        .base_url
                }
            };
            send(
                CustomProviderKind::OpenaiCompatible,
                base,
                None,
                None,
                budget.timeout,
                &mut || {},
                &|| false,
            )?
        };
        let hint = discovery::extract_models_from_response(&response.body)
            .map_err(|_| Error::Failed)?
            .0
            .into_iter()
            .find(|m| m.id == id)
            .ok_or(Error::Failed)?;
        // Listing models consumes no inference tokens. Do not infer generation latency.
        Ok(Observation {
            input_tokens: Some(0),
            output_tokens: Some(0),
            capabilities: Capabilities {
                context_window_tokens: hint.context_window,
                max_output_tokens: hint.max_output_tokens,
                supports_tools: hint.supports_tools,
                supports_vision: hint.supports_vision,
                supports_reasoning_effort: hint
                    .supports_reasoning_effort
                    .or_else(|| (hint.supports_thinking == Some(false)).then_some(false)),
                supports_prompt_cache: hint.supports_prompt_cache,
                supported_effort_levels: hint.effort_levels,
            },
            ..Default::default()
        })
    }
}

pub(crate) struct CustomPrompt<'a> {
    pub record: CustomProviderRecord,
    pub quote: Option<crate::cache_advice::Quote>,
    pub monitor: Option<&'a crate::cache_advice::Monitor>,
}

impl PromptExecutor for CustomPrompt<'_> {
    fn execute(&self, r: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_with_handoff(r, None, None, &mut || {})
    }

    fn execute_with_handoff(
        &self,
        r: &ResolvedPromptRequest,
        _trace: Option<&crate::web_host_routes::PromptTraceStore>,
        _policy: Option<&crate::auto_router::AutoRoutePolicy>,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_cancellable(r, handoff, &|| false)
    }
}

impl CustomPrompt<'_> {
    pub(crate) fn execute_cancellable(
        &self,
        r: &ResolvedPromptRequest,
        handoff: &mut dyn FnMut(),
        stopped: &dyn Fn() -> bool,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let failed = || PromptError::Unavailable("custom_provider_failed".into());
        let model = r
            .model
            .as_ref()
            .or(self.record.default_model.as_ref())
            .ok_or_else(failed)?;
        if r.provider != self.record.id
            || !r.attachments.is_empty()
            || validate_model_id(model).is_err()
        {
            return Err(failed());
        }
        let mut messages: Vec<Value> = r.history.iter().map(|m| json!(m)).collect();
        messages.push(json!({"role":"user","content":r.prompt}));
        let body = json!({"model":model,"messages":messages,"max_tokens":2048,"stream":false});
        let started = std::time::Instant::now();
        let resp = send(
            self.record.kind,
            &self.record.base_url,
            self.record.api_key_env.as_deref(),
            Some(body),
            Duration::from_secs(30),
            handoff,
            stopped,
        )
        .map_err(|_| failed())?;
        let v: Value = serde_json::from_slice(&resp.body).map_err(|_| failed())?;
        let reply = v
            .pointer("/choices/0/message/content")
            .or_else(|| v.pointer("/content/0/text"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(failed)?;
        if let (Some(monitor), Some(quote)) = (self.monitor, self.quote.as_ref())
            && self.record.kind == CustomProviderKind::OpenaiCompatible
            && self.record.id == quote.provider
            && model == &quote.model
        {
            monitor.observe(started, quote, &v);
        }
        Ok(PromptExecutionOutput {
            reply: reply.into(),
            model: model.clone(),
            provider: self.record.id.clone(),
            latency_ms: None,
        })
    }
}
