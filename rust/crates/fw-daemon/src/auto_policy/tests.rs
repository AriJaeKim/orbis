#[cfg(feature = "onnx-decision")]
mod calibration;

    use super::*;
    use crate::{
        http::{BearerToken, LoopbackServer, Snapshot, route_with_auto_policy},
        storage::tests::{RedirectFixture, TempDir, temp_root},
    };
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::{Duration, Instant},
    };

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn snap_values() -> (serde_json::Value, serde_json::Value) {
        (json!({"snapshot_at": "2026-12-09T00:00:00Z"}), json!({}))
    }

    fn send_loopback(
        addr: std::net::SocketAddr,
        server: &LoopbackServer,
        snap: &Snapshot,
        raw: &[u8],
    ) -> String {
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        client.write_all(raw).unwrap();
        client.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !server.serve_one(snap).unwrap() {
            assert!(Instant::now() < deadline, "server did not accept request");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut buf = String::new();
        client.read_to_string(&mut buf).unwrap();
        buf
    }

    fn auth_hdr() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn json_hdr(len: usize) -> String {
        format!(
            "Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {len}\r\n"
        )
    }

    fn req_bytes(method: &str, path: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n")
            .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn body_json(resp: &Response) -> serde_json::Value {
        serde_json::from_slice(&resp.body).expect("response body is json")
    }

    pub(crate) fn post_classify(store: &AutoPolicyStore, payload: &[u8]) -> Response {
        let (status, providers) = snap_values();
        route_with_auto_policy(
            &req_bytes("POST", AUTO_CLASSIFY_PATH, &json_hdr(payload.len()), payload),
            &Snapshot {
                status: &status,
                providers: &providers,
            },
            Some(store),
            Some(&BearerToken::new(TOKEN).unwrap()),
            Utc::now(),
        )
    }

    #[test]
    fn denial_breaker_trips_at_the_threshold_and_only_resets_explicitly() {
        let mut breaker = ConsecutiveDenialBreaker::default();
        for _ in 0..MAX_CONSECUTIVE_DENIALS {
            assert!(breaker.check("session", "actor").is_ok());
            breaker.record_denial("session", "actor");
        }
        assert_eq!(
            breaker.check("session", "actor"),
            Err((409, "consecutive_denial_breaker_tripped")),
        );
        assert!(breaker.check("another-session", "actor").is_ok());
        assert!(breaker.check("session", "another-actor").is_ok());
        // An explicit session reset clears all actor entries for that session.
        breaker.record_denial("session", "another-actor");
        breaker.reset_session("session");
        assert!(breaker.streaks.is_empty());
    }

    #[test]
    fn denial_breaker_evicts_untripped_streaks_but_latches_tripped_entries() {
        let mut breaker = ConsecutiveDenialBreaker::default();
        for _ in 0..MAX_CONSECUTIVE_DENIALS {
            breaker.record_denial("latched", "actor");
        }
        for n in 0..MAX_TRACKED_DENIAL_SESSIONS {
            breaker.record_denial(&format!("session-{n}"), "actor");
        }
        assert_eq!(breaker.streaks.len(), MAX_TRACKED_DENIAL_SESSIONS);
        assert!(breaker.index("session-0", "actor").is_none());
        assert!(breaker.check("latched", "actor").is_err());

        for n in 1..MAX_TRACKED_DENIAL_SESSIONS {
            for _ in 1..MAX_CONSECUTIVE_DENIALS {
                breaker.record_denial(&format!("session-{n}"), "actor");
            }
        }
        assert_eq!(
            breaker.check("untracked", "actor"),
            Err((503, "consecutive_denial_breaker_at_capacity")),
        );
        breaker.reset_session("latched");
        assert!(breaker.check("untracked", "actor").is_ok());
    }

    #[test]
    fn managed_confirmation_is_durable_deduplicated_and_fails_closed() {
        use crate::approval_inbox::ApprovalInboxStore;
        let root = temp_root("auto-confirm");
        let store = AutoPolicyStore::new(&root);
        let inbox = ApprovalInboxStore::new(&root);
        let risky = "Review authentication with confidential context";
        let request = || store.authorize_auto_delegate("thread", risky, None, || Ok(()));
        assert!(store.authorize_auto_delegate("thread", "Adjust the palette", None, || Ok(())).is_ok());
        assert!(!inbox.path().exists());
        for _ in 0..2 {
            assert_eq!(request(), Err((409, "auto_delegate_requires_confirmation")));
        }
        let pending = ApprovalInboxStore::new(&root).list_pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].summary.contains("thread"));
        assert!(!std::fs::read_to_string(inbox.path()).unwrap().contains("confidential"));
        std::fs::write(inbox.path(), "{bad").unwrap();
        assert_eq!(request(), Err((503, "approval_inbox_unavailable")));
        assert_eq!(std::fs::read_to_string(inbox.path()).unwrap(), "{bad");
    }

    #[test]
    fn auto_policy_allow_resets_streak_and_policy_reload_preserves_launch_security() {
        const SESSION: &str = "thread";
        const RISKY: &str = "Review the authentication migration";
        const ALLOWED: &str = "Adjust the palette";
        let root = temp_root("frozen-auto-policy");
        let store = AutoPolicyStore::new(&root);
        let flags = store.frozen_security_flags();
        assert!(flags.enforce_grants());
        assert!(flags.forbid_unsafe_auto_approve());
        assert_eq!(flags.max_runtime_mode(), PermissionMode::Supervised);

        for _ in 1..MAX_CONSECUTIVE_DENIALS {
            assert_eq!(
                store.authorize_auto_delegate(SESSION, RISKY, None, || Ok(())),
                Err((409, "auto_delegate_requires_confirmation"))
            );
        }
        assert!(
            store
                .authorize_auto_delegate(SESSION, ALLOWED, None, || Ok(()))
                .is_ok()
        );

        let mut reloaded = AutoPolicy::default();
        reloaded
            .high_risk_rules
            .retain(|rule| rule.action != RiskAction::EscalateAndConfirm);
        std::fs::write(store.policy_path(), serde_json::to_vec(&reloaded).unwrap()).unwrap();
        assert!(
            !store
                .load()
                .unwrap()
                .classify_prompt(RISKY, &[])
                .requires_action_confirmation
        );
        for _ in 0..MAX_CONSECUTIVE_DENIALS {
            assert_eq!(
                store.authorize_auto_delegate(SESSION, RISKY, None, || Ok(())),
                Err((409, "auto_delegate_requires_confirmation"))
            );
        }
        assert_eq!(
            store.authorize_auto_delegate(SESSION, ALLOWED, None, || Ok(())),
            Err((409, "consecutive_denial_breaker_tripped"))
        );
        assert_eq!(
            store.frozen_security_flags().max_runtime_mode(),
            PermissionMode::Supervised
        );

        store.release_session_denials(SESSION);
        assert!(
            store
                .authorize_auto_delegate(SESSION, ALLOWED, None, || Ok(()))
                .is_ok()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disabled_auto_delegate_does_not_increment_the_breaker() {
        let root = temp_root("off-auto-policy");
        let store = AutoPolicyStore::new(&root);
        let mut policy = AutoPolicy {
            auto_delegate_mode: AutoDelegateMode::Off,
            ..AutoPolicy::default()
        };
        std::fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();

        for _ in 0..=MAX_CONSECUTIVE_DENIALS {
            assert_eq!(
                store.authorize_auto_delegate("session", "Review authentication", None, || Ok(())),
                Err((409, "auto_delegate_disabled"))
            );
        }
        policy.auto_delegate_mode = AutoDelegateMode::Smart;
        std::fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();
        assert!(
            store
                .authorize_auto_delegate("session", "Adjust the palette", None, || Ok(()))
                .is_ok()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn weakened_launch_policy_cannot_remove_default_confirmation_rules() {
        let root = temp_root("weakened-launch-policy");
        let mut launch = AutoPolicy::default();
        let rule = launch
            .high_risk_rules
            .iter_mut()
            .find(|rule| rule.id == "coder_auth")
            .unwrap();
        rule.patterns = vec!["launch_only_risk".into()];
        launch
            .high_risk_rules
            .retain(|rule| rule.id == "coder_auth");
        std::fs::write(
            root.join(AUTO_POLICY_FILE_NAME),
            serde_json::to_vec(&launch).unwrap(),
        )
        .unwrap();
        let store = AutoPolicyStore::new(&root);
        let prompt = "Review the authentication migration";
        assert!(
            !store
                .load()
                .unwrap()
                .classify_prompt(prompt, &[])
                .requires_action_confirmation
        );
        assert_eq!(
            store.authorize_auto_delegate("session", prompt, None, || Ok(())),
            Err((409, "auto_delegate_requires_confirmation"))
        );
        std::fs::write(
            store.policy_path(),
            serde_json::to_vec(&AutoPolicy::default()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.authorize_auto_delegate("session", "Review launch_only_risk", None, || Ok(())),
            Err((409, "auto_delegate_requires_confirmation"))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn releasing_a_session_frees_latched_capacity_without_resetting_others() {
        let root = temp_root("release-denial-session");
        let store = AutoPolicyStore::new(&root);
        {
            let mut breaker = store.breaker.lock().unwrap();
            for n in 0..MAX_TRACKED_DENIAL_SESSIONS {
                for _ in 0..MAX_CONSECUTIVE_DENIALS {
                    breaker.record_denial(&format!("session-{n}"), AUTO_DELEGATE_ACTOR);
                }
            }
        }
        let authorize =
            |session| store.authorize_auto_delegate(session, "Adjust the palette", None, || Ok(()));
        assert_eq!(
            authorize("new"),
            Err((503, "consecutive_denial_breaker_at_capacity"))
        );
        store.release_session_denials("session-0");
        assert!(authorize("new").is_ok());
        assert_eq!(
            authorize("session-1"),
            Err((409, "consecutive_denial_breaker_tripped"))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn classify_coder_and_non_coder_high_risk_vs_normal_prompts() {
        let policy = AutoPolicy::default();

        // Coder high-risk: auth / secrets / touched_paths
        let coder_auth = policy.classify_prompt(
            "Update the JWT auth middleware",
            &["src/auth/login.rs".into()],
        );
        assert_eq!(coder_auth.risk_level, RiskLevel::High);
        assert!(coder_auth.requires_action_confirmation);
        assert!(coder_auth.matched_rules.contains(&"coder_auth".to_owned()));
        assert_eq!(coder_auth.suggested_category, CATEGORY_HIGH_RISK_SENSITIVE);

        let coder_secrets = policy.classify_prompt(
            "Rotate the signing_key in .env before release",
            &[],
        );
        assert_eq!(coder_secrets.risk_level, RiskLevel::High);
        assert!(coder_secrets.requires_action_confirmation);
        assert!(coder_secrets.matched_rules.contains(&"coder_secrets".to_owned()));
        assert!(coder_secrets.matched_rules.contains(&"coder_release".to_owned()));

        // Non-coder high-risk: financial, external send, destructive delete
        let financial = policy.classify_prompt("Prepare quarterly taxes and stripe invoice", &[]);
        assert_eq!(financial.risk_level, RiskLevel::High);
        assert!(financial.requires_action_confirmation);
        assert!(financial.matched_rules.contains(&"non_coder_financial".to_owned()));
        assert_eq!(financial.suggested_category, CATEGORY_HIGH_RISK_SENSITIVE);

        let external_send = policy.classify_prompt("Draft and send email to all customers", &[]);
        assert_eq!(external_send.risk_level, RiskLevel::High);
        assert!(external_send.requires_action_confirmation);
        assert!(
            external_send
                .matched_rules
                .contains(&"non_coder_external_comms".to_owned())
        );

        let destructive_del =
            policy.classify_prompt("Please permanently delete all backup buckets", &[]);
        assert_eq!(destructive_del.risk_level, RiskLevel::High);
        assert!(destructive_del.requires_action_confirmation);
        assert!(
            destructive_del
                .matched_rules
                .contains(&"non_coder_irreversible_delete".to_owned())
        );

        // Normal prompts (including word-boundary sanity: "syntax" must not match "tax")
        let normal_code =
            policy.classify_prompt("Fix syntax error in parser", &["src/parser.rs".into()]);
        assert_eq!(normal_code.risk_level, RiskLevel::Normal);
        assert!(!normal_code.requires_action_confirmation);
        assert!(normal_code.matched_rules.is_empty());
        assert_eq!(normal_code.suggested_category, CATEGORY_CODING_REFACTORING);

        let normal_test = policy.classify_prompt("Run unit test coverage for parser", &[]);
        assert_eq!(normal_test.risk_level, RiskLevel::Normal);
        assert!(!normal_test.requires_action_confirmation);
        assert_eq!(normal_test.suggested_category, CATEGORY_TESTING_VERIFICATION);

        let normal_chat = policy.classify_prompt("Hello, what can you help with today?", &[]);
        assert_eq!(normal_chat.risk_level, RiskLevel::Normal);
        assert_eq!(normal_chat.suggested_category, CATEGORY_GENERAL_CHAT);
    }

    #[test]
    fn custom_rule_and_custom_category_persistence_roundtrip() {
        let dir = temp_root("auto-policy-roundtrip");
        let store = AutoPolicyStore::new(&dir);

        let initial = store.load().expect("default load");
        assert_eq!(initial.categories.len(), 7);
        assert!(initial.eval_on_add_provider);
        assert!(initial.auto_adjust_capabilities);
        assert_eq!(initial.resource_guards, ResourceGuards::default());

        let mut rules = initial.high_risk_rules.clone();
        rules.push(HighRiskRule {
            id: "custom_hardware_flash".into(),
            domain: RiskDomain::Custom,
            label: "Hardware Firmware Flash".into(),
            patterns: vec!["flash firmware".into(), "eeprom".into()],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        });

        let mut categories = initial.categories.clone();
        categories.push(TaskCategory {
            id: "firmware_ops".into(),
            label: "Firmware Ops".into(),
            classifier_label: Some("Flash or update device firmware".into()),
            allowed_providers: vec!["cloud".into(), "local".into()],
            custom: true,
        });

        let updated = store
            .replace(
                AutoPolicyUpdate {
                    schema_version: Some(AUTO_POLICY_SCHEMA_VERSION),
                    high_risk_rules: rules,
                    categories,
                    resource_guards: ResourceGuards {
                        max_ram_pct: 85.0,
                        min_disk_free_gb: 40.0,
                        max_open_prs_per_repo: 6,
                        max_concurrent_local_requests: 2,
                    },
                    eval_on_add_provider: false,
                    auto_adjust_capabilities: true,
                    auto_delegate_mode: AutoDelegateMode::FullFleet,
                    peer_roles: BTreeMap::from([("worker-1".into(), PeerRole::FullWorker)]),
                    auto_route_to_backlog: false,
                    updated_at_ms: None,
                },
                1_700_000_000_123,
            )
            .expect("replace succeeds");

        assert_eq!(updated.updated_at_ms, 1_700_000_000_123);
        assert!(!updated.eval_on_add_provider);

        let reloaded = AutoPolicyStore::new(&dir).load().expect("reload succeeds");
        assert_eq!(reloaded, updated);
        assert!(
            reloaded
                .high_risk_rules
                .iter()
                .any(|r| r.id == "custom_hardware_flash" && r.domain == RiskDomain::Custom)
        );
        assert!(
            reloaded
                .categories
                .iter()
                .any(|c| c.id == "firmware_ops" && c.custom)
        );

        let classified = AutoPolicyStore::new(&dir)
            .classify(&ClassifyPromptRequest {
                prompt: "Flash firmware to EEPROM".into(),
                touched_paths: vec![],
            })
            .expect("classify succeeds");
        assert_eq!(classified.risk_level, RiskLevel::High);
        assert!(
            classified
                .matched_rules
                .contains(&"custom_hardware_flash".to_owned())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn builtin_ambiguous_words_match_whole_words_and_skip_engineering_contracts() {
        let policy = AutoPolicy::default();
        for prompt in ["Inspect TokenStore.rs", "tokenCache", "APITokenStore"] {
            let result = policy.classify_risk_text(prompt, prompt, &[]);
            assert_eq!(result.risk_level, RiskLevel::High, "{prompt}");
            assert!(result.matched_rules.iter().any(|id| id == "coder_secrets"));
        }
        // Saved policies and defaults both still list the bare words.
        for word in ["ach", "contract", "patient"] {
            assert!(policy.high_risk_rules.iter().any(|r| r.patterns.iter().any(|p| p == word)));
        }
        let risk = |prompt: &str| policy.classify_risk_text(prompt, prompt, &[]).risk_level;
        for prompt in [
            "Train a tokenizer", "Inspect tokenization", "TokenizerCache", "contractor schedule", "achieve the goal", "Reach each cache", "Document the API contract",
            "contract tests for the parser", "impatient record player",
            "design contracts between modules", "document the type contract",
            "change the interface contract", "version the data contract",
        ] {
            assert_eq!(risk(prompt), RiskLevel::Normal, "{prompt}");
        }
        for prompt in [
            "ACH transfer", "Send two ACH payments", "sign contract", "Sign the contract today",
            "review our legal contracts", "patient record", "Export the patient's records",
            "open patient_data.csv", "Set up ACH for vendor payouts", "export the patient list",
            "review the lease contract", "legal contract", "review the contract",
            "sign the service contract", "Renew the service contract",
            "Approve the service contract for signature", "cancel our service contract",
            "compare the API contract with the vendor contract",
            // Other rules keep prefix matching.
            "rotate access_token", "rotate the tokens", "session handling", "update the updater", "install it", "release it",
        ] {
            assert_eq!(risk(prompt), RiskLevel::High, "{prompt}");
        }
    }

    #[test]
    fn custom_rules_keep_prefix_matching_for_ambiguous_words() {
        let policy = AutoPolicy {
            high_risk_rules: vec![HighRiskRule {
                id: "custom_words".into(),
                domain: RiskDomain::Custom,
                label: "Custom words".into(),
                patterns: vec!["ach".into(), "contract".into(), "patient".into(), "token".into()],
                enabled: true,
                action: RiskAction::default(),
            }],
            ..AutoPolicy::default()
        };
        for prompt in ["Train a tokenizer", "contractor schedule", "achieve the goal", "Document the API contract", "wait patiently"] {
            let risk = policy.classify_risk_text(prompt, prompt, &[]).risk_level;
            assert_eq!(risk, RiskLevel::High, "{prompt}");
        }
    }

#[test]
fn domain_matches_whole_segments_and_ignores_risk_context() {
    let policy = AutoPolicy::default();
    for (prompt, path, domain) in [
        ("A fragment in the build score", "guides/mydocs.md5", "none"),
        ("Check policy engine limits", "src/policy/limits.rs", "none"),
        ("Inspect the game engine", r"src\BEVY\renderer.rs", "game_engine"),
        ("Review this", "crates/fw-ml-onnx/src/lib.rs", "ml_rag"),
        ("Read this", "docs/guide.md", "docs"),
        ("Read this", ".github/workflows/check.yml", "infra_core"),
        ("Fix it", "desktop/src/button.tsx", "ui"),
    ] {
        let c = policy.classify_for_dispatch(None, prompt, "secret RAG note", &[path.into()]);
        assert_eq!(json!(c.response.domain), domain, "{prompt}");
        assert_eq!(c.fallback_reason, Some("high_risk_policy"));
    }
}

#[cfg(feature = "onnx-decision")]
#[test]
fn sensitive_category_fallback_never_loads_model() {
    let root = RedirectFixture::new("sensitive-only");
    let store = AutoPolicyStore::new(&root.target);
    let mut policy = AutoPolicy::default();
    policy.categories.retain(|c| c.id == CATEGORY_HIGH_RISK_SENSITIVE);
    let c = policy.classify_for_auto(Some(&store), "hello", &[]);
    assert_eq!(c.fallback_reason, Some("high_risk_policy"));
    assert!(store.model.get().is_none());
}

include!("resource_guard_tests.rs");
