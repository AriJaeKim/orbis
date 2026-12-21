use super::*;
use crate::{
    auto_policy::{CATEGORY_GENERAL_CHAT, CATEGORY_WRITING_COMMS},
    native_harness::{ChatMessage, ChatRole},
    threads::{NewMessage, NewThread, ThreadStore},
};
use chrono::Utc;

#[test]
fn kv_cache_safety_never_mutates_system_prefix_and_enforces_byte_cap() {
    let static_system = "SYSTEM_PREFIX_DO_NOT_MUTATE_V1";
    let prior_user = "Previous turn question";
    let prior_assistant = "Previous turn answer";
    let current_user = "Fix the clippy warning in dynamic_rag.rs";

    let mut messages = vec![
        ChatMessage {
            pinned: false,
            verified_handoff: false,
            generated_snapshot: false,
            role: ChatRole::System,
            content: static_system.to_owned(),
        },
        ChatMessage::user(prior_user),
        ChatMessage {
            pinned: false,
            verified_handoff: false,
            generated_snapshot: false,
            role: ChatRole::Assistant,
            content: prior_assistant.to_owned(),
        },
        ChatMessage::user(current_user),
    ];

    // Oversized multi-byte UTF-8 body + synthetic secret must be bounded <= 6144 and redacted.
    let synthetic_secret = ["sk", "ant-api03-1234567890abcdefghij1234567890"].join("-");
    let oversized = format!("secret={synthetic_secret} {}", "🦀context ".repeat(1_200));

    let injected =
        attach_rag_context_to_messages(&mut messages, &oversized, MAX_RAG_INJECT_BYTES + 9_999);
    assert!(injected > 0);
    assert!(
        injected <= MAX_RAG_INJECT_BYTES,
        "injected bytes {injected} exceeded hard cap {MAX_RAG_INJECT_BYTES}"
    );

    // Static system prompt and prior turns MUST remain byte-for-byte identical.
    assert_eq!(messages[0].role, ChatRole::System);
    assert_eq!(messages[0].content, static_system);
    assert_eq!(messages[1].content, prior_user);
    assert_eq!(messages[2].content, prior_assistant);

    // Current user message MUST keep original text untouched at head and attach context ONLY at tail.
    let user_tail_msg = &messages[3].content;
    assert!(user_tail_msg.starts_with(current_user));
    let suffix = &user_tail_msg[current_user.len()..];
    assert_eq!(suffix.len(), injected);
    assert!(suffix.starts_with(RAG_TAIL_MARKER_BEGIN));
    assert!(suffix.ends_with(RAG_TAIL_MARKER_END));
    assert!(!suffix.contains(&synthetic_secret));
}

#[test]
fn stage_fails_open_on_missing_index_and_timeout() {
    let prompt = "Refactor the authentication middleware callers in auth.rs";

    // 1. No retriever wired -> unavailable, zero mutation
    let stage_none = DynamicRagStage::with_static_policy(automatic_policy(), None);
    let res_unavail = stage_none.execute(&RagRouteInput::for_prompt(prompt), prompt);
    assert_eq!(res_unavail.prompt, prompt);
    assert_eq!(res_unavail.trace.rag_status, "unavailable");
    assert_eq!(res_unavail.trace.rag_hits, 0);
    assert_eq!(res_unavail.trace.injected_bytes, 0);

    // 2. Retriever reports Unavailable -> fail open cleanly
    let stage_missing = DynamicRagStage::with_static_policy(
        automatic_policy(),
        Some(Arc::new(StubRetriever::unavailable())),
    );
    let res_missing = stage_missing.execute(&RagRouteInput::for_prompt(prompt), prompt);
    assert_eq!(res_missing.prompt, prompt);
    assert_eq!(res_missing.trace.rag_status, "unavailable");
    assert_eq!(res_missing.trace.rag_hits, 0);

    // 3. Slow retriever exceeds stage_timeout_ms -> fail open with "timeout"
    let fast_timeout_cfg = RagPolicyConfig {
        stage_timeout_ms: MIN_RAG_STAGE_TIMEOUT_MS,
        ..automatic_policy()
    };
    let slow = Arc::new(StubRetriever::delayed(
        Duration::from_millis(250),
        vec![RagHitItem {
            source: "symbol_index".to_owned(),
            path_or_id: "src/auth.rs".to_owned(),
            kind: "symbol".to_owned(),
            score: 2.5,
            snippet: "fn check_auth()".to_owned(),
        }],
    ));
    let stage_timeout = DynamicRagStage::with_static_policy(fast_timeout_cfg, Some(slow));
    let res_timeout = stage_timeout.execute(&RagRouteInput::for_prompt(prompt), prompt);
    assert_eq!(res_timeout.prompt, prompt);
    assert_eq!(res_timeout.trace.rag_status, "timeout");
    assert_eq!(res_timeout.trace.rag_hits, 0);
    assert!(res_timeout.trace.rag_latency_ms <= RAG_STAGE_TIMEOUT_MS);
}

#[test]
fn composite_local_retriever_queries_real_thread_store() {
    let dir = crate::storage::tests::temp_root("fw-dyn-rag-threads");
    let tstore = ThreadStore::open(&dir).expect("open thread store");
    let now = Utc::now();
    let thread = tstore
        .create_thread(
            NewThread {
                id: Some("thr-spec".to_owned()),
                title: "Dynamic RAG UI layout spec".to_owned(),
                provider: "claude".to_owned(),
                model: "claude-sonnet-4-5".to_owned(),
                project_id: Some("fleet-watch".to_owned()),
            },
            now,
        )
        .expect("create thread");
    tstore
        .append_message(
            &thread.id,
            NewMessage {
                id: Some("msg-1".to_owned()),
                role: "assistant".to_owned(),
                content: "Decision: Orbis 3D Trace Orbit renders rag_engine and rag_hits live."
                    .to_owned(),
                finish_reason: Some("stop".to_owned()),
                partial: false,
            },
            now,
        )
        .expect("append msg");

    let retriever = Arc::new(CompositeLocalRagRetriever::new().with_thread_state_dir(&dir));
    let stage = DynamicRagStage::with_static_policy(automatic_policy(), Some(retriever));
    let prompt = "What did we decide about the Orbis UI layout spec in the earlier thread?";
    let res = stage.execute(
        &RagRouteInput {
            prompt,
            category: Some(CATEGORY_WRITING_COMMS),
            touched_paths: &[],
            project: Some("fleet-watch"),
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        },
        prompt,
    );
    assert_eq!(res.decision.engine, RagEngineKind::DocThread);
    assert_eq!(res.trace.rag_engine, "doc_thread");
    assert_eq!(res.trace.rag_status, "ok");
    assert_eq!(res.trace.rag_hits, 1);
    assert!(res.prompt.starts_with(prompt));
    assert!(res.prompt.contains(RAG_TAIL_MARKER_BEGIN));
    assert!(res.prompt.contains("Orbis 3D Trace Orbit"));
}

#[test]
fn dynamic_rag_stage_injects_context_from_local_rag_backend_sqlite() {
    use crate::live_routes::LocalRagBackend;
    use std::process::Command;

    let dir = crate::storage::tests::temp_root("fw-dyn-rag-local-sqlite");
    let symbols_db = dir.join("symbols.sqlite3");
    let py = if cfg!(windows) { "python" } else { "python3" };
    let setup_status = Command::new(py)
        .args([
            "-I",
            "-X",
            "utf8",
            "-c",
            r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
c.execute("CREATE TABLE files(repo TEXT, file TEXT, language TEXT, size INTEGER)")
c.execute("CREATE TABLE symbols(id INTEGER PRIMARY KEY, repo TEXT, file TEXT, name TEXT, kind TEXT, start_line INTEGER, end_line INTEGER, signature TEXT, doc_summary TEXT)")
c.execute("CREATE VIRTUAL TABLE symbols_fts USING fts5(name, signature, doc_summary, path)")
c.execute("INSERT INTO files VALUES ('fleet-watch', 'src/auth_guard.rs', 'rust', 6400)")
c.execute("INSERT INTO symbols VALUES (1, 'fleet-watch', 'src/auth_guard.rs', 'verify_bearer_guard', 'fn', 12, 48, 'pub fn verify_bearer_guard()', 'Validate bearer token header')")
c.execute("INSERT INTO symbols_fts(rowid, name, signature, doc_summary, path) VALUES (1, 'verify_bearer_guard', 'pub fn verify_bearer_guard()', 'Validate bearer token header', 'src/auth_guard.rs')")
c.commit()
c.close()
"#,
        ])
        .arg(symbols_db.as_os_str())
        .status()
        .expect("spawn python fixture builder");
    assert!(setup_status.success(), "python fixture setup failed");

    let backend = Arc::new(LocalRagBackend::new(&symbols_db));
    let retriever = Arc::new(CompositeLocalRagRetriever::new().with_rag_backend(backend));
    let stage = DynamicRagStage::with_static_policy(automatic_policy(), Some(retriever));

    // 1. Matching code prompt injects tail context (`rag_status = "ok"`, not `"unavailable"`).
    let prompt = "Refactor verify_bearer_guard callers in src/auth_guard.rs";
    let res = stage.execute(&RagRouteInput::for_prompt(prompt), prompt);
    assert_eq!(res.decision.engine, RagEngineKind::SymbolAst);
    assert_eq!(res.trace.rag_status, "ok");
    assert_ne!(res.trace.rag_status, "unavailable");
    assert!(res.trace.rag_hits >= 1);
    assert!(res.trace.injected_bytes > 0);
    assert!(res.prompt.starts_with(prompt));
    assert!(res.prompt.contains(RAG_TAIL_MARKER_BEGIN));
    assert!(res.prompt.contains("src/auth_guard.rs"));

    // 2. Non-matching prompt reports "empty" without injection.
    let miss_prompt = "Refactor nonexistent_zebra_module callers in zebra.rs";
    let miss = stage.execute(&RagRouteInput::for_prompt(miss_prompt), miss_prompt);
    assert_eq!(miss.trace.rag_status, "empty");
    assert_eq!(miss.trace.rag_hits, 0);
    assert_eq!(miss.trace.injected_bytes, 0);
    assert_eq!(miss.prompt, miss_prompt);

    // 3. Corrupt/missing DB fails open with rag_status="unavailable".
    let corrupt_db = dir.join("corrupt.sqlite3");
    std::fs::write(&corrupt_db, b"corrupt-sqlite").unwrap();
    let corrupt_retriever = Arc::new(
        CompositeLocalRagRetriever::new()
            .with_rag_backend(Arc::new(LocalRagBackend::new(&corrupt_db))),
    );
    let corrupt_stage =
        DynamicRagStage::with_static_policy(automatic_policy(), Some(corrupt_retriever));
    let corrupt_res = corrupt_stage.execute(&RagRouteInput::for_prompt(prompt), prompt);
    assert_eq!(corrupt_res.trace.rag_status, "unavailable");
    assert_eq!(corrupt_res.trace.rag_hits, 0);
    assert_eq!(corrupt_res.trace.injected_bytes, 0);
    assert_eq!(corrupt_res.prompt, prompt);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stage_copy_pastable_injects_zero_threads_while_domain_recall_stays_precise() {
    let dir = crate::storage::tests::temp_root("fw-dyn-rag-noise-gate");
    let tstore = ThreadStore::open(&dir).expect("open thread store");
    let now = Utc::now();

    for (id, title, content) in [
        (
            "thr-xreal",
            "Make Xreal glasses USB vendor ID detector",
            "Xreal glasses USB vendor ID 0x3318 enumeration on Windows.",
        ),
        (
            "thr-loops",
            "Make all Improvement Loops autonomous",
            "Improvement Loops run nightly against Rust performance and UI guide.",
        ),
        (
            "thr-orbit",
            "Make Orbis Orbit 3D trace visualizer",
            "Orbit visualizer renders live prompt trace spans and rag_hits.",
        ),
        (
            "thr-webview",
            "Make Stage-1 webview UI panels responsive",
            "Stage-1 webview UI uses dark theme layout tokens.",
        ),
        (
            "thr-tailscale",
            "Make native Rust daemon Tailscale bridge",
            "Rust daemon Tailscale bridge enforces loopback and peer auth.",
        ),
    ] {
        let thread = tstore
            .create_thread(
                NewThread {
                    id: Some(id.to_owned()),
                    title: title.to_owned(),
                    provider: "claude".to_owned(),
                    model: "claude-sonnet-4-5".to_owned(),
                    project_id: Some("fleet-watch".to_owned()),
                },
                now,
            )
            .expect("create thread");
        tstore
            .append_message(
                &thread.id,
                NewMessage {
                    id: Some(format!("msg-{id}")),
                    role: "assistant".to_owned(),
                    content: content.to_owned(),
                    finish_reason: Some("stop".to_owned()),
                    partial: false,
                },
                now,
            )
            .expect("append msg");
    }

    let retriever = Arc::new(CompositeLocalRagRetriever::new().with_thread_state_dir(&dir));
    let stage = DynamicRagStage::with_static_policy(automatic_policy(), Some(retriever));

    // 1. Exact live founder prompt injects ZERO threads both with project and without project.
    let meta_prompt = "Make this convo copy and pastable";
    for project in [Some("fleet-watch"), None] {
        let res = stage.execute(
            &RagRouteInput {
                prompt: meta_prompt,
                category: Some(CATEGORY_GENERAL_CHAT),
                touched_paths: &[],
                project,
                mode: Some("default"),
                device_tier_override: None,
                rag_auto_inject_override: None,
                has_inline_file_context: false,
            },
            meta_prompt,
        );
        assert_eq!(res.decision.engine, RagEngineKind::None);
        assert_eq!(res.trace.rag_status, "skipped");
        assert_eq!(res.trace.rag_reason, "meta_conversation_prompt");
        assert_eq!(res.trace.rag_hits, 0);
        assert_eq!(res.trace.injected_bytes, 0);
        assert_eq!(res.prompt, meta_prompt);
        assert!(!res.prompt.contains(RAG_TAIL_MARKER_BEGIN));
    }

    // 2. Real domain recall query injects only the matching Orbit visualizer thread.
    let orbit_prompt = "recall how orbit visualizer works";
    let orbit_res = stage.execute(
        &RagRouteInput {
            prompt: orbit_prompt,
            category: Some(CATEGORY_GENERAL_CHAT),
            touched_paths: &[],
            project: Some("fleet-watch"),
            mode: Some("default"),
            device_tier_override: None,
            rag_auto_inject_override: None,
            has_inline_file_context: false,
        },
        orbit_prompt,
    );
    assert_eq!(orbit_res.decision.engine, RagEngineKind::Hybrid);
    assert_eq!(orbit_res.trace.rag_status, "ok");
    assert_eq!(orbit_res.trace.rag_hits, 1);
    assert!(
        orbit_res
            .prompt
            .contains("Orbit visualizer renders live prompt trace spans")
    );
    assert!(!orbit_res.prompt.contains("Xreal"));
    assert!(!orbit_res.prompt.contains("Improvement Loops"));

    let _ = std::fs::remove_dir_all(&dir);
}
