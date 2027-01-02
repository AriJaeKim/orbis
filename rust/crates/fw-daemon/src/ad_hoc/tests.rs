use super::*;
use crate::web_host_routes::{PromptExecutionOutput, WebHostConfig};
use serde_json::Value;
use std::sync::Barrier;
use std::time::Duration;

struct StubExecutor {
    reply: String,
    provider: String,
    model: String,
    delay: Option<Duration>,
}

impl PromptExecutor for StubExecutor {
    fn supports_local_auto_fallback(&self) -> bool {
        self.provider == "claude"
    }

    fn execute(&self, _req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        if let Some(d) = self.delay {
            thread::sleep(d);
        }
        Ok(PromptExecutionOutput {
            reply: self.reply.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            latency_ms: Some(12),
        })
    }
}

struct BlockingExecutor {
    entered: Arc<Barrier>,
    release: Arc<Barrier>,
}

impl PromptExecutor for BlockingExecutor {
    fn execute(&self, _req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.entered.wait();
        self.release.wait();
        Ok(PromptExecutionOutput {
            reply: "done".to_owned(),
            provider: "qwen4_local".to_owned(),
            model: "qwen4-local".to_owned(),
            latency_ms: Some(5),
        })
    }
}

fn dummy_snap() -> (Value, Value) {
    (
        json!({"meters": {"claude": {"weekly_pct": 40.0, "five_hour_pct": 10.0}}}),
        json!({"providers": [{"id": "claude", "enabled": true}]}),
    )
}

#[test]
fn explicit_effort_cannot_override_low_only_haiku_discovery() {
    use crate::dispatch_eval::{ProviderKind, effort_matrix::with_low_only_offer};
    let dir = crate::storage::tests::temp_root("adhoc-offer");
    let store = AdHocStore::new(&dir);
    let now = Utc::now();
    let status = json!({"meters":{"claude":{
        "ok":true, "as_of":now, "five_hour":{"pct":10.0}, "weekly":{"pct":20.0,"window_min":10080}
    }}});
    let model = "claude-haiku-5-5";
    let providers = json!({"claude":{"enabled":true,"models":[model]}});
    let mut cfg = WebHostConfig::new().with_prompt_executor(Arc::new(
        crate::web_host_routes::HarnessPromptExecutor::unavailable(),
    ));
    cfg.task_routing_toggles = Some(crate::toggles::ToggleStore::new(&dir));
    with_low_only_offer(ProviderKind::Claude, model, || {
        for (provider, requested) in [("claude", Some(model)), ("auto", None)] {
            let req = serde_json::from_value(json!({
                "prompt":"check CSS", "provider":provider, "model":requested, "effort":"high"
            })).unwrap();
            let snap = Snapshot { status: &status.clone().into(), providers: &providers };
            let result = store.spawn_detached(req, &snap, Some(&cfg), None, None, now);
            assert!(matches!(result, Err(AdHocError::InvalidInput("invalid_effort"))), "{provider}: {result:?}");
            assert!(!store.store_path().exists());
        }
    });
}

#[test]
fn auto_image_routes_to_vision_cloud_or_fails_closed() {
    let dir = crate::storage::tests::temp_root("fw-adhoc-vision");
    let store = AdHocStore::new(&dir);
    let now = Utc::now();
    let as_of = now.to_rfc3339();
    let reset = (now + chrono::Duration::hours(1)).to_rfc3339();
    let status = json!({
        "snapshot_at": as_of,
        "meters": {"claude": {
            "ok": true,
            "as_of": as_of,
            "five_hour": {"pct": 10.0, "resets_at": reset},
            "weekly": {"pct": 40.0, "window_min": 10080, "resets_at": reset}
        }}
    });
    let web_host = WebHostConfig::new()
        .with_uploads_dir(dir.join("uploads"))
        .with_prompt_executor(Arc::new(StubExecutor {
            reply: "Screenshot inspected".into(),
            provider: "claude".into(),
            model: "claude-sonnet-4-5".into(),
            delay: None,
        }));
    let req: AdHocCreateRequest = serde_json::from_value(json!({
        "prompt": "Inspect screenshot",
        "attachments": [{"name": "screen.png", "data_url": "data:image/png;base64,iVBORw0KGgpzaG90"}]
    })).unwrap();
    for enabled in [false, true] {
        let providers = json!({
            "qwen4_local": {"enabled": true},
            "qwen4_colab": {"enabled": true},
            "claude": {"enabled": enabled}
        });
        let snap = Snapshot { status: &status.clone().into(), providers: &providers };
        let result = store.spawn_detached(
            req.clone(), &snap, Some(&web_host), None, None, now,
        );
        if enabled {
            assert_eq!(result.unwrap().provider, "claude");
        } else {
            let Err(AdHocError::Vision(err)) = result else {
                panic!("expected vision routing to fail closed");
            };
            assert_eq!(err.to_string(), vision_unavailable().to_string());
        }
    }
}

#[test]
fn detached_uploads_rollback_on_insert_failure_and_worker_rejection() {
    let dir = crate::storage::tests::temp_root("adhoc-rollback");
    let store = AdHocStore::new(&dir);
    let (status, providers) = dummy_snap();
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let uploads = dir.join("uploads");
    let cfg = WebHostConfig::new().with_uploads_dir(&uploads)
        .with_prompt_executor(Arc::new(crate::web_host_routes::HarnessPromptExecutor::unavailable()));
    let req: AdHocCreateRequest = serde_json::from_value(json!({
        "prompt":"go", "provider":"claude",
        "attachments":[{"data_url":"data:text/plain;base64,dGVzdA=="}]
    })).unwrap();
    let spawn = || store.spawn_detached(req.clone(), &snap, Some(&cfg), None, None, Utc::now());
    std::fs::write(store.store_path(), b"invalid").unwrap();
    assert!(matches!(spawn(), Err(AdHocError::StoreUnavailable(_))));
    assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 0);
    std::fs::remove_file(store.store_path()).unwrap();
    let record = spawn().unwrap();
    for _ in 0..100 {
        if store.get(&record.id).unwrap().status.is_terminal() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(store.get(&record.id).unwrap().status, AdHocStatus::Failed);
    assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn spawn_detached_completes_and_redacts_secrets() {
    let dir = crate::storage::tests::temp_root("fw-adhoc-complete");
    let store = AdHocStore::new(&dir);
    let (status, providers) = dummy_snap();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let fake_secret = ["sk", "ant-api03-1234567890abcdefghij"].join("-");
    let web_host = WebHostConfig::new().with_prompt_executor(Arc::new(StubExecutor {
        reply: format!("Summary done: {fake_secret}"),
        provider: "qwen4_local".to_owned(),
        model: "qwen4-local".to_owned(),
        delay: None,
    }));
    let rec = store
        .spawn_detached(
            AdHocCreateRequest {
                thread_limit: None,
                prompt: "summarize release notes".to_owned(),
                provider: Some("qwen4_local".to_owned()),
                model: Some("qwen4-local".to_owned()),
                effort: None,
                project: Some("fleet-watch".to_owned()),
                attachments: Vec::new(),
                touched_paths: Vec::new(),
                prompt_id: None,
                rag_auto_inject: None,
                mode: None,
                device_tier: None,
            },
            &snap,
            Some(&web_host),
            None,
            None,
            Utc::now(),
        )
        .expect("spawn detached");
    assert_eq!(rec.status, AdHocStatus::Running);
    assert_eq!(rec.project.as_deref(), Some("fleet-watch"));

    // Poll briefly for background completion.
    let mut final_rec = rec.clone();
    for _ in 0..50 {
        final_rec = store.get(&rec.id).expect("get record");
        if final_rec.status.is_terminal() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(final_rec.status, AdHocStatus::Completed);
    let reply = final_rec.reply.as_deref().unwrap_or_default();
    assert!(!reply.contains(&fake_secret));
    assert!(!reply.is_empty());

    // Dismiss succeeds once terminal.
    store.dismiss(&rec.id).expect("dismiss completed");
    assert!(matches!(store.get(&rec.id), Err(AdHocError::NotFound)));
}

#[test]
fn running_thread_cannot_be_dismissed_and_forbidden_model_rejected() {
    let dir = crate::storage::tests::temp_root("fw-adhoc-running");
    let store = AdHocStore::new(&dir);
    let (status, providers) = dummy_snap();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let web_host = WebHostConfig::new().with_prompt_executor(Arc::new(BlockingExecutor {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    }));

    // Forbidden model rejected fail-closed.
    let err = store
        .spawn_detached(
            AdHocCreateRequest {
                thread_limit: None,
                prompt: "hello".to_owned(),
                provider: Some("antigravity".to_owned()),
                model: Some("gemini-4-blocked".to_owned()),
                effort: None,
                project: None,
                attachments: Vec::new(),
                touched_paths: Vec::new(),
                prompt_id: None,
                rag_auto_inject: None,
                mode: None,
                device_tier: None,
            },
            &snap,
            Some(&web_host),
            None,
            None,
            Utc::now(),
        )
        .unwrap_err();
    assert!(matches!(err, AdHocError::ForbiddenModel));

    let rec = store
        .spawn_detached(
            AdHocCreateRequest {
                thread_limit: None,
                prompt: "background task".to_owned(),
                provider: Some("qwen4_local".to_owned()),
                model: None,
                effort: None,
                project: None,
                attachments: Vec::new(),
                touched_paths: Vec::new(),
                prompt_id: None,
                rag_auto_inject: None,
                mode: None,
                device_tier: None,
            },
            &snap,
            Some(&web_host),
            None,
            None,
            Utc::now(),
        )
        .expect("spawn");
    entered.wait();
    assert!(matches!(store.dismiss(&rec.id), Err(AdHocError::StillRunning)));
    release.wait();
    for _ in 0..50 {
        if store.get(&rec.id).expect("get").status.is_terminal() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    store.dismiss(&rec.id).expect("dismiss after completion");
}

#[test]
fn orphaned_running_record_is_failed_dismissable_and_frees_capacity() {
    let dir = crate::storage::tests::temp_root("fw-adhoc-orphan");
    let orphan = json!({"id": "adhoc_orphan", "prompt_id": "adhoc_p_orphan", "prompt_preview": "left running",
        "provider": "qwen4_local", "status": "running", "created_at_ms": 1_000, "updated_at_ms": 1_000});
    let threads: Vec<Value> = (0..MAX_ADHOC_THREADS)
        .map(|i| { let mut rec = orphan.clone(); rec["id"] = json!(format!("adhoc_orphan_{i}")); rec })
        .collect();
    std::fs::write(
        dir.join(ADHOC_THREADS_FILE_NAME),
        serde_json::to_vec(&json!({"schema_version": ADHOC_SCHEMA_VERSION, "threads": threads})).unwrap(),
    ).unwrap();
    // A restarted daemon owns none of these workers: every record reads back as failed.
    let store = AdHocStore::new(&dir);
    let (threads, counts) = store.list(None, None).expect("list");
    assert_eq!((counts.running, counts.failed), (0, MAX_ADHOC_THREADS));
    assert!(threads.iter().all(|t| t.error.as_deref() == Some(ADHOC_INTERRUPTED_ERROR) && t.finished_at_ms.is_some()));
    let reread = AdHocStore::new(&dir).get("adhoc_orphan_0").expect("persisted");
    assert_eq!(reread.status, AdHocStatus::Failed);
    store.dismiss("adhoc_orphan_0").expect("orphan dismissable");

    // A full store of orphans no longer blocks new work, and a live worker is never reconciled.
    let (status, providers) = dummy_snap();
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let (entered, release) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
    let web_host = WebHostConfig::new().with_prompt_executor(Arc::new(BlockingExecutor {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    }));
    let req: AdHocCreateRequest =
        serde_json::from_value(json!({"prompt": "after restart", "provider": "qwen4_local"})).unwrap();
    let rec = store.spawn_detached(req, &snap, Some(&web_host), None, None, Utc::now()).expect("spawn");
    entered.wait();
    assert_eq!(store.get(&rec.id).unwrap().status, AdHocStatus::Running);
    release.wait();
    for _ in 0..100 {
        if store.get(&rec.id).unwrap().status.is_terminal() { break; }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(store.get(&rec.id).unwrap().status, AdHocStatus::Completed);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_store_fails_closed() {
    let dir = crate::storage::tests::temp_root("fw-adhoc-corrupt");
    std::fs::write(dir.join(ADHOC_THREADS_FILE_NAME), b"{not valid json").expect("write");
    let store = AdHocStore::new(&dir);
    assert!(matches!(
        store.list(None, None),
        Err(AdHocError::StoreUnavailable(_))
    ));
}

struct FallbackAdHocExecutor {
    fail_provider: &'static str,
    calls: Mutex<Vec<String>>,
}

impl PromptExecutor for FallbackAdHocExecutor {
    fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.calls.lock().unwrap().push(req.provider.clone());
        if req.prompt_id.as_deref() == Some("adhoc-fb-trace") {
            assert_eq!(req.agy_mode.mode, crate::runner::AgyMode::Plan);
        }
        if req.provider == self.fail_provider {
            return Err(PromptError::Timeout("provider timed out".into()));
        }
        Ok(PromptExecutionOutput {
            reply: format!("ok from {}", req.provider),
            provider: req.provider.clone(),
            model: req.model.clone().unwrap_or_else(|| "fallback-model".into()),
            latency_ms: Some(7),
        })
    }
}

fn auto_with_saved_pacing(
    now: DateTime<Utc>,
    pacing: Value,
    five_hour: f64,
) -> Result<AdHocThreadRecord, AdHocError> {
    let dir = crate::storage::tests::TempDir::new("adhoc-saved-pacing");
    let store = AdHocStore::new(dir.path());
    let toggles = crate::toggles::ToggleStore::new(dir.path());
    toggles.apply_patch(&serde_json::from_value(json!({
        "provider_pacing": {"claude": pacing}
    })).unwrap(), 1).unwrap();
    let mut cfg = WebHostConfig::new().with_prompt_executor(Arc::new(FallbackAdHocExecutor {
        fail_provider: "",
        calls: Mutex::new(Vec::new()),
    }));
    cfg.task_routing_toggles = Some(toggles);
    let mut status = crate::dispatch_eval::usage::catch_up_burn_tests::raw_snapshot(now, 49.0);
    status["meters"]["claude"]["five_hour"]["pct"] = json!(five_hour);
    let providers = json!({"codex":{"enabled":false}, "bonsai":{"enabled":false}});
    let req = serde_json::from_value(json!({"prompt":"Adjust the palette","provider":"auto"})).unwrap();
    let rec = store.spawn_detached(
        req, &Snapshot { status: &status.clone().into(), providers: &providers }, Some(&cfg), None, None, now,
    )?;
    for _ in 0..100 {
        if store.active_workers() == 0 {
            return store.get(&rec.id);
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("Ad Hoc worker did not finish");
}

#[test]
fn ad_hoc_auto_keeps_catch_up_settled_one_point_behind() {
    use crate::dispatch_eval::usage::catch_up_burn_tests::{active, snapshot};
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    assert!(!active(&snapshot(now, 50.0), None, now));
    let rec = auto_with_saved_pacing(now, json!({"mode":"catch_up"}), 60.0).unwrap();
    assert_eq!(rec.provider, "claude");
    assert_eq!(rec.status, AdHocStatus::Completed);
    assert!(!active(&snapshot(now, 49.0), None, now));
}

#[test]
fn ad_hoc_auto_denies_seventy_percent_at_saved_sixty_percent_cap() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let run = |used| auto_with_saved_pacing(now, json!({"hard_cap_pct":60}), used);
    assert_eq!(run(59.0).unwrap().provider, "claude");
    assert!(matches!(run(70.0), Err(AdHocError::NoEligibleProvider)));
}

#[test]
fn auto_detached_falls_back_to_next_provider_and_records_trace() {
    let dir = crate::storage::tests::temp_root("fw-adhoc-auto-fallback");
    let store = AdHocStore::new(&dir);
    let now = Utc::now();
    let as_of = now.to_rfc3339();
    let reset = (now + chrono::Duration::hours(1)).to_rfc3339();
    let status = json!({
        "snapshot_at": as_of,
        "meters": {
            "claude": {
                "ok": true,
                "as_of": as_of,
                "five_hour": {"pct": 10.0, "resets_at": reset},
                "weekly": {"pct": 10.0, "window_min": 10080, "resets_at": reset}
            },
            "codex": {
                "ok": true,
                "as_of": as_of,
                "five_hour": {"pct": 25.0, "resets_at": reset},
                "weekly": {"pct": 25.0, "window_min": 10080, "resets_at": reset}
            }
        }
    });
    let providers = json!({
        "claude": {"enabled": true},
        "codex": {"enabled": true},
        "antigravity": {"enabled": false},
        "bonsai": {"enabled": false}
    });
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let exec = Arc::new(FallbackAdHocExecutor {
        fail_provider: "claude",
        calls: Mutex::new(Vec::new()),
    });
    let web_host = WebHostConfig::new().with_prompt_executor(exec.clone());

    let rec = store
        .spawn_detached(
            AdHocCreateRequest {
                thread_limit: None,
                prompt: "detached fallback test".into(),
                provider: Some("auto".into()),
                model: None,
                effort: None,
                project: Some("fleet-watch".into()),
                attachments: Vec::new(),
                touched_paths: Vec::new(),
                prompt_id: Some("adhoc-fb-trace".into()),
                rag_auto_inject: None,
                mode: Some("read_only".into()),
                device_tier: None,
            },
            &snap,
            Some(&web_host),
            None,
            None,
            now,
        )
        .expect("spawn detached");
    let mut final_rec = rec.clone();
    for _ in 0..80 {
        final_rec = store.get(&rec.id).expect("get");
        if final_rec.status.is_terminal() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(final_rec.status, AdHocStatus::Completed);
    assert_eq!(final_rec.provider, "codex");
    assert_eq!(final_rec.reply.as_deref(), Some("ok from codex"));
    assert_eq!(exec.calls.lock().unwrap().as_slice(), ["claude", "codex"]);
    let trace = web_host.prompt_trace_store.snapshot("adhoc-fb-trace", None);
    assert!(trace.done);
    assert_eq!(trace.attempts.len(), 2);
    assert_eq!(trace.attempts[0].provider, "claude");
    assert_eq!(trace.attempts[0].status, "failed");
    assert_eq!(trace.attempts[1].provider, "codex");
    assert_eq!(trace.attempts[1].status, "ok");

    // Explicit non-Auto detached provider fails closed without fallback.
    let explicit_exec = Arc::new(FallbackAdHocExecutor {
        fail_provider: "claude",
        calls: Mutex::new(Vec::new()),
    });
    let explicit_cfg = WebHostConfig::new().with_prompt_executor(explicit_exec.clone());
    let explicit_rec = store
        .spawn_detached(
            AdHocCreateRequest {
                thread_limit: None,
                prompt: "explicit claude".into(),
                provider: Some("claude".into()),
                model: None,
                effort: None,
                project: None,
                attachments: Vec::new(),
                touched_paths: Vec::new(),
                prompt_id: None,
                rag_auto_inject: None,
                mode: None,
                device_tier: None,
            },
            &snap,
            Some(&explicit_cfg),
            None,
            None,
            now,
        )
        .expect("spawn explicit");
    let mut explicit_final = explicit_rec.clone();
    for _ in 0..80 {
        explicit_final = store.get(&explicit_rec.id).expect("get");
        if explicit_final.status.is_terminal() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(explicit_final.status, AdHocStatus::Failed);
    assert_eq!(explicit_exec.calls.lock().unwrap().as_slice(), ["claude"]);
}
