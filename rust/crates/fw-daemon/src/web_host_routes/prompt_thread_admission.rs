//! Resolve thread routing and project constraints while the prompt slot is held.

use super::*;

#[cfg(test)]
#[path = "native_lead_admission_tests.rs"]
mod native_lead_admission_tests;

fn matches_browser_turn(item: &Value, msg: &crate::threads::ThreadMessage) -> bool {
    let trimmed = msg.content.trim();
    item.get("role").and_then(Value::as_str) == Some(msg.role.as_str())
        && item.get("content").and_then(Value::as_str).is_some_and(|c| {
            c == msg.content
                || c == trimmed
                || (c.encode_utf16().count() == 1400
                    && (msg.content.starts_with(c) || trimmed.starts_with(c)))
        })
}

pub(super) fn mark_verified_snapshot(history: &mut [ChatMessage], generated_snapshot: bool) {
    // Admission verified the persisted boundary before exposing this flag.
    if generated_snapshot && let Some(snapshot) = history.first_mut() {
        snapshot.verified_handoff = true;
        snapshot.generated_snapshot = true;
    }
}

pub(super) struct ThreadAdmission<'a> {
    pub recording: Option<(&'a Mutex<ThreadStore>, &'a str)>,
    pub assignment: Option<Vec<String>>,
    pub orchestrator: bool,
    pub scheduled_target: bool,
    pub log_in_thread: bool,
    pub route_overridden: bool,
    pub generated_snapshot: bool,
}

fn resolve_thread_project(
    threads: &ThreadStore,
    thread: &crate::threads::ThreadRecord,
    appointment: Option<Value>,
) -> Result<Option<Value>, Response> {
    match appointment {
        Some(row) => Ok(Some(row)),
        None => threads
            .project_row(thread.project_id.as_deref())
            .map_err(|code| error(503, code)),
    }
}

fn is_project_controlled_lead(id: &str, project: Option<&Value>) -> bool {
    project.is_some_and(|row| {
        crate::threads::project_assignment::lead_id(row) == Some(id)
            && (row["target"]["provider"].is_string()
                || matches!(
                    row["orchestrator"].as_str(),
                    Some("claude" | "codex" | "gemini" | "local")
                ))
    })
}

fn apply_project_target(
    req: &mut PromptRequest,
    row: &Value,
    reads_thread_route: bool,
) -> Result<bool, Response> {
    let target = &row["target"];
    if let Some(provider) = target["provider"].as_str() {
        req.provider = Some(
            crate::threads::project_assignment::canonical(provider)
                .map_err(|code| error(503, code))?,
        );
        req.model = target["model"]
            .as_str()
            .filter(|m| !m.eq_ignore_ascii_case("auto"))
            .map(str::to_owned);
        req.effort = target["effort"]
            .as_str()
            .filter(|e| !e.eq_ignore_ascii_case("auto"))
            .map(str::to_owned);
        Ok(true)
    } else if let Some(provider @ ("claude" | "codex" | "gemini" | "local")) =
        row["orchestrator"].as_str()
        && (!reads_thread_route || req.provider.as_deref() != Some(provider))
    {
        req.provider = Some(
            crate::threads::project_assignment::canonical(provider)
                .map_err(|code| error(503, code))?,
        );
        req.model = None;
        if reads_thread_route {
            req.effort = None;
        }
        Ok(true)
    } else {
        Ok(false)
    }
}

pub(super) fn admit_thread<'a>(
    req: &mut PromptRequest,
    thread_id: Option<&'a str>,
    snap: &Snapshot<'_>,
    services: PromptServices<'a>,
    recovery: Option<&HeldPrompt>,
    managed: Option<&fw_core::managed_policy::ManagedPolicy>,
) -> Result<ThreadAdmission<'a>, Response> {
    let PromptServices { config, now, .. } = services;
    // Only the private scheduler supplies an explicit pin or pre-admitted compute target.
    let orchestrator = config.is_some_and(|cfg| cfg.scheduled_turn && cfg.schedule_orchestrator);
    let scheduled_target = config.is_some_and(|cfg| cfg.scheduled_turn)
        && req.provider.as_deref().is_some_and(|p| p != "auto");
    let pinned = scheduled_target && config.is_some_and(|cfg| cfg.scheduled_compute.is_none());
    let log_in_thread = req.log_in_thread && !req.record_in_thread && recovery.is_none();
    let mut thread_assignment = None;
    let mut route_overridden = false;
    let mut generated_snapshot = false;
    let recording = if req.record_in_thread {
        let Some(id) = thread_id else {
            return Err(error(400, "missing_thread_id"));
        };
        let Some(store) = config.and_then(|cfg| cfg.prompt_threads.as_deref()) else {
            return Err(error(503, "threads_unavailable"));
        };
        let Ok(threads) = store.lock() else {
            return Err(error(503, "threads_unavailable"));
        };
        let (thread, appointment) = match threads.get_thread_with_lead(id) {
            Ok(pair) => pair,
            Err(StoreError::NotFound(_)) => return Err(error(404, "thread_not_found")),
            Err(StoreError::InvalidInput(_)) => return Err(error(400, "invalid_thread_id")),
            Err(_) => return Err(error(500, "thread_read_failed")),
        };
        if thread.archived {
            return Err(error(409, "thread_archived"));
        }
        if let Some(recovery) = recovery
            && !recovery.matches_thread(&thread)
        {
            return Err(error(409, "recovery_superseded"));
        }
        let (history, generated) = recent_thread_context(&thread);
        generated_snapshot = generated;
        req.history = Some(history);
        // Ordinary chats keep their saved route unless the project has
        // explicitly selected a target for this lead. Feeds have no real pin.
        let reads_thread_route = thread.role.as_deref() != Some(crate::threads::PROJECT_FEED_ROLE);
        let project = resolve_thread_project(&threads, &thread, appointment)?;
        if let Some(row) = &project {
            thread_assignment = Some(crate::threads::project_assignment::assignment(row)
                .map_err(|code| error(503, code))?);
        }
        let interactive = recovery.is_none() && !config.is_some_and(|cfg| cfg.scheduled_turn);
        let lead = project.as_ref().is_some_and(|row| {
            crate::threads::project_assignment::lead_id(row) == Some(id)
        });
        // An explicitly targeted chat may supply a CLI. Legacy scheduled-work
        // threads supply history only, even if the caller omitted provider.
        let reselect = config.is_some_and(|cfg| cfg.scheduled_turn && cfg.schedule_auto)
            && (req.provider.as_deref() == Some("auto")
                || thread.role.as_deref() == Some(crate::threads::SCHEDULED_WORK_ROLE)
                || schedule_runner::admission::cloud_kind(&thread.provider).is_none());
        let inherit_route = reads_thread_route && !scheduled_target && !reselect;
        if inherit_route {
            req.provider = Some(if interactive && lead {
                let provider = crate::threads::project_assignment::canonical(&thread.provider)
                    .map_err(|code| error(503, code))?;
                if req.provider.as_deref().is_some_and(|p| !p.eq_ignore_ascii_case(&provider)) {
                    req.model = None;
                    req.effort = None;
                }
                provider
            } else {
                thread.provider.clone()
            });
            if !thread.model.eq_ignore_ascii_case("auto") {
                req.model = Some(thread.model.clone());
            }
        }
        // Use the latest project configuration even for clients sending just a thread ID.
        // Scheduler pins and recovery have their own route and admission rules.
        if interactive
            && (!reads_thread_route || lead)
            && let Some(row) = project.as_ref()
            && apply_project_target(req, row, reads_thread_route)?
        {
            route_overridden = true;
        }
        if pinned {
            let Ok(provider) = crate::threads::project_assignment::canonical(
                req.provider.as_deref().unwrap_or_default(),
            ) else {
                return Err(error(503, "scheduled_thread_provider_unavailable"));
            };
            // Interactive Bonsai requests with a Qwen model try Qwen first. A pin cannot switch endpoints.
            if provider == "bonsai" && is_qwen_model(req.model.as_deref()) {
                return Err(error(503, "scheduled_thread_provider_unavailable"));
            }
            req.provider = Some(provider);
        }
        if (pinned || inherit_route)
            && config.is_some_and(|cfg| cfg.scheduled_turn)
            && req.provider.as_deref().is_some_and(|provider| {
                if provider != "auto" && !schedule_runner::admission::scheduled_allowed(provider, managed) {
                    return true;
                }
                if (pinned || orchestrator) && provider != "auto" {
                    let state = config
                        .and_then(|cfg| cfg.task_routing_toggles.as_ref())
                        .and_then(|store| store.load().ok());
                    let mut policy = AutoRoutePolicy::from_stores(
                        services.auto_policy, services.provider_eval, &req.prompt, &req.touched_paths, now,
                    );
                    policy.sync_ml_isolation(state.as_ref());
                    schedule_runner::admission::admit_pin(
                        snap,
                        provider,
                        req.model.as_deref(),
                        &policy,
                        Default::default(),
                        orchestrator,
                        is_local_provider(provider)
                            .then(crate::host::sample_memory)
                            .flatten(),
                        now,
                    )
                    .is_err()
                } else {
                    !schedule_runner::admission::project_available(
                        snap,
                        provider,
                        orchestrator,
                        now,
                    )
                }
            })
        {
            if !config.is_some_and(|cfg| cfg.schedule_auto) {
                return Err(error(503, "scheduled_thread_provider_unavailable"));
            }
            // The inherited route is unhealthy. Re-select without its model hint.
            req.provider = Some("auto".into());
            req.model = None;
        }
        if crate::harness_api::recorded_ml_context(&threads, &thread)? {
            req.touches_ml = Some(true);
        }
        req.resolved_model = None;
        req.project = thread.project_id;
        normalize_request_project(&mut req.project);
        Some((store, id))
    } else {
        None
    };
    let assignment = if recording.is_some() {
        thread_assignment
    } else if let Some(store) = config.and_then(|cfg| cfg.prompt_threads.as_deref()) {
        let Ok(threads) = store.lock() else {
            return Err(error(503, "threads_unavailable"));
        };
        let mut thread_project_id = None;
        let mut resolved_project = None;
        if let Some(id) = thread_id
            && crate::threads::validate_id(id).is_ok()
        {
            match threads.get_thread_with_lead(id) {
                Ok((thread, appointment)) => {
                    let project = resolve_thread_project(&threads, &thread, appointment)?;
                    let reads_thread_route =
                        thread.role.as_deref() != Some(crate::threads::PROJECT_FEED_ROLE);
                    let project_controlled = thread.project_id.is_some()
                        && is_project_controlled_lead(id, project.as_ref());
                    thread_project_id = thread.project_id.clone();
                    if thread_project_id.is_some() {
                        req.project = thread_project_id.clone();
                        normalize_request_project(&mut req.project);
                    }
                    let auto_request = recovery.is_none()
                        && !config.is_some_and(|cfg| cfg.scheduled_turn)
                        && req.read_only != Some(true)
                        && req
                            .provider
                            .as_deref()
                            .map(str::trim)
                            .is_none_or(|p| p.is_empty() || p.eq_ignore_ascii_case("auto"))
                        && req
                            .model
                            .as_deref()
                            .map(str::trim)
                            .is_none_or(|m| m.is_empty() || m.eq_ignore_ascii_case("auto"))
                        && req
                            .resolved_model
                            .as_deref()
                            .map(str::trim)
                            .is_none_or(|m| m.is_empty() || m.eq_ignore_ascii_case("auto"));
                    let (history, active) = if !thread.archived {
                        thread
                            .verified_history()
                            .map_err(|_| error(409, "invalid_handoff"))?
                    } else {
                        (&[][..], false)
                    };
                    if !thread.archived
                        && active
                        && let Some(snap_msg) = history.first().filter(|m| m.is_handoff_snapshot())
                        && let Some(client_history) = req.history.as_mut()
                    {
                        let persisted_after: Vec<_> = history[1..]
                            .iter()
                            .filter(|m| {
                                matches!(m.role.as_str(), "user" | "assistant")
                                    && !m.content.trim().is_empty()
                            })
                            .collect();
                        let pending_prompt = super::passive_thread_log::stored_text(&req.prompt);
                        let has_pending_prompt = !pending_prompt.trim().is_empty()
                            && persisted_after.last().is_some_and(|m| {
                                m.role == "user" && m.content.trim() == pending_prompt.trim()
                            });
                        let find_boundary = |expected: &[&crate::threads::ThreadMessage]| {
                            (0..client_history.len()).find(|&idx| {
                                matches_browser_turn(&client_history[idx], snap_msg)
                                    && client_history.len() - (idx + 1) >= expected.len()
                                    && expected.iter().enumerate().all(|(offset, msg)| {
                                        matches_browser_turn(&client_history[idx + 1 + offset], msg)
                                    })
                            })
                        };
                        let boundary = find_boundary(&persisted_after).or_else(|| {
                            has_pending_prompt
                                .then(|| find_boundary(&persisted_after[..persisted_after.len() - 1]))
                                .flatten()
                        });
                        if let Some(idx) = boundary {
                            if crate::dispatch_eval::ml_isolation::handoff_has_ml(
                                &snap_msg.content,
                                true,
                            ) {
                                req.touches_ml = Some(true);
                            } else {
                                client_history.drain(..idx);
                                generated_snapshot = true;
                            }
                        }
                    }
                    if auto_request && !thread.archived {
                        let thread_ml =
                            crate::harness_api::recorded_ml_context(&threads, &thread)?
                                || crate::dispatch_eval::ml_isolation::marker(&thread.title)
                                || thread
                                    .project_id
                                    .as_deref()
                                    .is_some_and(crate::dispatch_eval::ml_isolation::marker)
                                || history.iter().skip(usize::from(active)).any(|m| {
                                    crate::dispatch_eval::ml_isolation::marker(&m.content)
                                })
                                || req.history.as_ref().is_some_and(|h| {
                                    h.iter().skip(usize::from(generated_snapshot)).any(|m| {
                                        crate::dispatch_eval::ml_isolation::marker(&m.to_string())
                                    })
                                });
                        if thread_ml {
                            req.touches_ml = Some(true);
                        }
                        if project_controlled {
                            if let Some(row) = project.as_ref()
                                && apply_project_target(req, row, reads_thread_route)?
                            {
                                route_overridden = true;
                                req.resolved_model = None;
                            }
                        } else if reads_thread_route
                            && thread.role.as_deref() != Some(crate::threads::SCHEDULED_WORK_ROLE)
                        {
                            let saved_provider = thread.provider.trim().to_ascii_lowercase();
                            if !saved_provider.is_empty()
                                && saved_provider != "auto"
                                && saved_provider != crate::threads::MAIN_ORCHESTRATOR_PROVIDER
                            {
                                let saved_model = thread.model.trim();
                                let has_image = req.attachments.iter().any(is_image_attachment);
                                let is_claude =
                                    matches!(saved_provider.as_str(), "claude" | "anthropic");
                                let has_ml = thread_ml
                                    || req.touches_ml == Some(true)
                                    || crate::runner::targets::ml_work(
                                        &req.prompt,
                                        &req.touched_paths,
                                    )
                                    || config.is_some_and(|cfg| {
                                        cfg.prompt_wake_inbox.has_pending_ml_account_watch(
                                            id,
                                            MAX_QUEUED_WAKE_NOTICES_PER_PROMPT,
                                        )
                                    });
                                let toggles = config
                                    .and_then(|cfg| cfg.task_routing_toggles.as_ref())
                                    .map(ToggleStore::load)
                                    .transpose();
                                let toggle_unavailable = toggles.is_err();
                                let toggle_state = toggles.ok().flatten();
                                let provider_available = !toggle_unavailable
                                    && !endpoint_is_held(
                                        snap.status,
                                        snap.providers,
                                        toggle_state.as_ref(),
                                        saved_provider.as_str(),
                                    )
                                    && !crate::dispatch_eval::worker_capped(
                                        snap.status,
                                        snap.providers,
                                        saved_provider.as_str(),
                                        now,
                                    )
                                    && schedule_runner::admission::endpoint_flags_available(
                                        snap.status,
                                        snap.providers,
                                        saved_provider.as_str(),
                                    );
                                let vision_ok = is_vision_provider(saved_provider.as_str())
                                    && config
                                        .and_then(|cfg| cfg.prompt_executor.as_deref())
                                        .is_none_or(|exec| {
                                            exec.vision_provider_available(saved_provider.as_str())
                                                || (matches!(
                                                    saved_provider.as_str(),
                                                    "agy" | "antigravity" | "gemini"
                                                ) && (exec.vision_provider_available("antigravity")
                                                    || exec.vision_provider_available("gemini")))
                                        });
                                let ml_ok = !has_ml
                                    || crate::runner::targets::ml_target(
                                        saved_provider.as_str(),
                                        saved_model,
                                    );
                                if (is_claude && has_ml)
                                    || (provider_available && ml_ok && (!has_image || vision_ok))
                                {
                                    req.provider = Some(saved_provider);
                                    if !saved_model.is_empty()
                                        && !saved_model.eq_ignore_ascii_case("auto")
                                    {
                                        req.model = Some(saved_model.to_owned());
                                    }
                                    req.resolved_model = None;
                                }
                            }
                        }
                    }
                    resolved_project = project;
                }
                Err(StoreError::NotFound(_)) => {}
                Err(StoreError::Corrupt(code)) if code == "unsafe_project_store" => {
                    return Err(error(503, "unsafe_project_store"));
                }
                Err(StoreError::Corrupt(code)) if code == "invalid_project_store" => {
                    return Err(error(503, "invalid_project_store"));
                }
                Err(_) => return Err(error(500, "thread_read_failed")),
            }
        }
        if let Some(row) = resolved_project.as_ref() {
            Some(
                crate::threads::project_assignment::assignment(row)
                    .map_err(|code| error(503, code))?,
            )
        } else if thread_project_id.is_some() {
            None
        } else {
            match threads.project_assignment(req.project.as_deref()) {
                Ok(ids) => ids,
                Err(code) => return Err(error(503, code)),
            }
        }
    } else {
        None
    };
    Ok(ThreadAdmission {
        recording,
        assignment,
        orchestrator,
        scheduled_target,
        log_in_thread,
        route_overridden,
        generated_snapshot,
    })
}
