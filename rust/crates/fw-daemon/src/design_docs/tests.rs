    use super::*;
    use crate::http::{BearerToken, LoopbackServer, Snapshot, route_with_design_docs};
    use crate::storage::tests::{RedirectFixture, create_dir_redirect, remove_dir_redirect, temp_root};
    use serde_json::Value;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        thread,
    };

    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn test_token() -> BearerToken {
        BearerToken::new(TEST_TOKEN).expect("valid test token")
    }

    fn empty_snap() -> (Value, Value) {
        (json!({}), json!({}))
    }

    fn req_bytes(method: &str, path: &str, auth: Option<&str>, body: &str) -> Vec<u8> {
        let mut s = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if let Some(a) = auth {
            s.push_str(&format!("Authorization: {a}\r\n"));
        }
        if matches!(method, "POST" | "PUT" | "PATCH") || !body.is_empty() {
            s.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        s.push_str("\r\n");
        s.push_str(body);
        s.into_bytes()
    }

    fn parse_body(resp: &Response) -> Value {
        serde_json::from_slice(&resp.body).expect("JSON response body")
    }

    #[test]
    fn validate_project_id_enforces_strict_pattern_and_rejects_traversal() {
        let max_id = "a".repeat(MAX_PROJECT_ID_LEN);
        for ok in ["a", "0", "fleet-watch", "proj_01-alpha", max_id.as_str()] {
            assert!(validate_project_id(ok).is_ok(), "expected ok for {ok}");
        }
        let too_long = "a".repeat(MAX_PROJECT_ID_LEN + 1);
        for bad in [
            "",
            ".",
            "..",
            "../secret",
            "a/b",
            "a\\b",
            "a..b",
            "a.md",
            "-leading",
            "_leading",
            "Uppercase",
            "has space",
            "has%2fslash",
            "has\0nul",
            "has\nnewline",
            "con",
            "nul",
            "com1",
            "lpt9",
            too_long.as_str(),
        ] {
            assert!(validate_project_id(bad).is_err(), "expected reject for {bad:?}");
        }
    }

    #[test]
    fn store_create_read_overwrite_backup_prune_and_conflict() {
        let root = temp_root("fw-design-doc-store");
        let store = DesignDocStore::new(&root);

        // Missing doc reads cleanly with exists: false.
        let missing = store.get("alpha").unwrap();
        assert_eq!(missing.project_id, "alpha");
        assert!(!missing.exists);
        assert_eq!(missing.content, "");
        assert_eq!(missing.sha256, None);
        assert_eq!(missing.bytes, 0);
        assert_eq!(missing.updated_at_ms, None);

        // Creating with expected_sha256 fails closed with Conflict.
        let create_conflict = store.save("alpha", "# v1", Some(&"a".repeat(64)), 1000);
        assert!(matches!(
            create_conflict,
            Err(DesignDocError::Conflict {
                current_sha256: None
            })
        ));
        assert!(!store.doc_path("alpha").unwrap().exists());

        // Initial create succeeds without creating a backup.
        let created = store.save("alpha", "# v1\n", None, 1000).unwrap();
        assert!(!created.backup_created);
        assert!(created.design_doc.exists);
        assert_eq!(created.design_doc.content, "# v1\n");
        assert_eq!(created.design_doc.bytes, 5);
        assert_eq!(created.design_doc.updated_at_ms, Some(1000));
        let sha1 = created.design_doc.sha256.clone().unwrap();
        assert_eq!(sha1.len(), 64);

        let fetched = store.get("alpha").unwrap();
        assert!(fetched.exists);
        assert_eq!(fetched.content, "# v1\n");
        assert_eq!(fetched.sha256.as_deref(), Some(sha1.as_str()));
        assert_eq!(fetched.bytes, 5);
        assert!(fetched.updated_at_ms.is_some());

        // Mismatched expected_sha256 fails with Conflict and writes neither doc nor backup.
        let mismatch = store.save("alpha", "# bad", Some(&"0".repeat(64)), 2000);
        assert!(matches!(
            mismatch,
            Err(DesignDocError::Conflict {
                current_sha256: Some(ref cur)
            }) if cur == &sha1
        ));
        assert_eq!(store.get("alpha").unwrap().content, "# v1\n");
        assert!(fs::read_dir(store.backups_dir()).unwrap().next().is_none());

        // Separate project backup must not be pruned by alpha's overwrites.
        store.save("beta", "# beta 1", None, 1000).unwrap();
        store.save("beta", "# beta 2", None, 1100).unwrap();

        // Perform 12 overwrites on alpha (including duplicate timestamp collision handling)
        // and verify only the 10 newest alpha backups remain while beta's backup stays intact.
        let mut current_sha = sha1;
        for i in 2..=13 {
            let next_content = format!("# v{i}\n");
            let ts = if i <= 3 { 2000 } else { 2000 + i as i64 * 10 };
            let res = store
                .save("alpha", &next_content, Some(&current_sha), ts)
                .unwrap();
            assert!(res.backup_created);
            current_sha = res.design_doc.sha256.unwrap();
        }
        assert_eq!(store.get("alpha").unwrap().content, "# v13\n");

        let mut alpha_baks = Vec::new();
        let mut beta_baks = Vec::new();
        for entry in fs::read_dir(store.backups_dir()).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if name.starts_with("alpha.") {
                alpha_baks.push(name);
            } else if name.starts_with("beta.") {
                beta_baks.push(name);
            }
        }
        assert_eq!(alpha_baks.len(), MAX_BACKUPS_PER_PROJECT);
        assert_eq!(beta_baks.len(), 1);
        // Oldest alpha backup (# v1 at ts=2000) and # v2 (ts=2001) should have been pruned.
        assert!(!alpha_baks.iter().any(|n| n == "alpha.2000.md.bak"));
        assert!(!alpha_baks.iter().any(|n| n == "alpha.2001.md.bak"));
        assert!(alpha_baks.iter().any(|n| n == "alpha.2130.md.bak"));
        assert_eq!(
            fs::read_to_string(store.backups_dir().join("alpha.2130.md.bak")).unwrap(),
            "# v12\n"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn store_rejects_oversized_and_nul_content() {
        let root = temp_root("fw-design-doc-limits");
        let store = DesignDocStore::new(&root);

        let exact_max = "x".repeat(MAX_DESIGN_DOC_BYTES);
        assert!(store.save("maxdoc", &exact_max, None, 1000).is_ok());

        let too_big = "x".repeat(MAX_DESIGN_DOC_BYTES + 1);
        assert!(matches!(
            store.save("maxdoc", &too_big, None, 2000),
            Err(DesignDocError::ContentTooLarge { .. })
        ));
        assert!(matches!(
            store.save("maxdoc", "hello\0world", None, 2000),
            Err(DesignDocError::InvalidInput(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn store_fails_closed_on_reparse_redirects_and_corrupt_files() {
        // 1. Redirected state_dir fails closed on get and save without touching target.
        let redirect = RedirectFixture::new("fw-design-doc-reparse-root");
        let redirected_store = DesignDocStore::new(&redirect.link);
        assert!(matches!(
            redirected_store.get("proj"),
            Err(DesignDocError::Storage(_))
        ));
        assert!(matches!(
            redirected_store.save("proj", "# hi", None, 1000),
            Err(DesignDocError::Storage(_))
        ));
        assert!(fs::read_dir(&redirect.target).unwrap().next().is_none());
        drop(redirect);

        // 2. Redirected backups dir fails closed BEFORE overwriting existing doc.
        let root = temp_root("fw-design-doc-reparse-backups");
        let store = DesignDocStore::new(&root);
        store.save("proj", "# original", None, 1000).unwrap();
        let target = root.join("redirect-target");
        fs::create_dir(&target).unwrap();
        fs::remove_dir(store.backups_dir()).unwrap();
        create_dir_redirect(&store.backups_dir(), &target).unwrap();

        let err = store.save("proj", "# overwritten", None, 2000);
        assert!(matches!(err, Err(DesignDocError::Storage(_))));
        assert_eq!(store.get("proj").unwrap().content, "# original");
        assert!(fs::read_dir(&target).unwrap().next().is_none());

        remove_dir_redirect(&store.backups_dir());

        // 3. Redirected <project_id>.md fails closed on get and save.
        let doc_redirect = store.doc_path("badfile").unwrap();
        create_dir_redirect(&doc_redirect, &target).unwrap();
        assert!(matches!(
            store.get("badfile"),
            Err(DesignDocError::Storage(_))
        ));
        assert!(matches!(
            store.save("badfile", "# nope", None, 3000),
            Err(DesignDocError::Storage(_))
        ));
        remove_dir_redirect(&doc_redirect);

        // 4. Corrupt non-UTF-8 file fails closed on get.
        fs::write(store.doc_path("corrupt").unwrap(), [0xff, 0xfe, 0x00]).unwrap();
        assert!(matches!(
            store.get("corrupt"),
            Err(DesignDocError::Corrupt(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn http_auth_checked_before_method_and_body_and_enforces_status_codes() {
        let root = temp_root("fw-design-doc-http");
        let store = DesignDocStore::new(&root);
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");
        let bad_auth = "Bearer ffffffffffffffffffffffffffffffff";

        // Auth must fail closed (401) BEFORE method check, project_id check, or body cap.
        for (method, path, header, body) in [
            ("GET", "/v1/projects/demo/design-doc", None, ""),
            ("PUT", "/v1/projects/demo/design-doc", Some(bad_auth), "{}"),
            ("DELETE", "/v1/projects/../design-doc", None, ""),
            (
                "POST",
                "/v1/projects/demo/design-doc",
                Some(bad_auth),
                &"a".repeat(MAX_DESIGN_DOC_BODY_BYTES + 512),
            ),
        ] {
            let resp = route_with_design_docs(
                &req_bytes(method, path, header, body),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 401, "{method} {path}");
            assert_eq!(resp.header("www-authenticate"), Some("Bearer"));
            assert_eq!(parse_body(&resp)["error"]["code"], "unauthorized");
        }

        // Even with token: None, design-doc routes fail closed with 401.
        for method in ["GET", "PUT", "POST"] {
            let resp = route_with_design_docs(
                &req_bytes(method, "/v1/projects/demo/design-doc", None, r#"{"content":"x"}"#),
                &snap,
                Some(&store),
                None,
                Utc::now(),
            );
            assert_eq!(resp.status, 401, "no-token {method}");
        }

        // Unknown route paths return 404.
        for path in [
            "/v1/projects/demo",
            "/v1/projects//design-doc",
            "/v1/projects/demo/design-doc/",
            "/v1/projects/a/b/design-doc",
        ] {
            let resp = route_with_design_docs(
                &req_bytes("GET", path, Some(&auth), ""),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 404, "{path}");
        }

        // Disallowed methods return 405 with Allow header.
        for method in ["DELETE", "PATCH", "OPTIONS"] {
            let resp = route_with_design_docs(
                &req_bytes(method, "/v1/projects/demo/design-doc", Some(&auth), ""),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 405, "{method}");
            assert_eq!(resp.header("allow"), Some(DESIGN_DOC_ALLOW));
        }

        // Invalid / traversal project_id returns 400.
        for bad_id in ["..", "BadId", "-dash", "_under", "nul", "foo%2fbar", "a\\b"] {
            let path = format!("/v1/projects/{bad_id}/design-doc");
            let resp = route_with_design_docs(
                &req_bytes("GET", &path, Some(&auth), ""),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 400, "{path}");
        }

        // Query parameter rejected fail-closed.
        let query_resp = route_with_design_docs(
            &req_bytes("GET", "/v1/projects/demo/design-doc?x=1", Some(&auth), ""),
            &snap,
            Some(&store),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(query_resp.status, 400);

        // Unconfigured store returns 503.
        let unavail_resp = route_with_design_docs(
            &req_bytes("GET", "/v1/projects/demo/design-doc", Some(&auth), ""),
            &snap,
            None,
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(unavail_resp.status, 503);
        assert_eq!(
            parse_body(&unavail_resp)["error"]["code"],
            "design_docs_unavailable"
        );

        // Stale expected_sha256 returns 409 conflict via route_with_design_docs.
        let conflict_resp = route_with_design_docs(
            &req_bytes(
                "PUT",
                "/v1/projects/demo/design-doc",
                Some(&auth),
                &json!({"content": "v1", "expected_sha256": "0".repeat(64)}).to_string(),
            ),
            &snap,
            Some(&store),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(conflict_resp.status, 409);
        assert_eq!(parse_body(&conflict_resp)["error"]["code"], "conflict");

        // Strict JSON rejections: empty, syntax, duplicate key, unknown field, NUL byte.
        for bad_body in [
            "",
            "{",
            r#"{"content":"a","content":"b"}"#,
            r#"{"content":"a","extra":true}"#,
            r#"{"content":"a\u0000b"}"#,
        ] {
            let resp = route_with_design_docs(
                &req_bytes("PUT", "/v1/projects/demo/design-doc", Some(&auth), bad_body),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 400, "body={bad_body}");
        }

        // Oversized HTTP body (> 300 KiB) returns 413.
        let oversized_http = format!(r#"{{"content":"{}"}}"#, "x".repeat(MAX_DESIGN_DOC_BODY_BYTES));
        let resp_413_http = route_with_design_docs(
            &req_bytes("PUT", "/v1/projects/demo/design-doc", Some(&auth), &oversized_http),
            &snap,
            Some(&store),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_413_http.status, 413);

        // Valid JSON <= 300 KiB whose content > 256 KiB returns 413.
        let oversized_doc = format!(r#"{{"content":"{}"}}"#, "x".repeat(MAX_DESIGN_DOC_BYTES + 1));
        assert!(oversized_doc.len() <= MAX_DESIGN_DOC_BODY_BYTES);
        let resp_413_doc = route_with_design_docs(
            &req_bytes("POST", "/v1/projects/demo/design-doc", Some(&auth), &oversized_doc),
            &snap,
            Some(&store),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_413_doc.status, 413);

        let _ = fs::remove_dir_all(&root);
    }

include!("backup_tests.rs");
