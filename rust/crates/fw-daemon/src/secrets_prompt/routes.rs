/// Dispatch from an owning HTTP buffer after preflight. Wipe headers and
/// body even on malformed input, authorization failure or early return.
/// The legacy borrowed Head interface cannot clear its caller's allocation.
#[allow(dead_code)] // HTTP connection integration.
pub(crate) fn with_secret_head(
    raw: &mut Vec<u8>,
    respond: impl FnOnce(&Head<'_>) -> Response,
) -> Response {
    let bytes = Zeroizing::new(std::mem::take(raw));
    match fw_http_proto::parse_head(&bytes) {
        Ok(head) => respond(&head),
        Err(response) => response,
    }
}

// The existing router authenticates before dispatch. The HTTP connection
// integration additionally supplies socket/proxy and caller-policy verdicts.
fn machine_headers(head: &Head<'_>) -> bool {
    fw_http_proto::is_strict_loopback_host(head.host)
        && head.cookie.is_none()
        && head.origin.is_none()
        && !head.secure_cookie
        && head.authorization.is_some_and(|header| {
            header.split_once(' ').is_some_and(|(scheme, value)| {
                scheme.eq_ignore_ascii_case("bearer")
                    && crate::bearer::is_token68(value)
                    && !value.starts_with(fw_contract::capabilities::SCOPED_TOKEN_PREFIX)
            })
        })
}

#[allow(dead_code)] // HTTP connection integration, before request or consume.
pub(crate) fn authorize_requester(
    head: &Head<'_>,
    token: Option<&crate::bearer::BearerToken>,
    remote_or_forwarded: bool,
    caller_allowed: bool,
) -> Result<(), Response> {
    use fw_auth::browser::Browser;
    if !remote_or_forwarded
        && caller_allowed
        && machine_headers(head)
        && token.is_some_and(|t| {
            !matches!(
                t.browser,
                Browser::Peer(..) | Browser::Paired(_) | Browser::Session(_) | Browser::Device(_)
            ) && t.authorizes(head.authorization)
        })
    {
        Ok(())
    } else {
        Err(error(403, "local_bearer_required"))
    }
}

pub(crate) fn respond_request(
    head: &Head<'_>,
    store: &SecretPromptStore,
    shutdown: Option<&AtomicBool>,
    now: DateTime<Utc>,
) -> Response {
    respond_request_guarded(
        head,
        store,
        shutdown,
        now,
        RequestContext {
            verified_run: None,
            active: Arc::new(|| true),
        },
    )
}

pub(crate) fn respond_request_guarded(
    head: &Head<'_>,
    store: &SecretPromptStore,
    shutdown: Option<&AtomicBool>,
    now: DateTime<Utc>,
    context: RequestContext,
) -> Response {
    if !machine_headers(head) {
        return error(403, "local_bearer_required");
    }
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
    let mut claim = Zeroizing::new(String::new());
    let owner = if parsed.wait {
        DeliveryOwner::WaitingConnection
    } else {
        let mut bytes = Zeroizing::new([0u8; 32]);
        if getrandom::fill(bytes.as_mut()).is_err() {
            return error(500, "nonce_unavailable");
        }
        *claim = hex::encode(bytes.as_slice());
        DeliveryOwner::Polling {
            claim_digest: Sha256::digest(claim.as_bytes()).into(),
        }
    };
    let deadline = Instant::now() + Duration::from_secs(parsed.timeout_secs);
    let meta = PendingSecretMetadata {
        request_id: request_id.clone(),
        label: parsed.label,
        hint: parsed.hint,
        delivery: parsed.delivery,
        created_at: now.to_rfc3339(),
        expires_at: (now + ChronoDuration::seconds(parsed.timeout_secs as i64)).to_rfc3339(),
        thread_id: None,
        run_id: None,
    };
    let wake = Arc::new(Condvar::new());
    let stopped = || shutdown.is_some_and(|flag| flag.load(Ordering::Acquire));
    let expired = store.lock().sweep(Instant::now());
    drop(expired);
    let mut guard = store.lock();
    if guard.stopped || stopped() || !(context.active)() {
        return error(503, "secret_request_stopped");
    }
    if guard.entries.len() >= MAX_SECRET_ENTRIES
        || guard
            .entries
            .values()
            .filter(|e| e.state.unresolved())
            .count()
            >= MAX_PENDING_SECRET_REQUESTS
    {
        return error(429, "too_many_pending_secrets");
    }
    if parsed.wait
        && guard
            .entries
            .values()
            .filter(|e| matches!(e.owner, DeliveryOwner::WaitingConnection))
            .count()
            >= MAX_CONCURRENT_SECRET_WAITS
    {
        return error(429, "secret_wait_busy");
    }
    if guard.entries.contains_key(&request_id) || store.ensure_timer(&mut guard).is_err() {
        return error(503, "secret_request_unavailable");
    }
    guard.entries.insert(
        request_id.clone(),
        SecretEntry {
            meta: meta.clone(),
            deadline,
            state: EntryState::Pending,
            owner,
            binding: context
                .verified_run
                .map(|(thread_id, run_id)| PromptBinding { thread_id, run_id }),
            active: context.active,
            wake: wake.clone(),
        },
    );
    if !parsed.wait {
        drop(guard);
        #[derive(Serialize)]
        struct Created<'a> {
            schema_version: u8,
            ok: bool,
            status: &'static str,
            claim: &'a str,
            #[serde(flatten)]
            meta: PendingSecretMetadata,
        }
        return private_json(&Created {
            schema_version: SCHEMA_VERSION,
            ok: true,
            status: "pending",
            claim: &claim,
            meta,
        });
    }
    loop {
        if guard.stopped || stopped() {
            let removed = guard.entries.remove(&request_id);
            drop(guard);
            drop(removed);
            return error(503, "daemon_shutting_down");
        }
        let now = Instant::now();
        match guard.entries.get(&request_id) {
            Some(entry) if (entry.active)() && !entry.expired(now) => {
                if !entry.state.unresolved() {
                    let resolved = guard.entries.remove(&request_id).unwrap();
                    drop(guard);
                    return entry_to_response(&request_id, resolved);
                }
            }
            _ => {
                let removed = guard.entries.remove(&request_id);
                drop(guard);
                drop(removed);
                return status_response(
                    &request_id,
                    if now >= deadline {
                        "timed_out"
                    } else {
                        "cancelled"
                    },
                );
            }
        }
        guard = wake
            .wait_timeout(
                guard,
                deadline.saturating_duration_since(now).min(WAIT_TICK),
            )
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
}

// Serialize straight to the transport buffer, without a second plaintext Value.
fn private_json(value: &impl Serialize) -> Response {
    let mut body = Vec::with_capacity(MAX_SECRET_SUBMIT_BODY_BYTES + 1024);
    if serde_json::to_writer(&mut body, value).is_err() {
        body.zeroize();
        return error(500, "secret_encoding_failed");
    }
    fw_http_proto::json_bytes_response(200, body)
}

fn status_response(id: &str, status: &str) -> Response {
    json_response(
        200,
        &json!({"schema_version": SCHEMA_VERSION, "ok": status == "pending",
        "status": status, "request_id": id}),
    )
}

fn entry_to_response(id: &str, entry: SecretEntry) -> Response {
    #[derive(Serialize)]
    struct Delivery<'a> {
        schema_version: u8,
        ok: bool,
        status: &'static str,
        request_id: &'a str,
        delivery: DeliveryMode,
        #[serde(skip_serializing_if = "Option::is_none")]
        file_path: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<&'a str>,
    }
    let mut result = Delivery {
        schema_version: SCHEMA_VERSION,
        ok: true,
        status: "fulfilled",
        request_id: id,
        delivery: entry.meta.delivery,
        file_path: None,
        value: None,
    };
    match entry.state {
        EntryState::FulfilledFile { file, .. } => {
            let Ok(path) = file.claim() else {
                return error(500, "secret_file_delivery_failed");
            };
            result.file_path = Some(&path);
            private_json(&result)
        }
        EntryState::FulfilledToken { secret, .. } => {
            let Ok(text) = std::str::from_utf8(&secret.0) else {
                return error(500, "invalid_utf8_secret");
            };
            result.value = Some(text);
            private_json(&result)
        }
        EntryState::Cancelled { .. } => status_response(id, "cancelled"),
        _ => status_response(id, "pending"),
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

fn check_action(head: &Head<'_>, id: &str) -> Result<(), Response> {
    if head.query.is_some() {
        return Err(error(400, "unexpected_query"));
    }
    if !is_valid_request_id(id) {
        return Err(error(400, "invalid_request_id"));
    }
    Ok(())
}

pub(crate) fn respond_submit(head: &Head<'_>, id: &str, store: &SecretPromptStore) -> Response {
    respond_submit_guarded(head, id, store, &|| true)
}

pub(crate) fn respond_submit_guarded(
    head: &Head<'_>,
    id: &str,
    store: &SecretPromptStore,
    still_authorized: &dyn Fn() -> bool,
) -> Response {
    submit_with_writer(head, id, store, still_authorized, write_private_secret_file)
}

fn submit_with_writer(
    head: &Head<'_>,
    id: &str,
    store: &SecretPromptStore,
    still_authorized: &dyn Fn() -> bool,
    write_file: impl FnOnce(&std::path::Path, &SecretBuf) -> std::io::Result<UnclaimedFile>,
) -> Response {
    if let Err(resp) = check_action(head, id) {
        return resp;
    }
    let secret = match action::<RawSecretSubmit>(head.body, MAX_SECRET_SUBMIT_BODY_BYTES) {
        Ok(raw) if !raw.value.0.is_empty() => raw.value,
        Ok(_) => return error(400, "empty_secret"),
        Err(resp) => return resp,
    };
    let mut reservation = [0u8; 16];
    if getrandom::fill(&mut reservation).is_err() {
        return error(500, "nonce_unavailable");
    }
    let delivery = {
        let mut guard = store.lock();
        let Some(entry) = guard.entries.get_mut(id) else {
            return error(404, "secret_request_not_found");
        };
        if !matches!(entry.state, EntryState::Pending) || entry.expired(Instant::now()) {
            return error(409, "secret_request_not_pending");
        }
        if !still_authorized() || !(entry.active)() {
            return error(403, "secret_request_denied");
        }
        entry.state = EntryState::Submitting { reservation };
        entry.meta.delivery
    };

    let written = match delivery {
        DeliveryMode::File => {
            let result = write_file(&store.temp_dir, &secret);
            drop(secret);
            result.map(|file| EntryState::FulfilledFile {
                file,
                resolved_at: Instant::now(),
            })
        }
        DeliveryMode::Token => Ok(EntryState::FulfilledToken {
            secret,
            resolved_at: Instant::now(),
        }),
    };
    // A cancelled, expired, or stopped reservation can never be resurrected.
    // The unclaimed file drops after the guard on every failed commit.
    let mut guard = store.lock();
    if guard.stopped {
        return error(503, "daemon_shutting_down");
    }
    let Some(entry) = guard.entries.get_mut(id) else {
        return error(404, "secret_request_not_found");
    };
    if !matches!(entry.state, EntryState::Submitting { reservation: current } if current == reservation)
    {
        return error(409, "secret_request_not_pending");
    }
    if !still_authorized() || !(entry.active)() || Instant::now() >= entry.deadline {
        entry.wake.notify_one();
        guard.entries.remove(id);
        return error(403, "secret_request_denied");
    }
    entry.state = match written {
        Ok(state) => state,
        Err(_) => {
            entry.state = EntryState::Pending;
            return error(500, "secret_file_write_failed");
        }
    };
    entry.wake.notify_one();
    drop(guard);
    json_response(
        200,
        &json!({"schema_version": SCHEMA_VERSION, "ok": true,
        "status": "submitted", "request_id": id, "delivery": delivery}),
    )
}

pub(crate) fn respond_cancel(head: &Head<'_>, id: &str, store: &SecretPromptStore) -> Response {
    respond_cancel_guarded(head, id, store, &|| true)
}

pub(crate) fn respond_cancel_guarded(
    head: &Head<'_>,
    id: &str,
    store: &SecretPromptStore,
    still_authorized: &dyn Fn() -> bool,
) -> Response {
    if let Err(resp) = check_action(head, id) {
        return resp;
    }
    if let Err(resp) = action::<EmptyActionBody>(head.body, MAX_SECRET_ACTION_BODY_BYTES) {
        return resp;
    }
    let mut guard = store.lock();
    if !still_authorized() {
        return error(403, "secret_request_denied");
    }
    let Some(entry) = guard.entries.get_mut(id) else {
        return error(404, "secret_request_not_found");
    };
    if entry.expired(Instant::now()) || matches!(entry.state, EntryState::Cancelled { .. }) {
        return error(409, "secret_request_not_pending");
    }
    let old = std::mem::replace(
        &mut entry.state,
        EntryState::Cancelled {
            resolved_at: Instant::now(),
        },
    );
    entry.wake.notify_one();
    drop(guard);
    drop(old);
    json_response(
        200,
        &json!({"schema_version": SCHEMA_VERSION, "ok": true,
        "status": "cancelled", "request_id": id}),
    )
}

pub(crate) fn respond_consume(head: &Head<'_>, id: &str, store: &SecretPromptStore) -> Response {
    if !machine_headers(head) {
        return error(403, "local_bearer_required");
    }
    if let Err(resp) = check_action(head, id) {
        return resp;
    }
    let claim = match action::<RawClaim>(head.body, MAX_SECRET_ACTION_BODY_BYTES) {
        Ok(raw) => raw.claim,
        Err(resp) => return resp,
    };
    let mut guard = store.lock();
    let Some(entry) = guard.entries.get(id) else {
        return error(404, "secret_request_not_found");
    };
    let DeliveryOwner::Polling { claim_digest } = &entry.owner else {
        return error(403, "secret_claim_denied");
    };
    if !crate::bearer::digest_eq(claim_digest, &claim.0) {
        return error(403, "secret_claim_denied");
    }
    drop(claim);
    if !(entry.active)() || entry.expired(Instant::now()) {
        let expired = guard.entries.remove(id);
        drop(guard);
        drop(expired);
        return error(404, "secret_request_not_found");
    }
    if entry.state.unresolved() {
        return status_response(id, "pending");
    }
    let entry = guard.entries.remove(id).unwrap();
    drop(guard);
    entry_to_response(id, entry)
}
