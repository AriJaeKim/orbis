    use super::*;
    use crate::threads::{DelegateState, NewDelegate, NewMessage, NewThread, ThreadStore};
    use chrono::Utc;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    pub(super) fn temp_store() -> (PathBuf, ThreadStore) {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fw-thread-rag-test-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = ThreadStore::open(&dir).unwrap();
        (dir, store)
    }

    #[test]
    fn searches_messages_and_delegates_with_project_scoping_and_redaction() {
        let (dir, store) = temp_store();
        let now = Utc::now();

        let t1 = store
            .create_thread(
                NewThread {
                    id: Some("thread-colab".into()),
                    title: "Colab live balance fix".into(),
                    provider: "agy".into(),
                    model: "gemini-4-neon".into(),
                    project_id: Some("fleet-watch".into()),
                },
                now,
            )
            .unwrap();
        store
            .append_message(
                &t1.id,
                NewMessage {
                    id: Some("m1".into()),
                    role: "user".into(),
                    content: "Why does Total CUs show 2,502 instead of 2,896?".into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
        let synthetic_token = format!("{}{}{}", "sk-ant-", "api03-", "TESTTOKEN1234567890ABCDEF");
        store
            .append_message(
                &t1.id,
                NewMessage {
                    id: Some("m2".into()),
                    role: "assistant".into(),
                    content: format!("Fixed in PR #1422 using colab_balance.json with token {synthetic_token}."),
                    finish_reason: Some("stop".into()),
                    partial: false,
                },
                now,
            )
            .unwrap();

        let del = store
            .create_delegate(
                NewDelegate {
                    id: Some("del-1".into()),
                    parent_thread_id: t1.id.clone(),
                    provider: "claude".into(),
                    model: "claude-opus-5-5".into(),
                    worktree: None,
                },
                now,
            )
            .unwrap();
        store
            .transition_delegate(
                &del.id,
                DelegateState::Completed,
                Some("Verified colab_balance.json live CU balance parser across 25 tests.".into()),
                now,
            )
            .unwrap();

        // Unrelated project thread must not leak when project_id filter is set.
        let t2 = store
            .create_thread(
                NewThread {
                    id: Some("thread-other".into()),
                    title: "Other project colab notes".into(),
                    provider: "codex".into(),
                    model: "gpt-6.2-sol".into(),
                    project_id: Some("smarttv".into()),
                },
                now,
            )
            .unwrap();
        store
            .append_message(
                &t2.id,
                NewMessage {
                    id: Some("m3".into()),
                    role: "user".into(),
                    content: "colab_balance.json mentioned in smarttv thread".into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();

        let threads = store.list_threads().unwrap();
        let delegates = store.list_delegates().unwrap();

        let res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                source: None,
                query: "colab_balance.json".into(),
                project_id: Some("fleet-watch".into()),
                thread_id: None,
                role: None,
                limit: Some(5),
                include_delegates: Some(true),
            },
        )
        .unwrap();

        assert!(res.ok);
        assert_eq!(res.indexed_threads, 1);
        assert_eq!(res.indexed_messages, 2);
        assert_eq!(res.indexed_delegates, 1);
        // m2 and del-1 match exact "colab_balance.json", m1 matches thread title tokens "colab"+"balance".
        assert_eq!(res.hits.len(), 3);
        assert!(res.hits.iter().all(|h| h.project_id.as_deref() == Some("fleet-watch")));
        assert!(res.hits[..2].iter().any(|h| h.kind == "message" && h.message_id.as_deref() == Some("m2")));
        assert!(res.hits[..2].iter().any(|h| h.kind == "delegate" && h.delegate_id.as_deref() == Some("del-1")));
        assert!(res.hits[1].score > res.hits[2].score);
        // Secret token must be redacted in snippet.
        for hit in &res.hits {
            assert!(!hit.snippet.contains("TESTTOKEN1234567890ABCDEF"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_empty_query_and_parses_get_params() {
        let err = search_records(
            &[],
            &[],
            &ThreadRagQuery {
                source: None,
                query: "   ".into(),
                project_id: None,
                thread_id: None,
                role: None,
                limit: None,
                include_delegates: None,
            },
        );
        assert_eq!(err, Err("invalid_query"));

        let parsed = parse_query_params(
            "q=start+colab%20button&project_id=fleet-watch&limit=5&include_delegates=false",
        )
        .unwrap();
        assert_eq!(parsed.query, "start colab button");
        assert_eq!(parsed.project_id.as_deref(), Some("fleet-watch"));
        assert_eq!(parsed.limit, Some(5));
        assert_eq!(parsed.include_delegates, Some(false));
    }

    #[test]
    fn rag_query_stopwords_is_sorted_and_deduplicated() {
        for pair in RAG_QUERY_STOPWORDS.windows(2) {
            assert!(
                pair[0] < pair[1],
                "RAG_QUERY_STOPWORDS must be strictly sorted for binary_search: {:?} >= {:?}",
                pair[0],
                pair[1]
            );
        }
        for word in ["make", "this", "that", "convo", "copy", "paste", "pastable", "please", "just"] {
            assert!(is_rag_stopword(word), "expected stopword: {word}");
        }
        assert!(extract_substantive_terms("Make this convo copy and pastable").is_empty());
        assert!(extract_substantive_terms("Make this convo copy-pastable").is_empty());
    }

    #[test]
    fn meta_chat_copy_pastable_returns_zero_hits_and_domain_queries_stay_precise() {
        let (dir, store) = temp_store();
        let now = Utc::now();

        let seed_threads = [
            (
                "thr-rust",
                "Make native Rust daemon Tailscale bridge",
                "Implemented Rust daemon Tailscale mesh bridge with loopback-first auth.",
            ),
            (
                "thr-loops",
                "Make all Improvement Loops autonomous",
                "Scheduled nightly improvement loops across docs and performance checks.",
            ),
            (
                "thr-orbit",
                "Make Orbis Orbit 3D trace visualizer",
                "Orbit visualizer renders live prompt traces and tool hops in 3D.",
            ),
            (
                "thr-webview",
                "Make Stage-1 webview UI panels responsive",
                "Refined Stage-1 webview layout spacing and narrow viewport resize.",
            ),
            (
                "thr-xreal",
                "Make Xreal glasses USB vendor ID detector",
                "Added USB vendor ID detection for Xreal Air smart glasses.",
            ),
            (
                "thr-auth",
                "Make auth middleware validate bearer tokens",
                "Auth middleware verifies bearer tokens and rejects missing headers.",
            ),
        ];

        for (id, title, body) in seed_threads {
            let t = store
                .create_thread(
                    NewThread {
                        id: Some(id.into()),
                        title: title.into(),
                        provider: "claude".into(),
                        model: "claude-sonnet-4-5".into(),
                        project_id: Some("fleet-watch".into()),
                    },
                    now,
                )
                .unwrap();
            store
                .append_message(
                    &t.id,
                    NewMessage {
                        id: Some(format!("msg-{id}")),
                        role: "assistant".into(),
                        content: body.into(),
                        finish_reason: Some("stop".into()),
                        partial: false,
                    },
                    now,
                )
                .unwrap();
        }

        let threads = store.list_threads().unwrap();
        let delegates = store.list_delegates().unwrap();

        // Live founder bug reproduction: stopword/meta-chat prompts must return ZERO hits
        // even though every stored thread title starts with "Make ...".
        for noise_query in [
            "Make this convo copy and pastable",
            "copy and paste this",
            "summarize this convo",
            "please just help me here",
            "thanks",
            "ok",
        ] {
            for project_id in [Some("fleet-watch".to_owned()), None] {
                let res = search_records(
                    &threads,
                    &delegates,
                    &ThreadRagQuery {
                        source: None,
                        query: noise_query.into(),
                        project_id,
                        thread_id: None,
                        role: None,
                        limit: Some(8),
                        include_delegates: Some(true),
                    },
                )
                .unwrap();
                assert!(res.ok);
                assert_eq!(res.total_matches, 0, "noise_query={noise_query}");
                assert!(res.hits.is_empty(), "noise_query={noise_query}");
            }
        }

        // High-precision domain queries must return only their matching threads.
        let tailscale_res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                source: None,
                query: "rust daemon tailscale".into(),
                project_id: Some("fleet-watch".into()),
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(true),
            },
        )
        .unwrap();
        assert_eq!(tailscale_res.hits.len(), 1);
        assert_eq!(tailscale_res.hits[0].thread_id, "thr-rust");

        let orbit_res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                source: None,
                query: "orbit visualizer".into(),
                project_id: Some("fleet-watch".into()),
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(true),
            },
        )
        .unwrap();
        assert_eq!(orbit_res.hits.len(), 1);
        assert_eq!(orbit_res.hits[0].thread_id, "thr-orbit");

        let auth_res = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                source: None,
                query: "recall how auth middleware works".into(),
                project_id: Some("fleet-watch".into()),
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(true),
            },
        )
        .unwrap();
        assert_eq!(auth_res.hits.len(), 1);
        assert_eq!(auth_res.hits[0].thread_id, "thr-auth");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_term_precision_blocks_single_weak_generic_word_injection() {
        let (dir, store) = temp_store();
        let now = Utc::now();

        let seed_threads = [
            ("t1", "Sidebar panel spacing", "Adjusted sidebar panel padding."),
            ("t2", "Header panel colors", "Updated header panel contrast."),
            ("t3", "Footer panel links", "Cleaned footer panel layout."),
            ("t4", "Modal panel focus", "Fixed modal panel keyboard focus."),
            ("t5", "Orbit visualizer panel", "Orbit visualizer panel shows live spans."),
            ("t6", "Tailscale relay", "Configured tailscale relay peer discovery."),
        ];
        for (id, title, body) in seed_threads {
            let t = store
                .create_thread(
                    NewThread {
                        id: Some(id.into()),
                        title: title.into(),
                        provider: "claude".into(),
                        model: "claude-sonnet-4-5".into(),
                        project_id: Some("fleet-watch".into()),
                    },
                    now,
                )
                .unwrap();
            store
                .append_message(
                    &t.id,
                    NewMessage {
                        id: Some(format!("m-{id}")),
                        role: "assistant".into(),
                        content: body.into(),
                        finish_reason: Some("stop".into()),
                        partial: false,
                    },
                    now,
                )
                .unwrap();
        }

        let threads = store.list_threads().unwrap();
        let delegates = store.list_delegates().unwrap();

        // Single corpus-wide generic word ("panel" in 5/6 docs) must not flood unrelated hits.
        let generic = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                source: None,
                query: "panel".into(),
                project_id: None,
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(false),
            },
        )
        .unwrap();
        assert!(generic.hits.is_empty());

        // Multi-term query "orbit panel" requires both terms -> only t5 matches, never t1..t4.
        let specific_multi = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                source: None,
                query: "orbit panel".into(),
                project_id: None,
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(false),
            },
        )
        .unwrap();
        assert_eq!(specific_multi.hits.len(), 1);
        assert_eq!(specific_multi.hits[0].thread_id, "t5");

        // Rare single-term query ("tailscale" in 1/6 docs) still hits precisely.
        let rare_single = search_records(
            &threads,
            &delegates,
            &ThreadRagQuery {
                source: None,
                query: "tailscale".into(),
                project_id: None,
                thread_id: None,
                role: None,
                limit: Some(8),
                include_delegates: Some(false),
            },
        )
        .unwrap();
        assert_eq!(rare_single.hits.len(), 1);
        assert_eq!(rare_single.hits[0].thread_id, "t6");

        let _ = std::fs::remove_dir_all(&dir);
    }

include!("scoring_tests.rs");
