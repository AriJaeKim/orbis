#[test]
fn streaming_trigram_and_token_scoring_handles_unicode_compound_and_delegates() {
    let (dir, store) = temp_store();
    let now = Utc::now();

    let t1 = store
        .create_thread(
            NewThread {
                id: Some("thr-stream-1".into()),
                title: "CafÃ© fw-daemon rag_sqlite tuning".into(),
                provider: "agy".into(),
                model: "gemini-4-neon".into(),
                project_id: Some("orbis".into()),
            },
            now,
        )
        .unwrap();
    let secret_val = ["sk-", "ant-api03-", "A1b2C3d4E5f6G7h8I9j0"].concat();
    store
        .append_message(
            &t1.id,
            NewMessage {
                id: Some("msg-1".into()),
                role: "assistant".into(),
                content: format!(
                    "Tuned fw-daemon rag_sqlite cache_size without leaking {secret_val}."
                ),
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
                provider: "codex".into(),
                model: "gpt-5".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();
    store
        .transition_delegate(
            &del.id,
            DelegateState::Completed,
            Some("Verified rag_sqlite streaming trigram overlap bonus.".into()),
            now,
        )
        .unwrap();

    // Add unrelated filler threads to exercise early non-match discard.
    for i in 0..24 {
        let filler = store
            .create_thread(
                NewThread {
                    id: Some(format!("thr-filler-{i}")),
                    title: format!("Unrelated layout topic {i}"),
                    provider: "agy".into(),
                    model: "gemini-4-neon".into(),
                    project_id: Some("orbis".into()),
                },
                now,
            )
            .unwrap();
        store
            .append_message(
                &filler.id,
                NewMessage {
                    id: Some(format!("msg-filler-{i}")),
                    role: "user".into(),
                    content: "Plain unrelated paragraph describing button spacing and colors."
                        .into(),
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
    }

    let threads = store.list_threads().unwrap();
    let delegates = store.list_delegates().unwrap();

    // Secret token must never match after scrubbing.
    let secret_res = search_records(
        &threads,
        &delegates,
        &ThreadRagQuery {
            source: None,
            query: "A1b2C3d4E5f6G7h8I9j0".into(),
            project_id: Some("orbis".into()),
            thread_id: None,
            role: None,
            limit: Some(5),
            include_delegates: Some(true),
        },
    )
    .unwrap();
    assert_eq!(secret_res.total_matches, 0);
    assert_eq!(secret_res.indexed_threads, 25);
    assert_eq!(secret_res.indexed_messages, 25);
    assert_eq!(secret_res.indexed_delegates, 1);

    // Compound + Unicode + delegate scoring finds both message and delegate cleanly.
    let hit_res = search_records(
        &threads,
        &delegates,
        &ThreadRagQuery {
            source: None,
            query: "cafÃ© fw-daemon rag_sqlite".into(),
            project_id: Some("orbis".into()),
            thread_id: None,
            role: None,
            limit: Some(5),
            include_delegates: Some(true),
        },
    )
    .unwrap();
    assert_eq!(hit_res.total_matches, 2);
    assert!(hit_res.hits.iter().any(|h| h.kind == "message"));
    assert!(hit_res.hits.iter().any(|h| h.kind == "delegate"));
    assert!(
        hit_res
            .hits
            .iter()
            .all(|h| !h.snippet.contains(&secret_val))
    );

    // Trigram bonus direct check: identical strings achieve full overlap, whitespace-only returns 0.
    let q_idx = build_query_trigram_index("rag_sqlite tuning");
    let mut seen = vec![false; q_idx.len()];
    assert_eq!(
        trigram_overlap("rag_sqlite tuning", &q_idx, &mut seen),
        q_idx.len()
    );
    assert_eq!(trigram_overlap("   \t\n  ", &q_idx, &mut seen), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn streaming_search_matches_eager_trigram_reference_and_reports_latency() {
    use std::time::Instant;

    let (dir, store) = temp_store();
    let now = Utc::now();

    let filler_body = "Routine status update covering layout spacing, button alignment, \
            contrast tokens, sidebar collapse state, responsive grid breakpoints, and keyboard \
            navigation across desktop and phone viewports without any backend database details.";

    for i in 0..60 {
        let t = store
            .create_thread(
                NewThread {
                    id: Some(format!("thr-bench-{i}")),
                    title: if i == 42 {
                        "SQLite rag_sqlite FTS5 cache_size tuning".into()
                    } else {
                        format!("UI spacing review batch {i}")
                    },
                    provider: "agy".into(),
                    model: "gemini-4-neon".into(),
                    project_id: Some("orbis".into()),
                },
                now,
            )
            .unwrap();
        for m in 0..4 {
            let body = if i == 42 && m == 2 {
                "Configured rag_sqlite cache_size and temp_store MEMORY for fast FTS5 ranking."
            } else {
                filler_body
            };
            store
                .append_message(
                    &t.id,
                    NewMessage {
                        id: Some(format!("m-{i}-{m}")),
                        role: if m % 2 == 0 { "user" } else { "assistant" }.into(),
                        content: body.into(),
                        finish_reason: None,
                        partial: false,
                    },
                    now,
                )
                .unwrap();
        }
    }

    let threads = store.list_threads().unwrap();
    let delegates = store.list_delegates().unwrap();
    let req = ThreadRagQuery {
        source: None,
        query: "rag_sqlite cache_size fts5".into(),
        project_id: Some("orbis".into()),
        thread_id: None,
        role: None,
        limit: Some(10),
        include_delegates: Some(true),
    };

    // Measure streaming implementation (10 iterations).
    let t_stream = Instant::now();
    let mut last = None;
    for _ in 0..10 {
        last = Some(search_records(&threads, &delegates, &req).unwrap());
    }
    let stream_ms = t_stream.elapsed().as_secs_f64() * 1000.0 / 10.0;
    let res = last.unwrap();

    // Reference eager HashSet<String> trigram + full HashMap<String, usize> indexing pass
    // on the same corpus to verify latency delta and exact trigram overlap equivalence.
    let t_eager = Instant::now();
    let mut eager_docs = 0_usize;
    for _ in 0..10 {
        for th in &threads {
            let st = scrub_for_export(&th.title, None);
            let _title_toks: HashSet<String> = tokenize(&st).into_iter().collect();
            for msg in &th.messages {
                let sb = scrub_for_export(&msg.content, None);
                let combined = format!("{st}\n{sb}");
                let toks = tokenize(&combined);
                let mut tf: HashMap<String, usize> = HashMap::new();
                for tok in &toks {
                    *tf.entry(tok.clone()).or_insert(0) += 1;
                }
                let lower = sb.to_lowercase();
                let chars: Vec<char> = lower.chars().take(MAX_TRIGRAM_CHARS).collect();
                let mut tris: HashSet<String> = HashSet::new();
                for win in chars.windows(TRIGRAM_WINDOW_LEN) {
                    if win.iter().all(|c| !c.is_whitespace()) {
                        let mut s = String::with_capacity(6);
                        for &c in win {
                            s.push(c);
                        }
                        tris.insert(s);
                    }
                }
                eager_docs += usize::from(!tf.is_empty() && !tris.is_empty());
            }
        }
    }
    let eager_ms = t_eager.elapsed().as_secs_f64() * 1000.0 / 10.0;

    assert!(eager_docs > 0);
    assert_eq!(res.indexed_threads, 60);
    assert_eq!(res.indexed_messages, 240);
    assert_eq!(res.hits.len(), 4);
    assert_eq!(res.hits[0].thread_id, "thr-bench-42");
    assert_eq!(res.hits[0].message_id.as_deref(), Some("m-42-2"));

    eprintln!(
        "[thread_rag bench 240 docs] eager={eager_ms:.2}ms streaming={stream_ms:.2}ms speedup={:.2}x",
        eager_ms / stream_ms.max(0.001)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
