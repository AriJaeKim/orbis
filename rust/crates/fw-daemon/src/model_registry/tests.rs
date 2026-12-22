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

#[test]
fn claude_56_view_after_discovery() {
    let r = store().registry;
    r.ingest_discovered_models(
        "claudeAgent",
        [
            ("claude-opus-5-6", Capabilities::default()),
            ("claude-sonnet-5-6", Capabilities::default()),
        ],
        now(),
    )
    .unwrap();
    let rows = r.list().unwrap();
    assert_eq!(rows.len(), 2);
    for (row, expected_id, expected_label) in [
        (rows[0].view(), "claude-opus-5-6", "Claude Opus 5.6"),
        (rows[1].view(), "claude-sonnet-5-6", "Claude Sonnet 5.6"),
    ] {
        assert_eq!(row["model_id"], expected_id);
        assert_eq!(row["label"], expected_label);
        assert_eq!(
            row["supported_effort_levels"],
            json!(fw_core::direct_cli_runner::CLAUDE_56_EFFORTS)
        );
        assert_eq!(
            row["default_effort"],
            fw_core::direct_cli_runner::CLAUDE_56_DEFAULT
        );
        assert_eq!(row["option_key"], "effort");
        assert!(row.get("ultracode").is_none());
    }
}

#[test]
fn claude_56_view_respects_capability_restrictions_and_provider_scope() {
    let r = store().registry;
    r.ingest_discovered_models(
        "claudeAgent",
        [
            (
                "claude-opus-5-6",
                Capabilities {
                    supported_effort_levels: Some(vec![
                        "low".into(),
                        "medium".into(),
                        "high".into(),
                    ]),
                    ..Default::default()
                },
            ),
            (
                "claude-sonnet-5-6",
                Capabilities {
                    supports_reasoning_effort: Some(false),
                    ..Default::default()
                },
            ),
        ],
        now(),
    )
    .unwrap();
    r.ingest_discovered_models(
        "openrouter",
        [("claude-opus-5-6", Capabilities::default())],
        now(),
    )
    .unwrap();

    let rows = r.list().unwrap();
    let restricted = rows
        .iter()
        .find(|m| m.provider_id == "claudeAgent" && m.model_id == "claude-opus-5-6")
        .unwrap()
        .view();
    assert_eq!(
        restricted["supported_effort_levels"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(restricted["default_effort"], "medium");
    assert_eq!(restricted["option_key"], "effort");
    assert!(restricted.get("ultracode").is_none());

    let disabled = rows
        .iter()
        .find(|m| m.provider_id == "claudeAgent" && m.model_id == "claude-sonnet-5-6")
        .unwrap()
        .view();
    assert_eq!(disabled["label"], "Claude Sonnet 5.6");
    assert!(disabled.get("supported_effort_levels").is_none());
    assert!(disabled.get("option_key").is_none());
    assert!(disabled.get("ultracode").is_none());

    let third_party = rows
        .iter()
        .find(|m| m.provider_id == "openrouter" && m.model_id == "claude-opus-5-6")
        .unwrap()
        .view();
    assert!(third_party.get("supported_effort_levels").is_none());
    assert!(third_party.get("default_effort").is_none());
    assert!(third_party.get("option_key").is_none());
    assert!(third_party.get("ultracode").is_none());

    assert!(is_claude_provider("claudeAgent"));
    assert!(is_claude_provider("claudeAgent_2"));
    assert!(is_claude_provider("claude"));
    assert!(is_claude_provider("anthropic"));
    assert!(!is_claude_provider("claudeagent"));
    assert!(!is_claude_provider("claudeagent_proxy"));
    assert!(!is_claude_provider("claudeagent_spoof"));
}

#[test]
fn gemini_carbon_and_helium_respect_reasoning_disabled() {
    let r = store().registry;
    let disabled_caps = Capabilities {
        supports_reasoning_effort: Some(false),
        ..Default::default()
    };
    r.ingest_discovered_models(
        "antigravity",
        [
            ("gemini-4-carbon", disabled_caps.clone()),
            ("gemini-helium", disabled_caps.clone()),
        ],
        now(),
    )
    .unwrap();
    let rows = r.list().unwrap();
    for (id, expected_label) in [
        ("gemini-4-carbon", "Gemini 4 Carbon"),
        ("gemini-helium", "Gemini Helium"),
    ] {
        let view = rows
            .iter()
            .find(|m| m.model_id == id)
            .unwrap()
            .view();
        assert_eq!(view["label"], expected_label, "{id}");
        assert!(view.get("supported_effort_levels").is_none(), "{id}");
        assert!(view.get("default_effort").is_none(), "{id}");
        assert!(view.get("option_key").is_none(), "{id}");
        assert!(view["capabilities"].get("supported_effort_levels").is_none(), "{id}");

        let mut catalog_row = json!({
            "id": id,
            "supported_effort_levels": ["low", "high"],
            "default_effort": "high",
            "option_key": "thought_level",
        });
        apply_model_options("antigravity", id, &disabled_caps, &mut catalog_row);
        assert_eq!(catalog_row["label"], expected_label, "{id}");
        assert_eq!(catalog_row["supported_effort_levels"], json!([]), "{id}");
        assert!(catalog_row.get("default_effort").is_none(), "{id}");
        assert!(catalog_row.get("option_key").is_none(), "{id}");
    }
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
            status: &empty,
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
                    capabilities: Default::default(),
                    id: ID.into(),
                    label: ID.into(),
                    supported_effort_levels: vec![],
                    tier: None,
                    supports_reasoning_effort: None,
                    inferred_effort_defaults: false,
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
fn rediscovery_narrows_unpinned_capabilities_and_preserves_pinned() {
    let s = store();
    let r = &s.registry;
    let full_efforts: Vec<String> = fw_core::direct_cli_runner::CLAUDE_56_EFFORTS
        .into_iter()
        .map(str::to_owned)
        .collect();
    r.ingest_discovered_models(
        "claudeAgent_2",
        [
            (
                "claude-opus-5-6",
                Capabilities {
                    supports_tools: Some(true),
                    supports_reasoning_effort: Some(true),
                    supported_effort_levels: Some(full_efforts.clone()),
                    ..Default::default()
                },
            ),
            (
                "claude-sonnet-5-6",
                Capabilities {
                    supports_tools: Some(true),
                    supports_reasoning_effort: Some(true),
                    supported_effort_levels: Some(full_efforts.clone()),
                    ..Default::default()
                },
            ),
        ],
        now(),
    )
    .unwrap();
    // Seed a third model and pin it via PUT so rediscovery must not overwrite it.
    r.ingest_discovered_models(
        "claudeAgent",
        [(
            "claude-opus-5-6",
            Capabilities {
                supports_reasoning_effort: Some(true),
                supported_effort_levels: Some(full_efforts.clone()),
                ..Default::default()
            },
        )],
        now(),
    )
    .unwrap();
    request(
        &s,
        "PUT",
        &format!("{ROOT}/claude-opus-5-6?provider_id=claudeAgent"),
        r#"{"pinned_by_user":true}"#,
        200,
    );

    // Rediscover with narrowed effort list on opus, disabled reasoning on sonnet, and disabled on pinned.
    r.ingest_discovered_models(
        "claudeAgent_2",
        [
            (
                "claude-opus-5-6",
                Capabilities {
                    supports_reasoning_effort: Some(true),
                    supported_effort_levels: Some(vec!["low".into(), "medium".into(), "high".into()]),
                    ..Default::default()
                },
            ),
            (
                "claude-sonnet-5-6",
                Capabilities {
                    supports_reasoning_effort: Some(false),
                    supported_effort_levels: Some(vec!["high".into()]),
                    ..Default::default()
                },
            ),
        ],
        now(),
    )
    .unwrap();
    r.ingest_discovered_models(
        "claudeAgent",
        [(
            "claude-opus-5-6",
            Capabilities {
                supports_reasoning_effort: Some(false),
                ..Default::default()
            },
        )],
        now(),
    )
    .unwrap();

    let rows = r.list().unwrap();
    let opus = rows
        .iter()
        .find(|m| m.provider_id == "claudeAgent_2" && m.model_id == "claude-opus-5-6")
        .unwrap();
    assert_eq!(opus.capabilities.supports_tools, Some(true));
    assert_eq!(
        opus.capabilities.supported_effort_levels,
        Some(vec!["low".into(), "medium".into(), "high".into()])
    );
    let opus_view = opus.view();
    assert_eq!(opus_view["label"], "Claude Opus 5.6");
    assert_eq!(
        opus_view["supported_effort_levels"],
        json!(["low", "medium", "high"])
    );

    let sonnet = rows
        .iter()
        .find(|m| m.provider_id == "claudeAgent_2" && m.model_id == "claude-sonnet-5-6")
        .unwrap();
    assert_eq!(sonnet.capabilities.supports_tools, Some(true));
    assert_eq!(sonnet.capabilities.supports_reasoning_effort, Some(false));
    assert_eq!(sonnet.capabilities.supported_effort_levels, None);
    let sonnet_view = sonnet.view();
    assert_eq!(sonnet_view["label"], "Claude Sonnet 5.6");
    assert!(sonnet_view.get("supported_effort_levels").is_none());
    assert!(sonnet_view.get("option_key").is_none());
    assert!(sonnet_view.get("ultracode").is_none());
    assert!(sonnet_view["capabilities"].get("supported_effort_levels").is_none());

    let pinned = rows
        .iter()
        .find(|m| m.provider_id == "claudeAgent" && m.model_id == "claude-opus-5-6")
        .unwrap();
    assert!(pinned.efficiency_profile.pinned_by_user);
    assert_eq!(pinned.capabilities.supports_reasoning_effort, Some(true));
    assert_eq!(pinned.capabilities.supported_effort_levels, Some(full_efforts));

    assert!(is_claude_provider("claudeAgent_2"));
    assert!(is_claude_provider("claudeAgent_work"));
    assert!(!is_claude_provider("claudeagent_work"));
    assert!(!is_claude_provider("claudeAgent_"));
    assert!(!is_claude_provider("openrouter"));
}

#[test]
fn catalog_only_probe_narrows_capabilities_and_refreshes_recommendations() {
    #[derive(Debug)]
    struct CatalogOnlyRunner(Capabilities);
    impl ModelProbeRunner for CatalogOnlyRunner {
        fn catalog_only(&self) -> bool {
            true
        }
        fn run(&self, _p: &str, _id: &str, _b: Budget) -> Result<Observation> {
            Ok(Observation {
                input_tokens: Some(0),
                output_tokens: Some(0),
                capabilities: self.0.clone(),
                ..Default::default()
            })
        }
    }

    let r = store().registry.with_runner(Arc::new(CatalogOnlyRunner(Capabilities {
        context_window_tokens: Some(4_000),
        supports_tools: Some(false),
        supports_reasoning_effort: Some(false),
        ..Default::default()
    })));
    seed_astra(&r);
    for _ in 0..MIN_SAMPLES {
        r.record_live_observation(ID, sample()).unwrap();
    }
    let before = r.list().unwrap().remove(0);
    assert_eq!(before.efficiency_profile.recommended_compact_threshold_tokens, Some(8_500));
    assert_eq!(before.efficiency_profile.recommended_reasoning_effort, Some(Effort::Low));
    assert!(before.efficiency_profile.recommended_roles.contains(&Role::Coding));

    let after = r.probe(ID, Some(PROVIDER), now()).unwrap();
    assert_eq!(after.capabilities.context_window_tokens, Some(4_000));
    assert_eq!(after.capabilities.supports_reasoning_effort, Some(false));
    assert_eq!(after.efficiency_profile.recommended_compact_threshold_tokens, Some(3_400));
    assert_eq!(after.efficiency_profile.recommended_reasoning_effort, None);
    assert!(!after.efficiency_profile.recommended_roles.contains(&Role::Coding));
}

#[test]
fn put_disabling_reasoning_clears_persisted_effort_levels_and_validates_lines() {
    let s = store();
    s.registry
        .ingest_discovered_models(
            "claudeAgent",
            [(
                "claude-opus-5-6",
                Capabilities {
                    supports_reasoning_effort: Some(true),
                    supported_effort_levels: Some(vec!["low".into(), "medium".into(), "high".into()]),
                    ..Default::default()
                },
            )],
            now(),
        )
        .unwrap();
    let path = format!("{ROOT}/claude-opus-5-6?provider_id=claudeAgent");
    request(&s, "PUT", &path, r#"{"capabilities":{"supports_reasoning_effort":false}}"#, 200);
    assert_eq!(s.registry.list().unwrap()[0].capabilities.supported_effort_levels, None);
    request(&s, "PUT", &path, r#"{"capabilities":{"supports_reasoning_effort":true}}"#, 200);
    assert_eq!(s.registry.list().unwrap()[0].capabilities.supported_effort_levels, None);

    // Empty supported_effort_levels must be rejected with HTTP 400 (disable reasoning with supports_reasoning_effort: false).
    let empty_caps = Capabilities {
        supported_effort_levels: Some(vec![]),
        ..Default::default()
    };
    assert!(!empty_caps.valid());
    request(&s, "PUT", &path, r#"{"capabilities":{"supported_effort_levels":[]}}"#, 400);
    request(
        &s,
        "PUT",
        &path,
        r#"{"capabilities":{"supports_reasoning_effort":false,"supported_effort_levels":[]}}"#,
        400,
    );
    request(
        &s,
        "POST",
        ROOT,
        r#"{"provider_id":"claudeAgent","model_id":"claude-sonnet-5-6","capabilities":{"supported_effort_levels":[]}}"#,
        400,
    );

    for bad in ["", " high", "high ", "high\n", "high\u{0007}", "high\u{2028}", "high\u{2029}"] {
        let caps = Capabilities {
            supported_effort_levels: Some(vec![bad.into()]),
            ..Default::default()
        };
        assert!(!caps.valid(), "expected invalid effort level: {bad:?}");
        let body = json!({"capabilities": {"supported_effort_levels": [bad]}}).to_string();
        request(&s, "PUT", &path, &body, 400);
    }
    let valid_caps = Capabilities {
        supported_effort_levels: Some(vec!["low".into(), "ultrathink".into()]),
        ..Default::default()
    };
    assert!(valid_caps.valid());
}
