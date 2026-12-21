use super::*;
use crate::auto_router::LoopbackHealthProbe;
use crate::colab_routes::{
    ColabError, ColabRuntimeState, ColabSettingsRequest, ColabStartRequest, ColabStatus,
    GpuTier, RuntimeFleet, RuntimeInfo,
};

struct StaticColabController(ColabStatus);
impl ColabController for StaticColabController {
    fn status(&self) -> Result<ColabStatus, ColabError> { Ok(self.0.clone()) }
    fn start(&self, _: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
        Err(ColabError::Unavailable("unused".into()))
    }
    fn stop(&self) -> Result<ColabStatus, ColabError> {
        Err(ColabError::Unavailable("unused".into()))
    }
    fn update_settings(&self, _: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
        Err(ColabError::Unavailable("unused".into()))
    }
}

struct AlwaysHealthyTcpProbe;
impl LoopbackHealthProbe for AlwaysHealthyTcpProbe {
    fn is_healthy(&self, _base_url: &str, _timeout: Duration) -> bool { true }
}

struct RecordingTransport(Mutex<usize>);
impl crate::native_harness::ChatTransport for RecordingTransport {
    fn post_chat_completions(
        &self,
        _request: &crate::native_harness::ChatTransportRequest,
    ) -> Result<crate::native_harness::ChatTransportResponse, NativeHarnessError> {
        *self.0.lock().unwrap() += 1;
        let body = concat!(
            r#"{"id":"chatcmpl-1","model":"qwen4","choices":[{"index":0,"#,
            r#""message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"#,
            r#""usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}"#
        )
        .as_bytes()
        .to_vec();
        Ok(crate::native_harness::ChatTransportResponse { status: 200, body })
    }
}

fn managed_status(state: ColabRuntimeState, health: &str) -> ColabStatus {
    ColabStatus {
        status: state, gpu_tier: Some(GpuTier::T4),
        settled_cu: Some(2.0), cap_cu: Some(20.0),
        daily_settled_cu: Some(2.0), daily_cu_cap: Some(20.0),
        fleet: Some(RuntimeFleet {
            max_concurrent_runtimes: 2,
            runtimes: vec![RuntimeInfo {
                runtime_id: "t4-qwen4-abliterated".into(), tier: GpuTier::T4, status: state,
                endpoint_url: Some(DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL.into()),
                endpoint_health: health.into(), pinned: true, lease_id: Some("standing".into()),
                job: Some("build".into()), busy: Some(false), idle_timeout_s: Some(60),
                settled_cu: 2.0, committed_cu: Some(6.0), cu_per_hour: Some(1.32),
                teardown_verified: false,
            }],
            cu_per_hour: Some(1.32), committed_cu: Some(6.0), active_workers: Some(0),
        }),
        ..ColabStatus::unknown()
    }
}

fn auto_prompt_request() -> ResolvedPromptRequest {
    ResolvedPromptRequest {
        prompt: "hello".into(), provider: "auto".into(), model: None, effort: None,
        project: None, attachments: Vec::new(), history: Vec::new(),
        prompt_id: None, permission_mode: None,
        agy_mode: Default::default(),
    }
}

#[test]
fn shared_colab_dispatch_applies_live_probe_health_and_fails_closed_on_auth_failure() {
    let ep = LoopbackPromptEndpoint::new(
        COLAB_PROVIDER,
        DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
        DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL,
    );
    let ctrl: Arc<dyn ColabController> = Arc::new(StaticColabController(managed_status(
        ColabRuntimeState::Running,
        "ready",
    )));
    let make_executor = |probe: fn(GpuTier) -> &'static str| {
        let transport = Arc::new(RecordingTransport(Mutex::new(0)));
        let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
        let exec = HarnessPromptExecutor::loopback_only(vec![ep.clone()], Arc::new(runner))
            .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(
                Arc::new(AlwaysHealthyTcpProbe),
            )))
            .with_colab_checker(Arc::new(SharedColab::with_probe(ctrl.clone(), probe)));
        (exec, transport)
    };

    // Live-probed healthy funded runtime dispatches through HarnessPromptExecutor.
    let (healthy_exec, healthy_transport) = make_executor(|_| "healthy");
    assert!(healthy_exec.pin_delegate_endpoint(&ep).is_some());
    let out = healthy_exec
        .execute_via_loopback_with_policy(&auto_prompt_request(), Some(&AutoRoutePolicy::default()), None)
        .expect("healthy colab should dispatch");
    assert_eq!(out.provider, COLAB_PROVIDER);
    assert_eq!(*healthy_transport.0.lock().unwrap(), 1);

    // Fresh funded runtime ("ready") fails closed in HarnessPromptExecutor when live probe
    // returns "authorization required" or "unavailable".
    for failing_probe in [
        (|_| "authorization required") as fn(GpuTier) -> &'static str,
        (|_| "unavailable") as fn(GpuTier) -> &'static str,
    ] {
        let (blocked_exec, blocked_transport) = make_executor(failing_probe);
        assert!(blocked_exec.pin_delegate_endpoint(&ep).is_none());
        let err = blocked_exec
            .execute_via_loopback_with_policy(&auto_prompt_request(), Some(&AutoRoutePolicy::default()), None)
            .expect_err("failing live probe must block colab dispatch");
        assert!(
            matches!(err, PromptError::Unavailable(ref msg) if msg == "colab_unavailable_or_capped"),
            "unexpected error: {err:?}"
        );
        assert_eq!(*blocked_transport.0.lock().unwrap(), 0);
    }

    // Stale managed runtime (Unknown) stays fail-closed even if live probe reports healthy.
    let stale_ctrl: Arc<dyn ColabController> = Arc::new(StaticColabController(
        managed_status(ColabRuntimeState::Unknown, "unknown"),
    ));
    assert!(!SharedColab::with_probe(stale_ctrl, |_| "healthy").endpoint_available(&ep.base_url));
}
