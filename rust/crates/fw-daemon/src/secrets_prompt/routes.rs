/// Handle `POST /v1/secrets/request`.
pub(crate) fn respond_request(
    head: &Head<'_>,
    store: &SecretPromptStore,
    shutdown: Option<&AtomicBool>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    let parsed = match parse_request_body(head.body) {
        Ok(p) => p,
        Err(code) => return error(400, code),
    };
    let Ok(rand_hex) = nonce() else {
        return error(500, "nonce_unavailable");
    };
    let request_id = format!("sec_{rand_hex}");
    let created_at = now.to_rfc3339();
    let expires_at = (now + ChronoDuration::seconds(parsed.timeout_secs as i64)).to_rfc3339();
    let now_mono = Instant::now();
    let deadline = now_mono + Duration::from_secs(parsed.timeout_secs);
    let meta = PendingSecretMetadata {
        request_id: request_id.clone(),
        label: parsed.label,
        hint: parsed.hint,
        delivery: parsed.delivery,
        created_at,
        expires_at,
    };

    let mut guard = store
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    SecretPromptStore::sweep_locked(&mut guard, now_mono);
    let pending_count = guard
        .entries
        .values()
        .filter(|e| matches!(e.state, EntryState::Pending))
        .count();
    if pending_count >= MAX_PENDING_SECRET_REQUESTS {
        return error(429, "too_many_pending_secrets");
    }
    guard.entries.insert(
        request_id.clone(),
        SecretEntry {
            meta: meta.clone(),
            deadline,
            state: EntryState::Pending,
        },
    );

    if !parsed.wait {
        drop(guard);
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "status": "pending",
                "request_id": meta.request_id,
                "label": meta.label,
                "hint": meta.hint,
                "delivery": meta.delivery,
                "created_at": meta.created_at,
                "expires_at": meta.expires_at,
            }),
        );
    }

    loop {
        if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            if let Some(removed) = guard.entries.remove(&request_id)
                && let EntryState::FulfilledFile { file_path, .. } = removed.state
            {
                let _ = std::fs::remove_file(file_path);
            }
            return error(503, "daemon_shutting_down");
        }
        let resolved = match guard.entries.get(&request_id).map(|e| &e.state) {
            Some(EntryState::Pending) => None,
            Some(_) => guard.entries.remove(&request_id),
            None => {
                // Any other request can sweep the expired entry before this waiter wakes.
                let expired = Instant::now() >= deadline;
                return json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": false,
                        "status": if expired { "timed_out" } else { "cancelled" },
                        "request_id": request_id,
                    }),
                );
            }
        };
        if let Some(entry) = resolved {
            drop(guard);
            return entry_to_response(&request_id, entry);
        }
        let now_loop = Instant::now();
        if now_loop >= deadline {
            guard.entries.remove(&request_id);
            return json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": false,
                    "status": "timed_out",
                    "request_id": request_id,
                }),
            );
        }
        let wait_for = deadline.saturating_duration_since(now_loop).min(WAIT_TICK);
        let (next_guard, _) = store
            .cv
            .wait_timeout(guard, wait_for)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next_guard;
    }
}

fn entry_to_response(request_id: &str, entry: SecretEntry) -> Response {
    match entry.state {
        EntryState::FulfilledFile { file_path, .. } => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "status": "fulfilled",
                "request_id": request_id,
                "delivery": DeliveryMode::File.as_str(),
                "file_path": file_path,
            }),
        ),
        EntryState::FulfilledToken { mut secret, .. } => {
            let Some(buf) = secret.take() else {
                return error(410, "secret_already_consumed");
            };
            match buf.take_string() {
                Ok(mut value) => {
                    let resp = json_response(
                        200,
                        &json!({
                            "schema_version": SCHEMA_VERSION,
                            "ok": true,
                            "status": "fulfilled",
                            "request_id": request_id,
                            "delivery": DeliveryMode::Token.as_str(),
                            "value": value,
                        }),
                    );
                    // Best-effort scrub of local owned string immediately after serialization.
                    let mut bytes = std::mem::take(&mut value).into_bytes();
                    bytes.fill(0);
                    std::hint::black_box(&bytes);
                    resp
                }
                Err(code) => error(500, code),
            }
        }
        EntryState::Cancelled { .. } => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "status": "cancelled",
                "request_id": request_id,
            }),
        ),
        EntryState::Pending => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "status": "pending",
                "request_id": request_id,
            }),
        ),
    }
}

/// Handle `GET /v1/secrets/pending`.
pub(crate) fn respond_pending(head: &Head<'_>, store: &SecretPromptStore) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    let pending = store.list_pending();
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "count": pending.len(),
            "pending": pending,
        }),
    )
}

/// Handle `POST /v1/secrets/{id}/submit`.
pub(crate) fn respond_submit(head: &Head<'_>, id: &str, store: &SecretPromptStore) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if !is_valid_request_id(id) {
        return error(400, "invalid_request_id");
    }
    if head.body.is_empty() {
        return error(400, "invalid_json");
    }
    let val = match parse_strict(
        head.body,
        Limits {
            max_bytes: MAX_SECRET_SUBMIT_BODY_BYTES,
            ..Limits::default()
        },
    ) {
        Ok(v) => v,
        Err(_) => return error(400, "invalid_json"),
    };
    let raw: RawSecretSubmit = match serde_json::from_value(val) {
        Ok(r) => r,
        Err(_) => return error(400, "invalid_payload"),
    };
    if raw.value.is_empty() {
        return error(400, "empty_secret");
    }
    let secret = SecretBuf::new(raw.value.into_bytes());

    let now_mono = Instant::now();
    let delivery = {
        let mut guard = store
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        SecretPromptStore::sweep_locked(&mut guard, now_mono);
        let Some(entry) = guard.entries.get(id) else {
            return error(404, "secret_request_not_found");
        };
        if !matches!(entry.state, EntryState::Pending) {
            return error(409, "secret_request_not_pending");
        }
        entry.meta.delivery
    };

    match delivery {
        DeliveryMode::File => {
            let dir = store.resolved_temp_dir();
            let path = match write_private_secret_file(&dir, &secret) {
                Ok(p) => p,
                Err(_) => return error(500, "secret_file_write_failed"),
            };
            // Drop & zeroize plaintext immediately after flushing to the private file.
            drop(secret);
            let mut guard = store
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = guard.entries.get_mut(id) else {
                let _ = fs::remove_file(&path);
                return error(404, "secret_request_not_found");
            };
            if !matches!(entry.state, EntryState::Pending) {
                let _ = fs::remove_file(&path);
                return error(409, "secret_request_not_pending");
            }
            entry.state = EntryState::FulfilledFile {
                file_path: path.to_string_lossy().into_owned(),
                resolved_at: Instant::now(),
            };
            store.cv.notify_all();
            json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "status": "submitted",
                    "request_id": id,
                    "delivery": DeliveryMode::File.as_str(),
                }),
            )
        }
        DeliveryMode::Token => {
            let mut guard = store
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            SecretPromptStore::sweep_locked(&mut guard, Instant::now());
            let Some(entry) = guard.entries.get_mut(id) else {
                return error(404, "secret_request_not_found");
            };
            if !matches!(entry.state, EntryState::Pending) {
                return error(409, "secret_request_not_pending");
            }
            entry.state = EntryState::FulfilledToken {
                secret: Some(secret),
                resolved_at: Instant::now(),
            };
            store.cv.notify_all();
            json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "status": "submitted",
                    "request_id": id,
                    "delivery": DeliveryMode::Token.as_str(),
                }),
            )
        }
    }
}

/// Handle `POST /v1/secrets/{id}/cancel`.
pub(crate) fn respond_cancel(head: &Head<'_>, id: &str, store: &SecretPromptStore) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if !is_valid_request_id(id) {
        return error(400, "invalid_request_id");
    }
    if let Err(code) = parse_optional_empty_body(head.body) {
        return error(400, code);
    }
    let now_mono = Instant::now();
    let mut guard = store
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    SecretPromptStore::sweep_locked(&mut guard, now_mono);
    let Some(entry) = guard.entries.get_mut(id) else {
        return error(404, "secret_request_not_found");
    };
    if !matches!(entry.state, EntryState::Pending) {
        return error(409, "secret_request_not_pending");
    }
    entry.state = EntryState::Cancelled {
        resolved_at: Instant::now(),
    };
    store.cv.notify_all();
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "status": "cancelled",
            "request_id": id,
        }),
    )
}

/// Handle `POST /v1/secrets/{id}/consume` for non-blocking (`wait: false`) callers.
pub(crate) fn respond_consume(head: &Head<'_>, id: &str, store: &SecretPromptStore) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if !is_valid_request_id(id) {
        return error(400, "invalid_request_id");
    }
    if let Err(code) = parse_optional_empty_body(head.body) {
        return error(400, code);
    }
    let now_mono = Instant::now();
    let mut guard = store
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    SecretPromptStore::sweep_locked(&mut guard, now_mono);
    let Some(entry) = guard.entries.get(id) else {
        return error(404, "secret_request_not_found");
    };
    if matches!(entry.state, EntryState::Pending) {
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "status": "pending",
                "request_id": id,
            }),
        );
    }
    let removed = guard.entries.remove(id).expect("checked entry exists");
    drop(guard);
    entry_to_response(id, removed)
}
