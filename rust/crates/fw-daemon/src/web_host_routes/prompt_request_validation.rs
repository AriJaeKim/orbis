//! Validate a prompt, handle replay and finish requests that bypass direct execution.

use super::*;

use std::ops::ControlFlow::{self, Break, Continue};

fn replay_worker(worker: &crate::threads::DelegateRun, prompt_id: Option<String>, phase: impl serde::Serialize) -> Response {
    json_response(200, &json!({
        "schema_version": SCHEMA_VERSION, "prompt_id": prompt_id.as_ref().unwrap_or(&worker.id),
        "replayed": true, "run_id": worker.id, "reply": prompt_dispatch::receipt(worker),
        "phase": phase, "ok": true, "accepted": true,
    }))
}

// Mobile consumes the recorded assistant message on success. Resolve it
// from the original thread instead of copying its text into the receipt DB.
fn recorded_replay(
    mut response: Response, config: Option<&WebHostConfig>, req: &PromptRequest,
    phase: Option<crate::execution_journal::Phase>,
) -> Response {
    let Ok(mut data) = serde_json::from_slice::<Value>(&response.body) else { return response };
    if let Some(phase) = phase {
        data["phase"] = json!(phase);
    }
    if let (Some(key), Some(thread)) = (&req.client_request_id, &req.thread_id) {
        crate::idempotency_receipts::project_steer(&mut data, key, thread);
    }
    if req.record_in_thread
        && let Some(cfg) = config
        && let Some(thread) = req.thread_id.as_deref()
        && data["ok"] == true && data["thread_id"] == thread
        && let Some(turn) = cfg.journal.as_ref().and_then(|j| j.lookup(data["prompt_id"].as_str()?))
        && turn["thread_id"] == thread
        && let Some(reply_id) = turn["reply_id"].as_str()
        && let Some(store) = cfg.prompt_threads.as_ref().and_then(|s| s.lock().ok())
        && let Ok(record) = store.get_thread(thread)
        && let Some(message) = record.messages.iter().find(|m| m.role == "assistant" && m.id == reply_id)
    {
        data["reply"] = json!(message.content);
    }
    response.replace_json(&data);
    response
}

pub(super) struct ValidatedPrompt {
    pub req: PromptRequest,
    pub options: PromptOptions,
}

pub(super) struct PromptOptions {
    pub delegate_mode: Option<&'static str>,
    pub max_agents: Option<String>,
    pub device_tier_override: Option<DeviceTier>,
    pub prompt_id: Option<String>,
    pub thread_id: Option<String>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate request field or policy input"
)]
pub(super) fn validate_prompt(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    services: PromptServices<'_>,
    ad_hoc_store: Option<&crate::ad_hoc::AdHocStore>,
    feature_requests: Option<&crate::feature_requests::FeatureRequestStore>,
    recovery: Option<&HeldPrompt>,
    turn: &mut PromptTurn<'_>,
) -> ControlFlow<Response, ValidatedPrompt> {
    let PromptServices {
        config,
        auto_policy,
        provider_eval,
        now,
    } = services;
    if query.is_some_and(|q| !q.is_empty()) {
        return Break(error(400, "unknown_query_parameter"));
    }
    if body.is_empty() {
        return Break(error(400, "empty_body"));
    }
    let uploads_dir = config.and_then(|cfg| cfg.uploads_dir.as_deref());
    let max_body_bytes = if uploads_dir.is_some() {
        MAX_PROMPT_WITH_IMAGES_BODY_BYTES
    } else {
        MAX_PROMPT_BODY_BYTES
    };
    if body.len() > max_body_bytes {
        return Break(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes: max_body_bytes,
        ..Limits::default()
    };
    let mut parsed_value = match parse_strict(body, limits) {
        Ok(v) => v,
        Err(_) => return Break(error(400, "invalid_json")),
    };
    if let Some(Value::String(id)) = parsed_value.get_mut("thread_id") {
        *id = id.trim().to_owned();
    }
    // serde_json preserves insertion order here. Use the same canonical object
    // ordering as SQLite, but still recognize existing order-sensitive tickets.
    let fingerprint = parsed_value.get("client_request_id").map(|_| {
        let legacy = crate::execution_journal::digest(&parsed_value)?;
        let mut canonical = parsed_value.clone();
        canonical.sort_all_objects();
        crate::execution_journal::digest(&canonical).map(|hash| (hash, legacy))
    });
    let has_prompt_id = parsed_value.get("prompt_id").is_some_and(Value::is_string);
    let payload_hash = (has_prompt_id || fingerprint.is_some())
        .then(|| durable_turn::payload_sha256(&parsed_value));
    if has_prompt_id {
        turn.payload_sha256.clone_from(&payload_hash);
    }
    let mut req: PromptRequest = match serde_json::from_value(parsed_value) {
        Ok(v) => v,
        Err(_) => return Break(error(400, "invalid_request")),
    };
    turn.new_thread = match prompt_new_thread::assign_id(&mut req) {
        Ok(id) => id,
        Err(response) => return Break(response),
    };
    normalize_request_project(&mut req.project);
    if let Some(target) = req.target_node.as_deref()
        && (target != "auto" || req.read_only != Some(true) || req.thread_id.is_none()
            || req.project.is_some() || !req.touched_paths.is_empty() || req.task_packet.is_some()
            || req.history.as_ref().is_some_and(|h| !h.is_empty()) || !req.attachments.is_empty()
            || req.ad_hoc == Some(true) || req.save_to_backlog == Some(true)
            || !crate::http::peer_export::portable(&req.prompt)) {
        return Break(error(400, "portable_prompt_required"));
    }
    if req.prompt.trim().is_empty() {
        return Break(error(400, "empty_prompt"));
    }
    if req.prompt.len() > MAX_PROMPT_BODY_BYTES {
        return Break(error(413, "payload_too_large"));
    }
    if req.core_id.is_some() && (req.ad_hoc == Some(true) || req.save_to_backlog == Some(true)) {
        return Break(error(400, "core_requires_direct_dispatch"));
    }
    if recovery.is_none()
        && let Some(key) = req.client_request_id.as_deref()
    {
        use crate::execution_journal::{Admission, Ticket};
        let dir = config
            .and_then(|c| c.prompt_threads.as_ref())
            .and_then(|threads| {
                threads
                    .lock()
                    .ok()
                    .map(|store| store.state_dir().to_owned())
            })
            .or_else(|| config.and_then(|c| c.core_dir.clone()));
        let scope = format!("prompt/{}", req.thread_id.as_deref().unwrap_or_default());
        let (Some(dir), Some(Ok((hash, legacy))), Ok(digest)) =
            (dir, fingerprint, crate::execution_journal::digest(&(&scope, key)))
        else {
            return Break(error(503, "execution_journal_unavailable"));
        };
        let Some(payload_hash) = payload_hash else {
            return Break(error(400, "invalid_request"));
        };
        // SQLite guards the full 24h window. A matching claim may predate a
        // crash, so consult the execution journal without creating a new ticket.
        let cached = match crate::idempotency_receipts::Claim::begin(&dir, &scope, key, &payload_hash) {
            Ok(claim) => {
                turn.replay_claim = Some(claim);
                None
            }
            Err(response) if response.status == 202 || response.header("X-Orbis-Idempotent-Replay").is_some() => Some(response),
            Err(response) => return Break(response),
        };
        const PREFIX: &str = "prompt-";
        let root = format!("{PREFIX}{}", &digest[..crate::threads::MAX_ID_LEN - PREFIX.len()]);
        let admission = if cached.is_some() {
            Ticket::prior_receipt(&dir, &scope, key, &hash)
        } else {
            Ticket::begin_submitted(&dir, &scope, key, &hash, &root, None).map(Some)
        };
        let admission = match admission {
            Ok(Some(Admission::Conflict)) if legacy != hash => {
                match Ticket::prior_receipt(&dir, &scope, key, &legacy) {
                    Ok(None) => Ok(Some(Admission::Conflict)),
                    result => result,
                }
            }
            result => result,
        };
        let (ticket, prior) = match admission {
            Ok(Some(Admission::New(ticket))) => (Some(ticket), None),
            Ok(Some(Admission::Replay(r))) => (None, Some(r)),
            Ok(None) => (None, None),
            Ok(Some(Admission::Conflict)) => return Break(error(409, "client_request_id_conflict")),
            _ => return Break(error(503, "execution_journal_unavailable")),
        };
        // The worker outlives journal pruning and has the authoritative run ID.
        if let Some(host) = &turn.delegation {
            let run = prior.as_ref().map_or(root.as_str(), |r| &r.root);
            match host.sessions.get_delegate(run) {
                Ok(worker) if req.thread_id.as_deref() == Some(&worker.parent_thread_id) => {
                    // A legacy worker without a fingerprint needs a matching journal entry.
                    if worker.prompt_fingerprint.as_ref()
                        .map_or(prior.is_none(), |stored| stored != &hash && stored != &legacy)
                    {
                        if let Some(t) = ticket { let _ = t.release(); }
                        return Break(error(409, "client_request_id_conflict"));
                    }
                    if let Some(t) = ticket { let _ = t.confirm(200); }
                    let phase = prior.map_or(crate::execution_journal::Phase::Confirmed, |r| r.phase);
                    return Break(replay_worker(&worker, req.prompt_id, phase));
                }
                Err(crate::runner::ServiceError::NotFound(_)) => {}
                _ => {
                    if let Some(t) = ticket { let _ = t.release(); }
                    return Break(error(503, "execution_journal_unavailable"));
                }
            }
        }
        if let Some(r) = prior {
            // A completed receipt augments the journal with delivery metadata.
            // Never let an older cached error mask an unknown execution outcome.
            if r.phase == crate::execution_journal::Phase::Confirmed
                && let Some(response) = cached
                && response.header("X-Orbis-Idempotent-Replay").is_some()
            {
                return Break(recorded_replay(response, config, &req, Some(r.phase)));
            }
            if r.phase == crate::execution_journal::Phase::Submitted {
                // Submission precedes busy checks and delivery. Only a durable worker
                // or a confirmed receipt above can acknowledge this request.
                return Break(json_response(202, &json!({
                    "schema_version": SCHEMA_VERSION, "prompt_id": req.prompt_id.unwrap_or(r.root),
                    "client_request_id": key, "phase": r.phase, "replayed": true, "accepted": false,
                })));
            }
            return Break(json_response(r.status.unwrap_or(202), &json!({
                "schema_version": SCHEMA_VERSION, "prompt_id": req.prompt_id.unwrap_or(r.root),
                "phase":r.phase, "replayed": true
            })));
        }
        if let Some(response) = cached {
            return Break(recorded_replay(response, config, &req, None));
        }
        turn.delegate_id = Some(root.clone());
        turn.prompt_fingerprint = Some(hash);
        req.prompt_id.get_or_insert(root);
        turn.receipt = ticket;
    }
    let wants_adhoc = req.ad_hoc == Some(true);
    let wants_backlog = req.save_to_backlog == Some(true);
    // Validate the explicit request mode before any branch so ad-hoc and backlog sends cannot
    // smuggle an invalid value. Ad-hoc runs have no permission-mode plumbing, so naming any
    // mode there, even `default`, is refused instead of silently ignored.
    match resolve_claude_permission_mode(req.permission_mode.as_deref(), None) {
        Err(()) => return Break(error(400, INVALID_PERMISSION_MODE_ERROR)),
        Ok(Some(_)) if wants_adhoc => {
            return Break(error(400, "permission_mode_unsupported_for_ad_hoc"));
        }
        Ok(_) => {}
    }
    // Detached jobs cannot carry structured dispatch metadata. Never drop it silently.
    if (wants_adhoc || wants_backlog)
        && (req.task_packet.is_some() || req.touches_ml.is_some() || req.prompt_context.is_some())
    {
        return Break(error(400, "invalid_request"));
    }
    if wants_adhoc && wants_backlog {
        return Break(error(400, "invalid_request"));
    }
    if req.record_in_thread && wants_backlog {
        return Break(error(400, "invalid_request"));
    }
    // Ad-Hoc always dispatches to a new detached thread, so it supersedes `record_in_thread`
    // (recording into an existing thread) instead of rejecting the send.
    if wants_backlog {
        let Some(fr_store) = feature_requests else {
            return Break(error(503, "feature_requests_unavailable"));
        };
        let project_id = req
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_owned();
        return Break(crate::backlog::save_prompt(
            &mut turn.mutated,
            fr_store,
            project_id,
            req.prompt,
            req.thread_id,
        ));
    }
    if wants_adhoc {
        let adhoc_req = crate::ad_hoc::AdHocCreateRequest {
            thread_limit: Some(thread_permission_limit(req.thread_id.as_deref(), config)),
            prompt: req.prompt,
            provider: req.provider,
            model: req.model.or(req.resolved_model),
            effort: req.effort,
            project: req.project,
            attachments: req.attachments,
            touched_paths: req.touched_paths,
            prompt_id: req.prompt_id,
            rag_auto_inject: req.rag_auto_inject,
            mode: if req.read_only == Some(true) { Some("read_only".into()) } else { req.mode },
            device_tier: req.device_tier,
        };
        return Break(crate::ad_hoc::spawn_adhoc_tracked(
            &mut turn.mutated,
            ad_hoc_store,
            adhoc_req,
            snap,
            config,
            auto_policy,
            provider_eval,
            now,
        ));
    }
    if req.attachments.len() > MAX_PROMPT_ATTACHMENTS {
        return Break(error(400, "too_many_attachments"));
    }
    if req.attachments.iter().any(Value::is_null) {
        return Break(error(400, "invalid_attachment"));
    }
    if req.touched_paths.len() > MAX_CLASSIFY_TOUCHED_PATHS {
        return Break(error(400, "too_many_touched_paths"));
    }
    if req
        .touched_paths
        .iter()
        .any(|p| p.len() > MAX_TOUCHED_PATH_LEN || p.bytes().any(|b| b.is_ascii_control()))
    {
        return Break(error(400, "invalid_touched_path"));
    }

    if let Some(env_val) = req.env.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && !valid_prompt_meta_field(env_val, MAX_PROMPT_META_FIELD_LEN)
    {
        return Break(error(400, "invalid_env"));
    }

    if let Some(mode_val) = req.mode.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && !valid_prompt_mode(mode_val)
    {
        return Break(error(400, "invalid_mode"));
    }

    let delegate_mode = match parse_delegate_mode(req.delegate_mode.as_deref()) {
        Ok(mode) => mode,
        Err((status, code)) => return Break(error(status, code)),
    };
    let max_agents = match parse_max_agents(req.max_agents.as_deref()) {
        Ok(agents) => agents,
        Err((status, code)) => return Break(error(status, code)),
    };

    let device_tier_override = match req
        .device_tier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match DeviceTier::parse(raw) {
            Some(tier) => Some(tier),
            None => return Break(error(400, "invalid_device_tier")),
        },
        None => None,
    };

    let prompt_id = match req
        .prompt_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if !is_valid_thread_output_id(raw) {
                return Break(error(400, "invalid_prompt_id"));
            }
            Some(raw.to_owned())
        }
        None if req.asynchronous => match crate::storage::nonce() {
            Ok(id) => Some(id),
            Err(_) => return Break(error(503, "prompt_id_unavailable")),
        },
        None => None,
    };

    let thread_id = match req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if !is_valid_thread_output_id(raw) {
                return Break(error(400, "invalid_thread_id"));
            }
            Some(raw.to_owned())
        }
        None => None,
    };

    if req.asynchronous {
        if thread_id.is_none() {
            return Break(error(400, "async_requires_thread"));
        }
        if !config.is_some_and(|cfg| cfg.journal.is_some() && cfg.accept_prompt.is_some()) {
            return Break(error(503, "async_unavailable"));
        }
        if !req.record_in_thread {
            req.log_in_thread = true;
        }
    }
    Continue(ValidatedPrompt {
        req,
        options: PromptOptions {
            delegate_mode,
            max_agents,
            device_tier_override,
            prompt_id,
            thread_id,
        },
    })
}

#[test]
fn idempotency_receipts_restart_recovers_live_worker_before_unfinished_claim() {
    use crate::threads::{DelegateLineage, DelegateState, NewDelegate, NewThread, ThreadStore};
    let dir = crate::storage::tests::TempDir::new("receipt-worker-restart");
    let mut cfg = WebHostConfig::new();
    cfg.core_dir = Some(dir.path().to_owned());
    let body = br#"{"client_request_id":"restart","thread_id":"parent","prompt":"go"}"#;
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
    let now = Utc::now();
    let mut turn = PromptTurn::default();
    let services = PromptServices { config: Some(&cfg), auto_policy: None, provider_eval: None, now };
    assert!(validate_prompt(None, body, &snap, services, None, None, None, &mut turn).is_continue());
    let id = turn.delegate_id.clone().unwrap();
    let store = ThreadStore::open(dir.path()).unwrap();
    let model = crate::dispatch_eval::ASTRA_MODEL;
    store.create_thread(NewThread {
        id: Some("parent".into()), title: "Test".into(), provider: "codex".into(),
        model: model.into(), project_id: None,
    }, now).unwrap();
    store.create_delegate_with_lineage(NewDelegate {
        id: Some(id.clone()), parent_thread_id: "parent".into(), provider: "codex".into(),
        model: model.into(), worktree: None,
    }, Some(DelegateLineage {
        prompt_fingerprint: turn.prompt_fingerprint.clone(), seat_id: None, root_task_id: None,
        parent_run_id: None, delegation_depth: 1, task_packet: None, checkpoint: None,
        capability_grant: fw_contract::delegation_contract::CapabilityGrant::WORKER_DEFAULT,
    }), now).unwrap();
    let worker = store.transition_delegate(&id, DelegateState::Working, None, now).unwrap();
    // Simulate a crash after launch, without PromptTurn::finish.
    drop((turn, cfg, store));
    let sessions = crate::runner::SessionService::without_runner(ThreadStore::open(dir.path()).unwrap());
    let mut cfg = WebHostConfig::new();
    cfg.core_dir = Some(dir.path().to_owned());
    let delegation = crate::http::PromptDelegation {
        sessions: &sessions, live: None, telemetry: None, balancer: None,
    };
    let reply = respond_with_delegation(None, body, &snap, Some(&cfg), None, None, None, None,
        now, Some(delegation));
    let data: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply.status, 200, "{data}");
    assert_eq!(data["phase"], "submitted");
    assert_eq!(data["accepted"], true);
    assert_eq!(data["run_id"], id);
    assert_eq!(data["reply"], prompt_dispatch::receipt(&worker));
    assert_eq!(data["replayed"], true);
}

#[test]
fn idempotency_receipts_dispatched_5xx_keeps_unknown_fence() {
    let dir = crate::storage::tests::TempDir::new("receipt-unknown");
    let mut cfg = WebHostConfig::new();
    cfg.core_dir = Some(dir.path().to_owned());
    let body = br#"{"client_request_id":"lost","prompt":"go"}"#;
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
    let now = Utc::now();
    let mut turn = PromptTurn::default();
    let services = PromptServices { config: Some(&cfg), auto_policy: None, provider_eval: None, now };
    assert!(validate_prompt(None, body, &snap, services, None, None, None, &mut turn).is_continue());
    let replay = respond_api_prompt(None, body, &snap, Some(&cfg), now);
    let provisional: Value = serde_json::from_slice(&replay.body).unwrap();
    assert_eq!(replay.status, 202, "{provisional}");
    assert_eq!(provisional["phase"], "submitted");
    assert_eq!(provisional["accepted"], false);
    turn.dispatched = true;
    turn.finish(&error(502, "outcome_unknown"));
    let response = respond_api_prompt(None, body, &snap, Some(&cfg), now);
    assert_eq!(response.status, 202);
    let data: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(data["phase"], "outcome_unknown");
    let hash = durable_turn::payload_sha256(&serde_json::from_slice(body).unwrap());
    let pending = crate::idempotency_receipts::Claim::begin(dir.path(), "prompt/", "lost", &hash);
    assert_eq!(pending.err().unwrap().status, 202);
}
