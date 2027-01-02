    use super::*;
    use crate::http::{BearerToken, route_with_live_services};
    use std::sync::Arc;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn auth_hdr() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn http_post(target: &str, body: &[u8], extra_hdrs: &str) -> Vec<u8> {
        format!(
            "POST {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_hdrs}\r\n",
            body.len()
        )
        .into_bytes()
        .into_iter()
        .chain(body.iter().copied())
        .collect()
    }

    fn http_get(target: &str, extra_hdrs: &str) -> Vec<u8> {
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra_hdrs}\r\n").into_bytes()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fw-export-import-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bounded_export_omits_partial_utf8_at_either_edge() {
        let dir = crate::storage::tests::TempDir::new("export-utf8");
        let path = dir.path().join("notes.md");
        let cfg = ExportImportConfig::default();
        let mut ctr = ExportCounter::default();
        for ch in ['é', '界', '🙂'] {
            std::fs::write(&path, format!("a{ch}b")).unwrap();
            for cap in 2..=ch.len_utf8() {
                let head = read_text_bounded(&path, cap, false, &cfg, &mut ctr).unwrap();
                let tail = read_text_bounded(&path, cap, true, &cfg, &mut ctr).unwrap();
                assert_eq!(head, "a\n[... truncated ...]");
                assert_eq!(tail, "[... head truncated ...]\nb");
            }
        }
    }

    #[test]
    fn routes_require_auth_post_method_and_no_query() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        for path in [
            EXPORT_CONFIGS_MD_PATH,
            EXPORT_INFO_PATH,
            IMPORT_SERVICE_PATH,
        ] {
            let unauth =
                route_with_live_services(&http_post(path, b"{}", ""), &snap, None, Some(&token), Utc::now());
            assert_eq!(unauth.status, 401, "path={path}");

            let get_resp = route_with_live_services(
                &http_get(path, &auth_hdr()),
                &snap,
                None,
                Some(&token),
                Utc::now(),
            );
            assert_eq!(get_resp.status, 405, "path={path}");

            let query_resp = route_with_live_services(
                &http_post(&format!("{path}?x=1"), b"{}", &auth_hdr()),
                &snap,
                None,
                Some(&token),
                Utc::now(),
            );
            assert_eq!(query_resp.status, 400, "path={path}");
        }
    }

    #[test]
    fn export_configs_md_renders_sections_redacts_secrets_and_filters_board() {
        let root = temp_dir("configs-md");
        let skills_dir = root.join("skills");
        std::fs::create_dir_all(skills_dir.join("deploy")).unwrap();
        std::fs::write(
            skills_dir.join("deploy/SKILL.md"),
            "Use token=supersecret12345 and host dev-host.tailnet-demo.ts.net\n```sh\necho hi\n```\n",
        )
        .unwrap();

        let cfg = ExportImportConfig {
            skills_dir: Some(skills_dir),
            hook_modules: vec![(
                "Guard".into(),
                "guard".into(),
                true,
                "Blocks unsafe paths".into(),
            )],
            ..Default::default()
        };
        let services = LiveServices::new().with_export_import(Arc::new(cfg));
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        let body = json!({
            "sections": ["board_settings", "skills", "hooks"],
            "board": {
                "browser": {
                    "fw_live_prefs": r#"{"theme":"glass","api_key":"sk-abcdef1234567890"}"#,
                    "evil_key": "ignored"
                }
            }
        });
        {
            let path = EXPORT_CONFIGS_MD_PATH;
            let resp = route_with_live_services(
                &http_post(path, body.to_string().as_bytes(), &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(resp.status, 200, "path={path}");
            let payload: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(payload["ok"], true);
            assert_eq!(payload["mime"], "text/markdown");
            // Canonical section ordering preserved.
            assert_eq!(
                payload["sections"],
                json!(["skills", "hooks", "board_settings"])
            );
            let md = payload["content"].as_str().unwrap();
            assert!(md.contains("## Skills"));
            assert!(md.contains("````markdown")); // dynamic fence avoids inner ```
            assert!(!md.contains("supersecret12345"));
            assert!(!md.contains("dev-host.tailnet-demo.ts.net"));
            assert!(!md.contains("sk-abcdef1234567890"));
            assert!(md.contains("[redacted]"));
            assert!(md.contains("fw-board-settings/1"));
            assert!(payload["redactions"].as_u64().unwrap() >= 3);
            assert!(
                payload["skipped"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v.as_str().unwrap().contains("board:evil_key"))
            );
        }

        // Invalid section -> 400
        let bad = route_with_live_services(
            &http_post(
                EXPORT_CONFIGS_MD_PATH,
                br#"{"sections":["bogus"]}"#,
                &auth_hdr(),
            ),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad.status, 400);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn export_info_strips_machine_ips_redacts_tailnet_and_guards_other_glob() {
        let root = temp_dir("info");
        let allowed_root = root.join("allowed");
        let denied_dir = allowed_root.join("secrets");
        std::fs::create_dir_all(&denied_dir).unwrap();
        std::fs::write(
            allowed_root.join("notes.md"),
            "Peer 100.100.42.7 and fd7a:115c:a1e0::1234 key AIzaSyD12345678901234567890",
        )
        .unwrap();
        std::fs::write(denied_dir.join("leak.md"), "should never appear").unwrap();
        std::fs::write(allowed_root.join("api_token.md"), "denied by filename").unwrap();

        let cfg = ExportImportConfig {
            other_roots: vec![allowed_root],
            deny_dirs: vec![denied_dir],
            ..Default::default()
        };
        let services = LiveServices::new().with_export_import(Arc::new(cfg));
        let status = json!({
            "fleet": {
                "ok": true,
                "nodes": [{
                    "host": "dev-host",
                    "os": "windows",
                    "online": true,
                    "last_seen": "2026-12-08T12:00:00Z",
                    "is_self": true,
                    "ip": "100.64.1.2",
                    "dns_name": "dev-host.tailnet-demo.ts.net"
                }]
            }
        });
        let providers = json!({});
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        let body = json!({
            "sections": ["machines", "pipeline"],
            "pipeline": ["other"],
            "other_glob": "*.md"
        });
        let resp = route_with_live_services(
            &http_post(EXPORT_INFO_PATH, body.to_string().as_bytes(), &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let payload: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["mime"], "application/json");
        let content_str = payload["content"].as_str().unwrap();
        assert!(!content_str.contains("100.64.1.2"));
        assert!(!content_str.contains("100.100.42.7"));
        assert!(!content_str.contains("fd7a:115c:a1e0::1234"));
        assert!(!content_str.contains("AIzaSyD12345678901234567890"));
        assert!(!content_str.contains("should never appear"));
        assert!(!content_str.contains("denied by filename"));
        let bundle: Value = serde_json::from_str(content_str).unwrap();
        assert_eq!(bundle["machines"]["nodes"][0]["host"], "dev-host");
        assert!(bundle["machines"]["nodes"][0].get("ip").is_none());
        assert_eq!(
            bundle["pipeline"]["other"]["files"].as_array().unwrap().len(),
            1
        );

        // Traversal glob rejected with 400
        let trav = route_with_live_services(
            &http_post(
                EXPORT_INFO_PATH,
                br#"{"sections":["pipeline"],"pipeline":["other"],"other_glob":"../escape/*.md"}"#,
                &auth_hdr(),
            ),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(trav.status, 400);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_service_scans_skills_and_agent_file_read_only() {
        let root = temp_dir("import");
        let fw_skills = root.join("fw-skills");
        let claude_skills = root.join("claude-skills");
        std::fs::create_dir_all(fw_skills.join("deploy")).unwrap();
        std::fs::write(fw_skills.join("deploy/SKILL.md"), "# deploy").unwrap();
        std::fs::create_dir_all(claude_skills.join("deploy")).unwrap();
        std::fs::write(claude_skills.join("deploy/SKILL.md"), "# deploy").unwrap();
        std::fs::create_dir_all(claude_skills.join("review")).unwrap();
        std::fs::write(claude_skills.join("review/SKILL.md"), "# review").unwrap();
        let claude_md = root.join("CLAUDE.md");
        std::fs::write(&claude_md, "# Rules").unwrap();

        let mut service_skill_dirs = BTreeMap::new();
        service_skill_dirs.insert("claude".into(), claude_skills);
        let mut service_agent_files = BTreeMap::new();
        service_agent_files.insert("claude".into(), claude_md);

        let cfg = ExportImportConfig {
            skills_dir: Some(fw_skills),
            service_skill_dirs,
            service_agent_files,
            ..Default::default()
        };
        let services = LiveServices::new().with_export_import(Arc::new(cfg));
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        {

            let path = IMPORT_SERVICE_PATH;
            let resp = route_with_live_services(
                &http_post(path, br#"{"service":"claude"}"#, &auth_hdr()),
                &snap,
                Some(&services),
                Some(&token),
                Utc::now(),
            );
            assert_eq!(resp.status, 200, "path={path}");
            let payload: Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(payload["ok"], true);
            assert_eq!(payload["service"], "claude");
            let items = payload["items"].as_array().unwrap();
            assert_eq!(items.len(), 3);
            assert_eq!(items[0]["title"], "deploy");
            assert_eq!(items[0]["reason"], "already in Fleet Watch's skill list");
            assert_eq!(items[1]["title"], "review");
            assert_eq!(
                items[1]["reason"],
                "copy the folder into Fleet Watch's skills folder to add it"
            );
            assert_eq!(items[2]["kind"], "agent_file");
            assert_eq!(items[2]["title"], "CLAUDE.md");
        }

        // Unknown service rejected with 400
        let bad = route_with_live_services(
            &http_post(IMPORT_SERVICE_PATH, br#"{"service":"evil"}"#, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad.status, 400);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn diagnostics_export_requires_auth_post_and_valid_payload() {
        let (status, providers) = (json!({}), json!({}));
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let token = BearerToken::new(TOKEN).unwrap();

        let no_token = route_with_live_services(
            &http_post(DIAGNOSTICS_EXPORT_PATH, b"{}", ""),
            &snap,
            None,
            None,
            Utc::now(),
        );
        assert_eq!(no_token.status, 401);

        let unauth = route_with_live_services(
            &http_post(DIAGNOSTICS_EXPORT_PATH, b"{}", ""),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unauth.status, 401);

        let get_resp = route_with_live_services(
            &http_get(DIAGNOSTICS_EXPORT_PATH, &auth_hdr()),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(get_resp.status, 405);

        let query_resp = route_with_live_services(
            &http_post(&format!("{DIAGNOSTICS_EXPORT_PATH}?x=1"), b"{}", &auth_hdr()),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(query_resp.status, 400);

        let bad_body = route_with_live_services(
            &http_post(
                DIAGNOSTICS_EXPORT_PATH,
                br#"{"output":"/tmp/escape.zip"}"#,
                &auth_hdr(),
            ),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad_body.status, 400);

        let unconfigured = route_with_live_services(
            &http_post(DIAGNOSTICS_EXPORT_PATH, b"{}", &auth_hdr()),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(unconfigured.status, 503);
    }

    #[test]
    fn redact_text_and_secret_keys_cover_bearer_refresh_pairing_cookie_and_tokens() {
        let mut ctr = ExportCounter::default();
        let auth = redact_text("Authorization: Bearer secret-bearer-tok-98765", &mut ctr);
        assert!(!auth.contains("secret-bearer-tok-98765"), "leaked bearer: {auth}");
        assert!(ctr.redactions >= 1);

        let refresh = redact_text("refresh_token=ref-secret-value-123456", &mut ctr);
        assert!(!refresh.contains("ref-secret-value-123456"), "leaked refresh_token: {refresh}");

        let pairing = redact_text("pairing_code=847291 pair_code: 918273", &mut ctr);
        assert!(!pairing.contains("847291"), "leaked pairing_code: {pairing}");
        assert!(!pairing.contains("918273"), "leaked pair_code: {pairing}");

        let cookie = redact_text("Cookie: sid=cookie-secret-999999", &mut ctr);
        assert!(!cookie.contains("cookie-secret-999999"), "leaked cookie: {cookie}");

        for key in ["pairing_code", "pair_code", "cookie", "refresh_token"] {
            assert!(is_secret_key(key), "expected secret key: {key}");
        }
        let scrubbed_obj = scrub_value(
            json!({
                "pairing_code": "123456",
                "pair_code": "654321",
                "cookie": "sid=opaque",
                "refresh_token": "rt-opaque",
            }),
            &mut ctr,
            0,
        );
        for key in ["pairing_code", "pair_code", "cookie", "refresh_token"] {
            assert_eq!(scrubbed_obj[key], "[redacted]", "key={key}");
        }

        let orb_tok = format!("{}0123456789abcdef0123456789abcdef", fw_contract::capabilities::SCOPED_TOKEN_PREFIX);
        let aws_akia = ["AKIA", "IOSFODNN7EXAMPLE"].concat();
        let aws_asia = ["ASIA", "1234567890ABCDEF"].concat();
        let gocspx = ["GOCSPX-", "AbCdEfGhIjKlMnOpQr"].concat();
        for tok in [&orb_tok, &aws_akia, &aws_asia, &gocspx] {
            assert!(looks_like_secret_token(tok), "missed token prefix: {tok}");
            let redacted = redact_text(&format!("leak {tok} end"), &mut ctr);
            assert!(!redacted.contains(tok.as_str()), "token leaked in redact_text: {redacted}");
        }
    }

    #[test]
    fn redact_bearer_tab_and_spaced_windows_home_paths() {
        let mut ctr = ExportCounter::default();
        let tabbed = redact_bearer_tokens("Authorization: Bearer\ttabbed-secret-token-77", &mut ctr);
        assert!(!tabbed.contains("tabbed-secret-token-77"), "leaked tabbed bearer: {tabbed}");
        assert!(tabbed.contains("[redacted]"), "{tabbed}");

        let spaced_path = ["C:\\", "Users\\", "Jane Doe\\x"].concat();
        let redacted_path = redact_personal_paths(&format!("opened {spaced_path} ok"), "", "", &mut ctr);
        assert!(!redacted_path.contains("Jane"), "leaked first name: {redacted_path}");
        assert!(!redacted_path.contains("Doe"), "leaked last name: {redacted_path}");
    }

include!("diagnostics_tests.rs");
