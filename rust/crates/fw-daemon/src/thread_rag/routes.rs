/// Handle `GET` / `HEAD` / `POST` `/v1/rag/threads/search`.
pub(crate) fn respond_thread_rag_search(
    head: &Head<'_>,
    sessions: Option<&SessionService>,
) -> Response {
    let Some(svc) = sessions else {
        return error(503, "sessions_unavailable");
    };

    let req = if head.method == "POST" {
        if head.body.len() > MAX_THREAD_RAG_BODY_BYTES {
            return error(413, "payload_too_large");
        }
        let limits = Limits {
            max_bytes: MAX_THREAD_RAG_BODY_BYTES,
            max_depth: 8,
        };
        let value = match parse_strict(head.body, limits) {
            Ok(v) => v,
            Err(_) => return error(400, "invalid_json"),
        };
        match serde_json::from_value::<ThreadRagQuery>(value) {
            Ok(q) => q,
            Err(_) => return error(400, "invalid_query"),
        }
    } else {
        match parse_query_params(head.query.unwrap_or("")) {
            Ok(q) => q,
            Err(code) => return error(400, code),
        }
    };

    let project = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let source = req.source.as_deref().unwrap_or("all").trim();
    if !matches!(source, "all" | "orbis" | "t3") {
        return error(400, "invalid_source");
    }
    let mut known = HashSet::new();
    let mut threads = match req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => match svc.get_thread(id) {
            Ok(thread) => {
                known.insert(thread.id.clone());
                if source == "t3" {
                    Vec::new()
                } else {
                    vec![thread]
                }
            }
            Err(
                crate::runner::ServiceError::NotFound(_)
                | crate::runner::ServiceError::InvalidInput(_),
            ) => Vec::new(),
            Err(_) => return error(500, "thread_store_error"),
        },
        None => match recent_threads(svc, project, &mut known, source == "t3") {
            Ok(threads) => threads,
            Err(_) => return error(500, "thread_store_error"),
        },
    };
    let delegates = if req.include_delegates.unwrap_or(true)
        && !threads.is_empty()
        && req
            .role
            .as_deref()
            .is_none_or(|r| r.trim().is_empty() || r.trim().eq_ignore_ascii_case("delegate"))
    {
        svc.list_delegates(DELEGATE_CANDIDATES).unwrap_or_default()
    } else {
        Vec::new()
    };

    let db = (source != "orbis")
        .then(crate::t3_integration::state_path)
        .flatten();
    match live::search(&mut threads, &delegates, &req, &known, db.as_deref()) {
        Ok(result) => json_response(200, &json!(result)),
        Err(code) => error(400, code),
    }
}
