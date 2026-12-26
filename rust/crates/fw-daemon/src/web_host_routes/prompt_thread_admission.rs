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

// Match validate_and_extract_prompt_history's serialized item accounting.
// Reserve the handoff first, then keep a contiguous suffix in chronological order.
fn rebuild_browser_history(
    history: &mut Vec<Value>,
    handoff: Option<&ThreadMessage>,
    after: &[&ThreadMessage],
) -> bool {
    history.clear();
    let mut remaining = MAX_PROMPT_BODY_BYTES;
    let mut push = |message: &ThreadMessage| {
        if history.len() == MAX_PROMPT_HISTORY_ITEMS {
            return false;
        }
        let item = json!({"role": message.role, "content": message.content});
        let Some(bytes) = remaining.checked_sub(item.to_string().len()) else {
            return false;
        };
        remaining = bytes;
        history.push(item);
        true
    };
    let retained = handoff.is_some_and(&mut push);
    for message in after.iter().rev() {
        if !push(message) {
            break;
        }
    }
    history[usize::from(retained)..].reverse();
    retained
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
    pub saved_route: Option<(String, String)>,
    /// The thread's own effort. A held prompt keeps the level it was sent with.
    pub saved_effort: Option<String>,
    pub recorded_thread_ml: bool,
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

pub(super) fn auto_field(value: Option<&str>) -> bool {
    value.map(str::trim).is_none_or(|v| v.is_empty() || v.eq_ignore_ascii_case("auto"))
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
    let mut saved_route = None;
    let mut saved_effort = None;
    let mut recorded_thread_ml = false;
    let auto_request = recovery.is_none()
        && !config.is_some_and(|cfg| cfg.scheduled_turn)
        && req.read_only != Some(true)
        && auto_field(req.provider.as_deref())
        && auto_field(req.model.as_deref())
        && auto_field(req.resolved_model.as_deref());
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
        let interactive = recovery.is_none() && !config.is_some_and(|cfg| cfg.scheduled_turn);
        let lead = project.as_ref().is_some_and(|row| {
            crate::threads::project_assignment::lead_id(row) == Some(id)
        });
        if let Some(row) = &project {
            let ids = if !config.is_some_and(|cfg| cfg.scheduled_turn) && lead {
                crate::threads::project_assignment::lead_assignment(row)
            } else {
                crate::threads::project_assignment::assignment(row)
            };
            thread_assignment = Some(ids.map_err(|code| error(503, code))?);
        }
        // An explicitly targeted chat may supply a CLI. Legacy scheduled-work
        // threads supply history only, even if the caller omitted provider.
        let reselect = config.is_some_and(|cfg| cfg.scheduled_turn && cfg.schedule_auto)
            && (req.provider.as_deref() == Some("auto")
                || thread.role.as_deref() == Some(crate::threads::SCHEDULED_WORK_ROLE)
                || schedule_runner::admission::cloud_kind(&thread.provider).is_none());
        let inherit_route = reads_thread_route && !scheduled_target && !reselect;
        // A level belongs to the thread's own route, never to a project's or a schedule's.
        if interactive && inherit_route && !is_project_controlled_lead(id, project.as_ref()) {
            saved_effort = thread.effort.clone();
        }
        if inherit_route && auto_request && !is_project_controlled_lead(id, project.as_ref())
            && !auto_field(Some(&thread.provider))
            && thread.provider != crate::threads::MAIN_ORCHESTRATOR_PROVIDER
        {
            saved_route = Some((thread.provider.trim().to_ascii_lowercase(), thread.model.trim().to_owned()));
        } else if inherit_route {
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
                let toggles = config
                    .and_then(|cfg| cfg.task_routing_toggles.as_ref())
                    .map(ToggleStore::load)
                    .transpose();
                let toggle_unavailable = toggles.is_err();
                let state = toggles.ok().flatten();
                let pacing_status = schedule_runner::admission::overlay_pacing_status(
                    snap.status,
                    state.as_ref(),
                    toggle_unavailable,
                );
                let admit_snap = Snapshot {
                    status: pacing_status.as_ref().unwrap_or(snap.status),
                    providers: snap.providers,
                };
                if (pinned || orchestrator) && provider != "auto" {
                    let mut policy = AutoRoutePolicy::from_stores(
                        services.auto_policy, services.provider_eval, &req.prompt, &req.touched_paths, now,
                    );
                    if config.is_some_and(|cfg| cfg.task_routing_toggles.is_some()) || state.is_some() {
                        policy.sync_ml_isolation(state.as_ref());
                    }
                    match schedule_runner::admission::admit_pin(
                        &admit_snap,
                        provider,
                        req.model.as_deref(),
                        req.effort.as_deref(),
                        &policy,
                        state.as_ref(),
                        toggle_unavailable,
                        Default::default(),
                        orchestrator,
                        is_local_provider(provider)
                            .then(crate::host::sample_memory)
                            .flatten(),
                        now,
                    ) {
                        Ok(model) => {
                            req.model = model;
                            false
                        }
                        Err(_) => true,
                    }
                } else {
                    (!orchestrator
                        && (toggle_unavailable
                            || endpoint_is_held(
                                admit_snap.status,
                                admit_snap.providers,
                                state.as_ref(),
                                provider,
                            )))
                        || !schedule_runner::admission::project_available(
                            &admit_snap,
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
            // The inherited route is unhealthy. Re-select without its model or effort.
            req.provider = Some("auto".into());
            req.model = None;
            saved_effort = None;
        }
        let (recorded_history, recorded_active) = if !thread.archived {
            thread
                .verified_history()
                .map_err(|_| error(409, "invalid_handoff"))?
        } else {
            (&[][..], false)
        };
        if crate::harness_api::recorded_ml_context(&threads, &thread)? {
            req.touches_ml = Some(true);
        }
        recorded_thread_ml = crate::dispatch_eval::ml_isolation::marker(&thread.title)
            || thread
                .project_id
                .as_deref()
                .is_some_and(crate::dispatch_eval::ml_isolation::marker)
            || recorded_history
                .iter()
                .skip(usize::from(recorded_active))
                .any(|m| crate::dispatch_eval::ml_isolation::marker(&m.content))
            || (recorded_active
                && recorded_history.first().is_some_and(|snap_msg| {
                    crate::dispatch_eval::ml_isolation::handoff_has_ml(
                        &snap_msg.content,
                        snap_msg.is_handoff_snapshot(),
                    )
                }));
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
                    // Scheduled work that is not recorded here brings its own route.
                    if reads_thread_route
                        && !config.is_some_and(|cfg| cfg.scheduled_turn)
                        && !is_project_controlled_lead(id, project.as_ref())
                    {
                        saved_effort = thread.effort.clone();
                    }
                    thread_project_id = thread.project_id.clone();
                    if thread_project_id.is_some() {
                        req.project = thread_project_id.clone();
                        normalize_request_project(&mut req.project);
                    }
                    let (history, active) = if !thread.archived {
                        thread
                            .verified_history()
                            .map_err(|_| error(409, "invalid_handoff"))?
                    } else {
                        (&[][..], false)
                    };
                    if !thread.archived
                        && !thread.clear_events.is_empty()
                        && let Some(client_history) = req.history.as_mut()
                    {
                        // A clean reset has no handoff to match. Rebuild solely
                        // from persisted turns after the verified boundary.
                        let snap_msg = history.first().filter(|_| active);
                        let mut persisted_after: Vec<_> = history[usize::from(active)..]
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
                        let generated = snap_msg.is_some_and(ThreadMessage::is_handoff_snapshot);
                        let find_boundary = |expected: &[&crate::threads::ThreadMessage]| {
                            let snap_msg = snap_msg?;
                            (0..client_history.len()).rfind(|&idx| {
                                let tail = client_history.len() - (idx + 1);
                                let tail_ok = if generated {
                                    tail >= expected.len()
                                } else {
                                    tail == expected.len()
                                };
                                // A truncated prefix cannot authenticate a boundary.
                                // Rebuild from disk before marking the snapshot verified.
                                client_history[idx]["content"] == snap_msg.content
                                    && client_history[idx]["role"] == snap_msg.role
                                    && tail_ok
                                    && expected.iter().enumerate().all(|(offset, msg)| {
                                        matches_browser_turn(&client_history[idx + 1 + offset], msg)
                                    })
                            })
                        };
                        let full_match = find_boundary(&persisted_after);
                        let boundary = full_match.or_else(|| {
                            has_pending_prompt
                                .then(|| find_boundary(&persisted_after[..persisted_after.len() - 1]))
                                .flatten()
                        });
                        let retained = if let Some(idx) = boundary {
                            client_history.drain(..idx);
                            if full_match.is_some() && has_pending_prompt
                                && client_history.len() == persisted_after.len() + 1
                            {
                                client_history.pop();
                            }
                            true
                        } else {
                            // A stale or redacted transcript cannot establish the clear boundary.
                            // Keep only verified turns, excluding an already persisted submission.
                            if has_pending_prompt {
                                persisted_after.pop();
                            }
                            rebuild_browser_history(client_history, snap_msg, &persisted_after)
                        };
                        if snap_msg.is_some_and(|m| crate::dispatch_eval::ml_isolation::handoff_has_ml(&m.content, generated)) {
                            req.touches_ml = Some(true);
                        } else {
                            generated_snapshot = generated && retained;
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
                                || (active
                                    && req.history.is_none()
                                    && history.first().is_some_and(|snap_msg| {
                                        crate::dispatch_eval::ml_isolation::handoff_has_ml(
                                            &snap_msg.content,
                                            snap_msg.is_handoff_snapshot(),
                                        )
                                    }))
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
                                saved_route = Some((saved_provider, thread.model.trim().to_owned()));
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
            let lead = thread_id.is_some_and(|id| {
                crate::threads::project_assignment::lead_id(row) == Some(id)
            });
            let ids = if !config.is_some_and(|cfg| cfg.scheduled_turn) && lead {
                crate::threads::project_assignment::lead_assignment(row)
            } else {
                crate::threads::project_assignment::assignment(row)
            };
            Some(ids.map_err(|code| error(503, code))?)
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
        saved_route,
        saved_effort: saved_effort.filter(|_| recovery.is_none() && !route_overridden),
        recorded_thread_ml,
    })
}
