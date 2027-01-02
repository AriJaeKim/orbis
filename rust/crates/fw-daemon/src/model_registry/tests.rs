use super::*;
use crate::{
    http::{BearerToken, Snapshot, route_with_custom_providers},
    provider_ingest::CustomProviderStore,
    storage::tests::temp_root,
};
const ID: &str = "gpt-6.3-astra";
const PROVIDER: &str = "codex";
const TOKEN: &str = "test-secret-token-0123456789abcdef01";
fn now() -> DateTime<Utc> {
    "2026-12-13T00:00:00Z".parse().unwrap()
}
fn store() -> CustomProviderStore {
    CustomProviderStore::new(temp_root("model-registry"))
}
#[test]
fn carbon_view_after_discovery() {
    let r = store().registry;
    let id = "gemini-4-carbon";
    r.ingest_discovered_models("antigravity", [(id, Capabilities::default())], now()).unwrap();
    let row = r.list().unwrap()[0].view();
    assert_eq!(row["model_id"], id);
    assert_eq!(row["supported_effort_levels"], json!(["low", "medium", "high"]));
    assert_eq!(row["default_effort"], "high");
    assert_eq!(row["option_key"], "thought_level");
}

fn seed_astra(r: &ModelRegistry) -> usize {
    r.ingest_discovered_models(PROVIDER, [(ID, Capabilities::default())], now())
        .unwrap()
}
fn sample() -> Observation {
    Observation {
        worker: None,
        input_tokens: Some(100),
        cached_tokens: Some(40),
        output_tokens: Some(20),
        ttft_ms: Some(240),
        first_pass_accepted: Some(true),
        cost_preset: Some(CostPreset::ApiPayPerToken),
        capabilities: Capabilities {
            context_window_tokens: Some(10000),
            supports_tools: Some(true),
            supports_reasoning_effort: Some(true),
            ..Default::default()
        },
    }
}

#[derive(Debug)]
struct Runner(Observation);
impl ModelProbeRunner for Runner {
    fn run(&self, p: &str, id: &str, b: Budget) -> Result<Observation> {
        assert_eq!((p, id), (PROVIDER, ID));
        assert_eq!(b.max_tokens, MAX_PROBE_TOKENS);
        assert_eq!(b.timeout, PROBE_TIMEOUT);
        Ok(self.0.clone())
    }
}
fn request(s: &CustomProviderStore, method: &str, path: &str, body: &str, status: u16) -> Value {
    let token = BearerToken::new(TOKEN).unwrap();
    let empty = json!({});
    let auth = if method == "UNAUTH" {
        String::new()
    } else {
        format!("Authorization: Bearer {TOKEN}\r\n")
    };
    let method = if method == "UNAUTH" { "GET" } else { method };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let res = route_with_custom_providers(
        req.as_bytes(),
        &Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        },
        Some(s),
        None,
        None,
        Some(&token),
        now(),
    );
    assert_eq!(
        res.status,
        status,
        "{method} {path}: {}",
        String::from_utf8_lossy(&res.body)
    );
    serde_json::from_slice(&res.body).unwrap()
}
const ROOT: &str = "/v1/models/registry";
const PROBE: &str = "/v1/models/registry/probe";
const SELECT: &str = r#"{"model_id":"gpt-6.3-astra"}"#;

#[test]
fn completion_updates_only_the_executing_catalog_provider() {
    let r = store().registry;
    for provider in ["claudeAgent", "antigravity"] {
        r.ingest_discovered_models(provider, [("claude-fable-5-2", Capabilities::default())], now()).unwrap();
    }
    r.record_completion("claude", "claude-fable-5-2", None, now()).unwrap();
    let rows = r.list().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].probe_status, Status::Observed);
    assert_eq!(rows[0].efficiency_profile.sample_count, 0);
    assert_eq!(rows[1].probe_status, Status::Pending);
    r.record_completion("codex", ID, Some(&json!({"input_tokens": 10, "output_tokens": 3})), now()).unwrap();
    let row = r.list().unwrap().pop().unwrap();
    assert_eq!(row.probe_status, Status::Observed);
    assert_eq!(row.efficiency_profile.sample_count, 1);
    assert_eq!(row.efficiency_profile.cache_hit_rate, None);
    assert_eq!(row.efficiency_profile.ttft_ms_p50, None);
}

#[test]
fn discovery_is_idempotent_scoped_and_conservative() {
    let r = store().registry;
    assert_eq!(seed_astra(&r), 1);
    let path = r.dir.join(FILE);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(seed_astra(&r), 0);
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    let m = r.list().unwrap().remove(0);
    assert_eq!(m.family, "openai");
    assert_eq!(m.provenance, Provenance::InferredFromFamily);
    assert_eq!(m.probe_status, Status::Pending);
    assert_eq!(m.capabilities, Capabilities::default());
    assert!(m.efficiency_profile.recommended_roles.is_empty());
    assert_eq!(m.efficiency_profile.cache_hit_rate, None);
    for (id, f) in [
        ("qwen/qwen4", "qwen"),
        ("claude-new", "anthropic"),
        ("gemini-next", "google"),
    ] {
        assert_eq!(family("router", id), f)
    }
    r.ingest_discovered_models("router", [(ID, Capabilities::default())], now())
        .unwrap();
    assert_eq!(
        r.record_live_observation(ID, sample()).unwrap_err(),
        Error::Conflict
    );
    assert_eq!(r.summary(now()).unwrap()["pending_probes"], 2);
    assert_eq!(
        r.summary(now() + chrono::Duration::hours(RECENT_HOURS))
            .unwrap()["recently_discovered"],
        0
    );
}
#[test]
fn injected_probe_requires_evidence_and_refreshes_recommendations() {
    let mut s = store();
    seed_astra(&s.registry);
    s.registry.runner = None;
    request(&s, "POST", PROBE, SELECT, 503);
    assert_eq!(s.registry.list().unwrap()[0].probe_status, Status::Pending);
    s.registry = s.registry.with_runner(Arc::new(Runner(sample())));
    let first = request(&s, "POST", PROBE, "{}", 200);
    assert_eq!(first["probe_status"], "observed");
    assert_eq!(first["efficiency_profile"]["recommended_roles"], json!([]));
    for _ in 1..MIN_SAMPLES {
        request(&s, "POST", PROBE, SELECT, 200);
    }
    let p = &s.registry.list().unwrap()[0].efficiency_profile;
    assert_eq!(p.cache_hit_rate, Some(0.4));
    assert_eq!(p.output_to_input_ratio, Some(0.2));
    assert_eq!(p.ttft_ms_p50, Some(240));
    assert_eq!(p.first_pass_accept_rate, Some(1.0));
    assert!(p.recommended_roles.contains(&Role::Coding));
    assert!(p.recommended_roles.contains(&Role::Fast));
    assert_eq!(p.recommended_reasoning_effort, Some(Effort::Low));
    assert_eq!(p.recommended_compact_threshold_tokens, Some(8500));
    assert_eq!(
        p.recommended_cost_ratio_preset,
        Some(CostPreset::ApiPayPerToken)
    );
}
#[test]
fn budget_survives_restart_and_failures() {
    let mut obs = sample();
    obs.output_tokens = Some(MAX_PROBE_TOKENS);
    let r = store().registry.with_runner(Arc::new(Runner(obs)));
    seed_astra(&r);
    for _ in 0..MAX_PROBES_PER_HOUR {
        assert_eq!(r.probe(ID, None, now()).unwrap_err(), Error::Budget)
    }
    let restarted = ModelRegistry::new(&r.dir).with_runner(Arc::new(Runner(sample())));
    assert_eq!(restarted.probe(ID, None, now()).unwrap_err(), Error::Budget);
    assert_eq!(
        restarted.list().unwrap()[0].efficiency_profile.sample_count,
        0
    );
    restarted
        .probe(ID, None, now() + chrono::Duration::hours(1))
        .unwrap();
}
#[test]
fn pinned_edits_survive_live_updates_and_rediscovery() {
    let s = store();
    seed_astra(&s.registry);
    let path = format!("{ROOT}/{ID}");
    request(
        &s,
        "PUT",
        &path,
        r#"{"capabilities":{"supports_tools":false},"efficiency_profile":{"recommended_roles":["research"],"pinned_by_user":true}}"#,
        200,
    );
    for _ in 0..MIN_SAMPLES {
        s.registry.record_live_observation(ID, sample()).unwrap();
    }
    seed_astra(&s.registry);
    let m = s.registry.list().unwrap().remove(0);
    assert_eq!(m.capabilities.supports_tools, Some(false));
    assert_eq!(m.efficiency_profile.sample_count, MIN_SAMPLES);
    assert_eq!(m.efficiency_profile.recommended_roles, vec![Role::Research]);
    request(&s, "DELETE", &path, "", 409);
}
#[test]
fn crud_auth_validation_live_and_atomic_reload() {
    let s = store();
    let path = format!("{ROOT}/local");
    request(&s, "UNAUTH", ROOT, "", 401);
    for invalid in [
        r#"{"provider_id":"lab","model_id":"bad id"}"#,
        r#"{"provider_id":"lab","model_id":"local","efficiency_profile":{"sample_count":12}}"#,
        r#"{"provider_id":"lab","model_id":"local","capabilities":{"context_window_tokens":0}}"#,
        r#"{"provider_id":"lab","model_id":"x","model_id":"y"}"#,
    ] {
        request(&s, "POST", ROOT, invalid, 400);
    }
    let custom = r#"{"provider_id":"lab","model_id":"local","family":"my-family"}"#;
    let created = request(&s, "POST", ROOT, custom, 200);
    assert_eq!(created["source"], "user_custom");
    request(&s, "POST", ROOT, custom, 409);
    request(
        &s,
        "PUT",
        &path,
        r#"{"capabilities":{"supports_vision":true}}"#,
        200,
    );
    let reloaded = CustomProviderStore::new(s.state_dir());
    let data = request(&reloaded, "GET", ROOT, "", 200);
    assert_eq!(data["models"][0]["capabilities"]["supports_vision"], true);
    assert!(data["models"][0].get("samples").is_none());
    let live = request(&s, "GET", "/v1/live", "", 200);
    assert_eq!(
        live["model_registry"],
        json!({"total_models":1,"pending_probes":1,"recently_discovered":1})
    );
    request(&s, "DELETE", &path, "", 200);
    assert!(s.registry.list().unwrap().is_empty());
    request(&s, "DELETE", &path, "", 404);
}
#[test]
fn malformed_store_is_never_overwritten() {
    let s = store();
    let path = s.state_dir().join(FILE);
    let bad = br#"{"schema_version":99,"models":[],"attempts":[]}"#;
    std::fs::write(&path, bad).unwrap();
    request(&s, "GET", ROOT, "", 503);
    assert!(
        s.registry
            .ingest_discovered_models(PROVIDER, [(ID, Capabilities::default())], now())
            .is_err()
    );
    assert_eq!(std::fs::read(path).unwrap(), bad);
}
#[test]
fn rolling_window_expires_sparse_metrics() {
    let mut m = Model::new(PROVIDER, ID, now());
    m.observe(sample());
    for n in 1..=WINDOW {
        m.observe(Observation {
            ttft_ms: Some(n as u64),
            ..Default::default()
        })
    }
    let p = m.efficiency_profile;
    assert_eq!(p.sample_count, WINDOW);
    assert_eq!(p.cache_hit_rate, None);
    assert_eq!(p.output_to_input_ratio, None);
    assert_eq!(p.first_pass_accept_rate, None);
    assert_eq!(p.ttft_ms_p50, Some(WINDOW as u64 / 2));
    assert!(!p.recommended_roles.contains(&Role::Review));
    assert!(!Observation::default().valid());
}

#[test]
fn refresh_auto_profiles_once_but_cache_reads_do_not() {
    use crate::model_catalog_routes::{
        DiscoveredModel, ModelCatalogProbe, ProviderDiscovery, discover,
    };
    struct Catalog;
    impl ModelCatalogProbe for Catalog {
        fn providers(&self) -> Vec<String> {
            vec![PROVIDER.into()]
        }
        fn discover(&self, _: &str, refresh: bool) -> Option<ProviderDiscovery> {
            Some(ProviderDiscovery {
                fetched_at: now(),
                live: refresh,
                models: vec![DiscoveredModel {
                    sundowned: false, superseded_by: None,
                    capabilities: Default::default(),
                    option_keys: Vec::new(),
                    raw_observed_efforts: None,
                    id: ID.into(),
                    label: ID.into(),
                    supported_effort_levels: vec![],
                    tier: None,
                }],
            })
        }
    }
    let r = store().registry.with_runner(Arc::new(Runner(sample())));
    for (refresh, expected) in [(false, 0), (true, 1), (true, 1)] {
        assert_eq!(
            discover(&Catalog, refresh, b"", Some(&r), now()).status,
            200
        );
        assert_eq!(
            r.list().unwrap()[0].efficiency_profile.sample_count,
            expected
        );
    }
}
#[test]
fn evidence_is_required_and_unknown_billing_stays_unknown() {
    let r = store()
        .registry
        .with_runner(Arc::new(Runner(Observation::default())));
    seed_astra(&r);
    assert_eq!(r.probe(ID, None, now()).unwrap_err(), Error::Failed);
    assert_eq!(r.list().unwrap()[0].probe_status, Status::Pending);
    for (p, preset) in [
        ("codex_api", Some(CostPreset::ApiPayPerToken)),
        ("codex", Some(CostPreset::SubscriptionQuota)),
        ("router", None),
    ] {
        assert_eq!(
            Model::new(p, ID, now())
                .efficiency_profile
                .recommended_cost_ratio_preset,
            preset
        );
    }
}

#[test]
fn rejects_unsafe_ids() {
    for id in [
        "../x",
        "a/b",
        r"a\b",
        "%2e%2e%2f",
        "a%20b",
        "a..b",
        ".a",
        "-a",
        "a-",
        "a.",
        "_a",
        ":a",
        "é",
    ] {
        assert!(!valid_id(id), "{id}");
    }
    assert!(valid_id("a_b:1.0-test"));
}

#[test]
fn positional_requests_are_bad_requests() {
    let s = store();
    seed_astra(&s.registry);
    request(&s, "POST", ROOT, r#"["other","codex"]"#, 400);
    request(&s, "POST", PROBE, r#"["gpt-6.3-astra","codex"]"#, 400);
    request(&s, "PUT", &format!("{ROOT}/{ID}"), "[]", 400);
}

#[test]
fn noop_capability_edits_preserve_observations() {
    let s = store();
    seed_astra(&s.registry);
    s.registry.record_live_observation(ID, sample()).unwrap();
    let before = s.registry.list().unwrap().remove(0);
    assert_eq!(before.provenance, Provenance::Observed);
    for body in [
        r#"{"capabilities":{}}"#,
        r#"{"capabilities":{"supports_tools":true}}"#,
    ] {
        request(&s, "PUT", &format!("{ROOT}/{ID}"), body, 200);
        assert_eq!(json!(s.registry.list().unwrap()[0]), json!(before));
    }
}

#[test]
fn astra_discovery_to_bounded_profile() {
    let mut s = store();
    s.registry = s.registry.with_runner(Arc::new(Runner(sample())));
    assert_eq!(seed_astra(&s.registry), 1);
    let pending = s.registry.list().unwrap().remove(0);
    assert_eq!(pending.source, Source::AutoIngested);
    assert_eq!(pending.family, "openai");
    assert_eq!(pending.probe_status, Status::Pending);
    assert_eq!(pending.capabilities, Capabilities::default());
    assert!(pending.efficiency_profile.recommended_roles.is_empty());
    for n in 0..MIN_SAMPLES {
        let response = request(&s, "POST", PROBE, if n == 0 { "{}" } else { SELECT }, 200);
        if n + 1 < MIN_SAMPLES {
            assert_eq!(
                response["efficiency_profile"]["recommended_roles"],
                json!([])
            );
        }
    }
    let observed = s.registry.list().unwrap().remove(0);
    assert_eq!(observed.provenance, Provenance::Observed);
    assert_eq!(observed.probe_status, Status::Observed);
    assert_eq!(observed.capabilities, sample().capabilities);
    assert!(observed.efficiency_profile.recommended_roles.starts_with(&[
        Role::Review,
        Role::Coding,
        Role::Research
    ]));
}

#[test]
fn model_catalog_panel_scopes_tagged_model_edits_by_provider() {
    let store = store();
    for provider in ["ollama", "lab"] {
        let model = json!({"provider_id":provider,"model_id":"qwen4:latest"});
        request(&store, "POST", ROOT, &model.to_string(), 200);
    }
    let updated = request(
        &store,
        "PUT",
        &format!("{ROOT}/qwen4:latest?provider_id=ollama"),
        r#"{"family":"qwen","capabilities":{"supports_tools":true},"pinned_by_user":true}"#,
        200,
    );
    assert_eq!(updated["provider_id"], "ollama");
    assert_eq!(updated["capabilities"]["supports_tools"], true);
    let other = request(&store, "GET", &format!("{ROOT}?provider_id=lab"), "", 200);
    assert_eq!(other["models"].as_array().unwrap().len(), 1);
    assert!(other["models"][0]["capabilities"]["supports_tools"].is_null());
}

#[test]
fn production_catalog_probe_and_explicit_provider_dispatch() {
    use crate::web_host_routes::{PromptExecutor, ResolvedPromptRequest};
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let s = store();
    s.upsert(
        serde_json::from_value(json!({
            "id":"lab","display_name":"Lab","base_url":url,
            "kind":"openai_compatible","default_model":"tiny"
        }))
        .unwrap(),
        now(),
    )
    .unwrap();
    s.registry
        .ingest_discovered_models("lab", [("tiny", Capabilities::default())], now())
        .unwrap();
    let server = std::thread::spawn(move || {
        for (path, body) in [
            ("GET /v1/models ", r#"{"data":[{"id":"tiny"}]}"#),
            (
                "POST /v1/chat/completions ",
                concat!(
                    r#"{"choices":[{"message":{"content":"works"}}],"model":"tiny","#,
                    r#""usage":{"prompt_tokens":1200,"prompt_tokens_details":{"cached_tokens":1000}}}"#
                ),
            ),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0; 4096];
            let n = socket.read(&mut buf).unwrap();
            assert!(buf[..n].starts_with(path.as_bytes()));
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
    });
    let model = request(
        &s,
        "POST",
        "/v1/models/probe",
        r#"{"provider_id":"lab","model_id":"tiny"}"#,
        200,
    );
    assert_eq!(model["probe_status"], "observed");
    assert_eq!(model["efficiency_profile"]["sample_count"], 0);
    let target = crate::provider_ingest::runtime::candidate(s.state_dir(), "lab").unwrap();
    use fw_core::cache_warming::CacheTtl;
    let mut state = crate::toggles::ToggleState {
        maximize_usage: Some(serde_json::from_value(json!({
        "enabled":true, "modules":{"kickoff":false,"glidePath":false,"endBurn":false,"cacheBatch":true,"spillover":false},
        "cache_quote":{"provider":"lab","model":"tiny","next_turn_probability":0.9,"refresh_output_tokens":1,
            "input_usd_per_token":0.00001,"cache_read_usd_per_token":0.000001,"output_usd_per_token":0.00002}
    })).unwrap()),
        ..Default::default()
    };
    let monitor = crate::cache_advice::Monitor::default();
    assert!(
        monitor
            .tick(std::time::Instant::now(), || panic!("no observation"))
            .is_none()
    );
    let target = crate::provider_ingest::runtime::CustomPrompt {
        record: target,
        quote: crate::cache_advice::armed(&state).cloned(),
        monitor: Some(&monitor),
    };
    let output = target
        .execute(&ResolvedPromptRequest {
            prompt: "hello".into(),
            provider: "lab".into(),
            model: None,
            effort: None,
            project: None,
            attachments: vec![],
            history: vec![],
            prompt_id: None,
            permission_mode: None,
            agy_mode: Default::default(),
        })
        .unwrap();
    assert_eq!(output.reply, "works");
    let now = std::time::Instant::now();
    let due = now + CacheTtl::FiveMinutes.refresh_after();
    let advice = monitor.tick(due, || Some(state.clone())).unwrap();
    assert_eq!(advice["decision"], "warm");
    assert_eq!(advice["advisory_only"], true);
    assert!(advice["expected_net_savings_usd"].as_f64().unwrap() > 0.0);
    state.maximize_usage.as_mut().unwrap().enabled = false;
    assert!(monitor.tick(due, || Some(state)).is_none());
    assert!(monitor.tick(due, || panic!("disarmed")).is_none());
    server.join().unwrap();
}

#[test]
fn batch_keys_include_provider_and_merge_duplicate_discoveries() {
    let registry = store().registry;
    let caps = Capabilities { supports_tools: Some(true), ..Default::default() };
    let batch = [
        ("first", ID, Capabilities::default()),
        ("second", ID, Capabilities::default()),
        ("first", ID, caps),
    ];
    assert_eq!(registry.ingest_catalog(batch, now()).unwrap(), 2);
    let rows = registry.list().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row.capabilities.supports_tools, (row.provider_id == "first").then_some(true));
    }
}

#[test]
fn registry_reconciles_successors_only_within_each_instance() {
    let registry = store().registry;
    for provider in ["claudeAgent","other-instance"] {
        registry.ingest_discovered_models(provider,
            [("claude-opus-5-5",Capabilities::default())],now()).unwrap();
    }
    registry.ingest_discovered_models("claudeAgent",
        [("claude-opus-5-6",Capabilities::default())],now()).unwrap();
    for model in registry.list().unwrap() {
        let old = model.provider_id=="claudeAgent" && model.model_id=="claude-opus-5-5";
        assert_eq!(model.sundowned,old);
        assert_eq!(model.superseded_by.as_deref(),old.then_some("claude-opus-5-6"));
    }
}

#[test]
fn sundown_fields_are_served_but_never_saved() {
    let registry = store().registry;
    registry.ingest_discovered_models("claudeAgent",
        ["claude-opus-5-5","claude-opus-5-6"].map(|id| (id,Capabilities::default())),now()).unwrap();
    let path = registry.dir.join(FILE);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("sundowned") && !saved.contains("superseded_by"), "{saved}");
    let check = || {
        let views: Vec<_> = registry.list().unwrap().iter().map(Model::view).collect();
        assert_eq!(views[0]["sundowned"], true);
        assert_eq!(views[0]["superseded_by"], "claude-opus-5-6");
        assert_eq!(views[1]["sundowned"], false);
        assert!(views[1]["superseded_by"].is_null());
    };
    check();
    // A file written by an earlier 0.8.1 build has the keys. It loads, and the next save drops them.
    let mut old: Value = serde_json::from_str(&saved).unwrap();
    old["models"][0]["sundowned"] = json!(true);
    old["models"][0]["superseded_by"] = json!("claude-opus-5-6");
    std::fs::write(&path, old.to_string()).unwrap();
    check();
    registry.ingest_discovered_models("claudeAgent",[("claude-haiku-5-5",Capabilities::default())],now()).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("sundowned"));
}

#[test]
fn read_cache_avoids_reparsing_unchanged_file_and_detects_external_writes() {
    let r = store().registry;
    assert_eq!(seed_astra(&r), 1);
    let path = r.dir.join(FILE);
    invalidate_cached_doc(&path);

    let before_first = disk_parses_for(&path);
    let s1 = ModelRegistry::new(&r.dir).summary(now()).unwrap();
    assert_eq!(s1["total_models"], 1);
    let after_first = disk_parses_for(&path);
    assert_eq!(after_first, before_first + 1);

    // Repeated summary/list calls across fresh ModelRegistry instances must hit the cache.
    let s2 = ModelRegistry::new(&r.dir).summary(now()).unwrap();
    assert_eq!(s2, s1);
    assert_eq!(ModelRegistry::new(&r.dir).list().unwrap().len(), 1);
    assert_eq!(disk_parses_for(&path), after_first);

    // An external writer modifying model_registry.json invalidates the cache via mtime/size.
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut second_model = doc["models"][0].clone();
    second_model["model_id"] = json!("gpt-6.2-astra");
    doc["models"].as_array_mut().unwrap().push(second_model);
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();

    let s3 = ModelRegistry::new(&r.dir).summary(now()).unwrap();
    assert_eq!(s3["total_models"], 2);
    assert_eq!(disk_parses_for(&path), after_first + 1);

    // External deletion is also immediately reflected.
    std::fs::remove_file(&path).unwrap();
    assert!(ModelRegistry::new(&r.dir).list().unwrap().is_empty());
}

#[test]
fn read_cache_revalidates_equal_length_same_mtime_edit_after_ttl() {
    let r = store().registry;
    assert_eq!(seed_astra(&r), 1);
    let path = r.dir.join(FILE);
    invalidate_cached_doc(&path);

    let t0 = std::time::Instant::now();
    let reader = ModelRegistry::new(&r.dir);
    let initial = reader.load_cached_at(t0).unwrap();
    assert_eq!(initial.models[0].model_id, "gpt-6.3-astra");
    let parses_after_initial = disk_parses_for(&path);

    // Perform an equal-length external replacement and restore the exact original mtime.
    let orig_meta = std::fs::metadata(&path).unwrap();
    let orig_len = orig_meta.len();
    let orig_mtime = orig_meta.modified().unwrap();
    let orig_text = std::fs::read_to_string(&path).unwrap();
    let replaced_text = orig_text.replacen("gpt-6.3-astra", "gpt-6.4-astra", 1);
    assert_eq!(replaced_text.len() as u64, orig_len);
    std::fs::write(&path, replaced_text.as_bytes()).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(orig_mtime)
        .unwrap();
    let restored_meta = std::fs::metadata(&path).unwrap();
    assert_eq!(restored_meta.len(), orig_len);
    assert_eq!(restored_meta.modified().unwrap(), orig_mtime);

    // Before TTL expires, the matching (len, mtime) stamp serves the cached document.
    let before_ttl = reader
        .load_cached_at(t0 + std::time::Duration::from_secs(MODEL_REGISTRY_CACHE_TTL_SECS - 1))
        .unwrap();
    assert_eq!(before_ttl.models[0].model_id, "gpt-6.3-astra");
    assert_eq!(disk_parses_for(&path), parses_after_initial);

    // Once TTL expires, the cache revalidates from disk even with unchanged (len, mtime).
    let after_ttl = reader
        .load_cached_at(t0 + std::time::Duration::from_secs(MODEL_REGISTRY_CACHE_TTL_SECS))
        .unwrap();
    assert_eq!(after_ttl.models[0].model_id, "gpt-6.4-astra");
    assert_eq!(disk_parses_for(&path), parses_after_initial + 1);
}
