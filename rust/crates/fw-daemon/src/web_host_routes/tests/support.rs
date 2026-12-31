use super::*;

// Give standalone prompt fixtures a state directory without overriding a
// test's real prompt store or routing toggles.
pub(super) fn route_with_web_host(
    raw: &[u8], snap: &Snapshot, host: &WebHostConfig, token: Option<&BearerToken>, now: DateTime<Utc>,
) -> Response {
    if raw.starts_with(b"POST ") && host.core_dir.is_none()
        && host.prompt_threads.is_none() && host.task_routing_toggles.is_none()
    {
        let dir = crate::storage::tests::TempDir::new("web-host");
        let mut configured = host.clone();
        configured.core_dir = Some(dir.path().to_owned());
        return crate::http::route_with_web_host(raw, snap, &configured, token, now);
    }
    crate::http::route_with_web_host(raw, snap, host, token, now)
}

pub(super) fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap()
}

pub(super) fn fresh_stamp() -> String {
    "2026-12-08T11:59:30+00:00".to_owned()
}

pub(super) fn future_reset() -> String {
    "2026-12-08T16:00:00+00:00".to_owned()
}

pub(super) fn temp_dir(label: &str) -> PathBuf {
    crate::storage::tests::temp_root(&format!("fw-web-host-{label}"))
}

pub(crate) struct StubPromptExecutor {
    pub(crate) recorded: Mutex<Vec<ResolvedPromptRequest>>,
    pub(super) reply: String,
    pub(super) override_model: Option<String>,
    pub(super) latency_ms: Option<u64>,
}

impl StubPromptExecutor {
    pub(crate) fn new(reply: &str) -> Self {
        Self {
            recorded: Mutex::new(Vec::new()),
            reply: reply.to_owned(),
            override_model: None,
            latency_ms: Some(17),
        }
    }
}

impl PromptExecutor for StubPromptExecutor {
    fn execute(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.recorded.lock().unwrap().push(request.clone());
        Ok(PromptExecutionOutput {
            reply: self.reply.clone(),
            provider: request.provider.clone(),
            model: self
                .override_model
                .clone()
                .or_else(|| request.model.clone())
                .unwrap_or_else(|| "default-model".to_owned()),
            latency_ms: self.latency_ms,
        })
    }
}

pub(super) struct StubThreadReader {
    pub(super) messages: Mutex<Option<Vec<ThreadOutputMessage>>>,
}

impl StubThreadReader {
    pub(super) fn with_messages(messages: Vec<ThreadOutputMessage>) -> Self {
        Self {
            messages: Mutex::new(Some(messages)),
        }
    }

    pub(super) fn empty_not_found() -> Self {
        Self {
            messages: Mutex::new(None),
        }
    }
}

impl ThreadOutputReader for StubThreadReader {
    fn read_thread_output(
        &self,
        _thread_id: &str,
        _max_messages: usize,
        _max_bytes: usize,
    ) -> Result<Vec<ThreadOutputMessage>, ThreadOutputError> {
        self.messages
            .lock()
            .unwrap()
            .clone()
            .ok_or(ThreadOutputError::NotFound)
    }
}

pub(super) fn http_get(target: &str, extra_headers: &str) -> Vec<u8> {
    format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra_headers}\r\n")
        .into_bytes()
}

pub(super) fn http_post(target: &str, body: &[u8], extra_headers: &str) -> Vec<u8> {
    let mut req = format!(
        "POST {target} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_headers}\r\n",
        body.len()
    )
    .into_bytes();
    req.extend_from_slice(body);
    req
}

pub(super) fn parse_json_body(resp: &Response) -> Value {
    serde_json::from_slice(&resp.body).expect("valid JSON response")
}

pub(in crate::web_host_routes) fn send_loopback_request(
    server: &LoopbackServer,
    snap: &Snapshot<'_>,
    raw_request: &[u8],
) -> String {
    let addr = server.local_addr().unwrap();
    let req_bytes = raw_request.to_vec();
    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        // Password hashing in a debug build can take over 2 seconds under load.
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(&req_bytes).unwrap();
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if server.serve_one(snap).unwrap() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    client.join().unwrap()
}

pub(super) fn quota_status_with_meters(
    claude_session: f64,
    claude_weekly: f64,
    codex_session: f64,
    codex_weekly: f64,
    antigravity_session: f64,
    antigravity_weekly: f64,
    pacing_modes: Value,
) -> Value {
    let as_of = fresh_stamp();
    let reset = future_reset();
    json!({
        "snapshot_at": as_of,
        "provider_pacing_modes": pacing_modes,
        "meters": {
            "claude": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": claude_session, "resets_at": reset },
                "weekly": { "pct": claude_weekly, "window_min": 10080, "resets_at": reset }
            },
            "codex": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": codex_session, "resets_at": reset },
                "weekly": { "pct": codex_weekly, "window_min": 10080, "resets_at": reset }
            },
            "antigravity": {
                "ok": true,
                "as_of": as_of,
                "five_hour": { "pct": antigravity_session, "resets_at": reset },
                "weekly": { "pct": antigravity_weekly, "window_min": 10080, "resets_at": reset }
            }
        }
    })
}

pub(super) fn unique_temp_policy_path(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fw-claude-mode-ceiling-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir.join("policy.json")
}

pub(super) fn write_ceiling_policy(path: &Path, ceiling: &str) {
    fs::write(
        path,
        format!(
            r#"{{"schema_version":1,"organization":"Example","limits":{{"max_runtime_mode":"{ceiling}"}}}}"#
        ),
    )
    .unwrap();
}

pub(super) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) struct MockHarnessTransport {
    pub(super) reply: Mutex<Result<crate::native_harness::ChatTransportResponse, crate::native_harness::NativeHarnessError>>,
    pub(crate) captured_bodies: Mutex<Vec<String>>,
    pub(crate) captured_urls: Mutex<Vec<String>>,
}

impl MockHarnessTransport {
    pub(super) fn ok(content: &str, model: &str) -> Arc<Self> {
        let body = serde_json::to_vec(&json!({
            "id": "chatcmpl-1",
            "model": model,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": content },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8 }
        }))
        .unwrap();
        Arc::new(Self {
            reply: Mutex::new(Ok(crate::native_harness::ChatTransportResponse {
                status: 200,
                body,
            })),
            captured_bodies: Mutex::new(Vec::new()),
            captured_urls: Mutex::new(Vec::new()),
        })
    }
}

impl crate::native_harness::ChatTransport for MockHarnessTransport {
    fn post_chat_completions(
        &self,
        request: &crate::native_harness::ChatTransportRequest,
    ) -> Result<crate::native_harness::ChatTransportResponse, crate::native_harness::NativeHarnessError>
    {
        self.captured_urls.lock().unwrap().push(request.endpoint.full_url());
        self.captured_bodies
            .lock()
            .unwrap()
            .push(String::from_utf8_lossy(&request.body_json).into_owned());
        self.reply.lock().unwrap().clone()
    }
}

pub(super) struct StubServiceProber;

impl crate::live_routes::ServiceProbeBackend for StubServiceProber {
    fn probe_services(
        &self,
    ) -> std::collections::BTreeMap<String, crate::live_routes::LocalServiceStatus> {
        std::collections::BTreeMap::new()
    }
}

pub(crate) fn spawn_mock_openai_loopback_server(
    reply_text: &str,
    served_model: &str,
    expected_requests: usize,
) -> (
    u16,
    Arc<Mutex<Vec<Value>>>,
    thread::JoinHandle<()>,
) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = Arc::clone(&captured);
    let reply_text = reply_text.to_owned();
    let served_model = served_model.to_owned();
    let handle = thread::spawn(move || {
        let mut handled = 0;
        while handled < expected_requests {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut content_len: Option<usize> = None;
            let mut header_end: Option<usize> = None;
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let hdrs = String::from_utf8_lossy(&buf[..pos]);
                    for line in hdrs.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse::<usize>().ok();
                        }
                    }
                }
                if let (Some(end), Some(cl)) = (header_end, content_len)
                    && buf.len() >= end + cl
                {
                    break;
                }
            }
            if buf.is_empty() {
                continue;
            }
            handled += 1;
            if let Some(end) = header_end
                && let Ok(parsed) = serde_json::from_slice::<Value>(&buf[end..])
            {
                captured_clone.lock().unwrap().push(parsed);
            }
            let body = serde_json::to_vec(&json!({
                "id": "chatcmpl-mock",
                "object": "chat.completion",
                "model": served_model,
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": reply_text },
                    "finish_reason": "stop"
                }]
            }))
            .unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });
    (port, captured, handle)
}

pub(super) struct MockCliPromptRunner {
    pub(super) recorded: Mutex<Vec<ResolvedPromptRequest>>,
    pub(super) reply: String,
}

impl MockCliPromptRunner {
    pub(super) fn new(reply: impl Into<String>) -> Self {
        Self {
            recorded: Mutex::new(Vec::new()),
            reply: reply.into(),
        }
    }
}

impl CliPromptRunner for MockCliPromptRunner {
    fn run_prompt(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.recorded.lock().unwrap().push(request.clone());
        Ok(PromptExecutionOutput {
            reply: self.reply.clone(),
            provider: request.provider.clone(),
            model: request
                .model
                .clone()
                .unwrap_or_else(|| format!("{}-cli", request.provider)),
            latency_ms: Some(12),
        })
    }
}

pub(super) struct StubHealthProbe {
    pub(super) healthy_urls: Vec<String>,
}

impl crate::auto_router::LoopbackHealthProbe for StubHealthProbe {
    fn is_healthy(&self, base_url: &str, _timeout: Duration) -> bool {
        self.healthy_urls.iter().any(|u| u == base_url)
    }
}

pub(super) struct StubColabChecker(pub(super) bool);

impl ColabAvailabilityChecker for StubColabChecker {
    fn is_colab_available(&self) -> bool {
        self.0
    }
}

pub(crate) fn delegate_executor(local: bool, colab: bool) -> Arc<HarnessPromptExecutor> {
    text_executor(local, false, colab)
}

pub(crate) fn text_executor(local: bool, bonsai: bool, colab: bool) -> Arc<HarnessPromptExecutor> {
    captured_text_executor(local, bonsai, colab).0
}

pub(crate) fn captured_text_executor(local: bool, bonsai: bool, colab: bool)
    -> (Arc<HarnessPromptExecutor>, Arc<MockHarnessTransport>) {
    let transport = MockHarnessTransport::ok("summary", "test");
    let endpoints = default_loopback_prompt_endpoints();
    let healthy_urls = endpoints.iter()
        .filter(|ep| (local && ep.provider == "qwen4") || (bonsai && ep.provider == "bonsai") || (colab && ep.provider == "colab"))
        .map(|ep| ep.base_url.clone()).collect();
    let runner = NativeHarnessRunner::new(
        transport.clone(),
        Arc::new(crate::native_harness::MapSecretProvider::new()),
    );
    (Arc::new(HarnessPromptExecutor::loopback_only(endpoints, Arc::new(runner))
        .with_colab_checker(Arc::new(StubColabChecker(colab)))
        .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(
            Arc::new(StubHealthProbe { healthy_urls }),
        )))), transport)
}

pub(super) struct LocalThenCloudExecutor {
    pub(super) local: fn() -> Result<String, PromptError>,
    pub(super) recorded: Mutex<Vec<String>>,
}

impl PromptExecutor for LocalThenCloudExecutor {
    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.recorded.lock().unwrap().push(request.provider.clone());
        let reply = if request.provider == "auto" {
            (self.local)()?
        } else {
            format!("cloud ran on {}", request.provider)
        };
        Ok(PromptExecutionOutput {
            reply,
            provider: request.provider.clone(),
            model: request.model.clone().unwrap_or_else(|| "m".into()),
            latency_ms: Some(1),
        })
    }
}

pub(super) fn schedule_run_for_fallback_test() -> crate::schedules::DueScheduleRun {
    crate::schedules::DueScheduleRun {
        routing: Default::default(),
        core_id: None,
        category: crate::schedules::ScheduleCategory::Custom,
        schedule_id: "sched-fb".into(),
        name: "fallback".into(),
        prompt: "Inspect repo and summarise".into(),
        legacy_target: false, execution_mode: crate::schedules::ExecutionMode::Direct,
        use_schedule_provider: false,
        target_thread_id: None,
        provider: Some("auto".into()),
        model: None,
        compute: None,
        reasoning_effort: None,
        scheduled_for_ms: 1_000,
        run_number: 1,
        occurrence_id: "occ:sched-fb:1".into(),
    }
}

pub(super) fn cloud_snapshot_for_test() -> Arc<ScheduleCloudSnapshot> {
    let providers = json!({ "claude": { "enabled": true }, "codex": { "enabled": true } });
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 15.0, 25.0, 30.0, json!({}));
    Arc::new(move || Some((status.clone(), providers.clone())))
}

pub(super) struct ModelRecordingExecutor {
    pub(super) calls: Mutex<Vec<(String, Option<String>)>>,
    pub(super) missing: Vec<&'static str>,
}

impl PromptExecutor for ModelRecordingExecutor {
    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.calls
            .lock()
            .unwrap()
            .push((request.provider.clone(), request.model.clone()));
        if request.provider == "auto" {
            return Err(PromptError::Timeout("loopback_timeout".into()));
        }
        if self.missing.contains(&request.provider.as_str()) {
            return Err(PromptError::Unavailable("cli_not_found".into()));
        }
        Ok(PromptExecutionOutput {
            reply: format!("cloud ran on {}", request.provider),
            provider: request.provider.clone(),
            model: request.model.clone().unwrap_or_else(|| "m".into()),
            latency_ms: Some(1),
        })
    }
}

pub(super) struct FailingPromptExecutor {
    pub(super) error: PromptError,
    pub(super) calls: Mutex<usize>,
}

impl PromptExecutor for FailingPromptExecutor {
    fn execute(&self, _request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        *self.calls.lock().unwrap() += 1;
        Err(self.error.clone())
    }
}

pub(super) struct SequencedFallbackExecutor {
    pub(super) outcomes: Mutex<BTreeMap<String, Result<String, PromptError>>>,
    pub(super) calls: Mutex<Vec<(String, Option<String>)>>,
    pub(super) supports_local: bool,
    pub(super) vision_providers: Vec<&'static str>,
}

impl PromptExecutor for SequencedFallbackExecutor {
    fn supports_local_auto_fallback(&self) -> bool {
        self.supports_local
    }

    fn vision_provider_available(&self, provider: &str) -> bool {
        self.vision_providers.contains(&provider)
    }

    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.calls
            .lock()
            .unwrap()
            .push((request.provider.clone(), request.model.clone()));
        let outcome = self
            .outcomes
            .lock()
            .unwrap()
            .get(&request.provider)
            .cloned()
            .unwrap_or_else(|| Err(PromptError::Unavailable("not configured".into())));
        outcome.map(|reply| PromptExecutionOutput {
            reply,
            provider: request.provider.clone(),
            model: request
                .model
                .clone()
                .unwrap_or_else(|| format!("{}-default", request.provider)),
            latency_ms: Some(4),
        })
    }
}

pub(super) struct StubRagRetrieverForTrace {
    pub(super) hits: Vec<crate::dynamic_rag::RagHitItem>,
}

impl crate::dynamic_rag::RagRetriever for StubRagRetrieverForTrace {
    fn retrieve(
        &self,
        _engine: crate::dynamic_rag::RagEngineKind,
        _query: &str,
        _project: Option<&str>,
        max_hits: usize,
        _metadata_only: bool,
        _timeout: Duration,
    ) -> crate::dynamic_rag::RagRetrievalOutcome {
        crate::dynamic_rag::RagRetrievalOutcome::Hits(
            self.hits.iter().take(max_hits.max(1)).cloned().collect(),
        )
    }
}
