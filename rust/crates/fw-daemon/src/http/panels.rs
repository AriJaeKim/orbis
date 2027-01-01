//! Panel resources enter here only after HTTP authentication and body preflight.
use super::*;
mod skills;
use crate::{
    approval_inbox as approvals, backlog_bookmarks as bookmarks, glasses_hud as hud,
    ui_theme,
    team_collab as team,
};
use std::path::Path;

/// State directory of the approval inbox and the other panel stores. The event stream
/// uses it too, so its open requests always come from the store these routes serve.
pub(super) fn state_dir<'a>(
    rw: Option<&'a RwOptions>,
    live: Option<&'a crate::live_routes::LiveServices>,
    modular_choices: Option<&'a ModularChoicesStore>,
    rag_policy: Option<&'a RagPolicyStore>,
) -> Option<&'a Path> {
    rw.map(|r| r.daemon_dir.as_path())
        .or_else(|| live.and_then(|s| s.daemon_dir.as_deref()))
        .or_else(|| modular_choices.map(|s| s.state_dir()))
        .or_else(|| rag_policy.map(RagPolicyStore::state_dir))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn respond(
    route: Resource<'_>,
    head: &Head,
    dir: Option<&Path>,
    now: DateTime<Utc>,
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    live: Option<&crate::live_routes::LiveServices>,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    push: Option<&Arc<crate::push_notify::PushSender>>,
    events: Option<&crate::sse::EventBus>,
) -> Response {
    // Runtime requests validate their own filter query.
    if head.query.is_some_and(|q| !q.is_empty()) && !matches!(route, Resource::RuntimeRequests) {
        return error(400, "unknown_query_parameter");
    }
    match route {
        Resource::RagTelemetry => {
            let mut value = crate::rag_telemetry::snapshot_json();
            value["schema_version"] = json!(SCHEMA_VERSION);
            json_response(200, &value)
        }
        Resource::GlassesHud => {
            let hw = live
                .and_then(|l| l.hardware_prober.as_ref())
                .map(|h| h.probe_hardware());
            let ms = u64::try_from(now.timestamp_millis()).ok();
            let providers = hud::HUD_PROVIDERS
                .iter()
                .map(|name| {
                    let key = name.to_ascii_lowercase();
                    let meter = hud_provider_meter(snap, &key);
                    let invalid = meter["error"].as_str().is_some_and(|s| !s.is_empty())
                        || meter["stale"].as_bool() == Some(true)
                        || meter["demo"].as_bool() == Some(true);
                    hud::ProviderPacing {
                        provider: key,
                        used_pct: (!invalid).then(|| meter["weekly_pct"].as_f64()).flatten(),
                        status: (!invalid)
                            .then(|| meter["level"].as_str().map(str::to_owned))
                            .flatten(),
                    }
                })
                .collect();
            let gate_queue = dir.and_then(|dir| {
                let gate = crate::live_routes::read_gate_queue_summary(dir, now);
                if !gate.available {
                    return None;
                }
                let pending = approvals::ApprovalInboxStore::new(dir)
                    .list_pending()
                    .ok()?;
                Some(hud::GateQueue {
                    queued: gate.counts.queued.try_into().ok()?,
                    running: gate.counts.running.try_into().ok()?,
                    next_approval: pending
                        .first()
                        .map(|_| format!("{} pending approvals", pending.len())),
                })
            });
            hud::respond_glasses_hud(
                head.query,
                &hud::HudInputs {
                    sampled_at_ms: ms,
                    gate_queue,
                    providers,
                    daemon_rss_bytes: telemetry
                        .and_then(|t| hud::latest_rss_from_history(&t.snapshot(), ms?)),
                    host_ram_used_pct: telemetry
                        .and_then(|t| t.host_load().0)
                        .or_else(|| hw.as_ref()?.ram.used_pct),
                    disk_free_bytes: hw
                        .and_then(|h| h.disk_c.free_gb)
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map(|v| (v * 1_073_741_824.0) as u64),
                    active_agents: sessions
                        .and_then(SessionService::active_delegate_count)
                        .and_then(|n| n.try_into().ok()),
                    ..Default::default()
                },
            )
        }
        Resource::Approvals => approvals::respond_approval_list(
            head.method,
            head.query,
            dir.map(approvals::ApprovalInboxStore::new).as_ref(),
        ),
        Resource::ApprovalDecide(id) => approvals::respond_approval_decide(
            head.method,
            head.query,
            id,
            head.body,
            dir.map(approvals::ApprovalInboxStore::new).as_ref(),
            now.timestamp_millis(),
        ),
        Resource::RuntimeRequests => approvals::respond_runtime_requests(
            head.method,
            head.query,
            head.body,
            dir.map(|dir| {
                let mut store = approvals::ApprovalInboxStore::new(dir);
                store.push = push.map(Arc::downgrade).unwrap_or_default();
                store
            }).as_ref(),
            now.timestamp_millis(),
        ),
        Resource::RuntimeRequestCancel(id) | Resource::RuntimeRequestConsume(id) => approvals::respond_runtime_request_action(
            head.method,
            head.query,
            id,
            if matches!(route, Resource::RuntimeRequestCancel(_)) {
                approvals::RuntimeRequestAction::Cancel
            } else {
                approvals::RuntimeRequestAction::Consume
            },
            head.body,
            dir.map(approvals::ApprovalInboxStore::new).as_ref(),
            now.timestamp_millis(),
        ),
        Resource::Skills => skills::respond(dir, head, live.map_or(&[], |s| s.skills_dirs.as_slice()), live.and_then(|s| s.skill_repo.as_deref())),
        Resource::Bookmarks => match dir {
            None => error(503, "endpoint_unavailable"),
            Some(dir) if head.method == "PUT" => bookmarks::respond_bookmarks_put(dir, head.body),
            Some(dir) => bookmarks::respond_bookmarks_get(dir),
        },
        Resource::UiTheme => match dir {
            None => error(503, "endpoint_unavailable"),
            Some(dir) if head.method == "PATCH" => ui_theme::patch_with_events(dir, head.body, events),
            Some(dir) => ui_theme::respond_ui_theme_get(dir),
        },
        Resource::TeamRoster | Resource::TeamInvite | Resource::TeamRole => {
            // Serialize load through atomic replacement, including concurrent HTTP workers.
            static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let store = dir.and_then(|dir| team::TeamCollabStore::load(dir).ok());
            match route {
                Resource::TeamRoster => team::respond_team_roster(head, store.as_ref(), now),
                Resource::TeamInvite => team::respond_team_invite(head, None, store.as_ref(), now),
                _ => team::respond_team_role_update(head, "", store.as_ref(), now),
            }
        }
        _ => unreachable!("non-panel resource"),
    }
}

pub(super) fn gh_available() -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            dir.join(if cfg!(windows) { "gh.exe" } else { "gh" })
                .is_file()
        })
    })
}

impl LoopbackServer {
    /// Fills in harness and gh observations; the caller reports its own workers.
    pub(crate) fn capture_runtime(
        &mut self,
        options: &crate::runtime::Options,
        workers: crate::runtime_capabilities::RuntimeWiring,
    ) {
        use crate::runtime_capabilities::{RuntimeWiring, snapshot};
        let gh_available = workers.pr_watcher_attached && gh_available();
        let wiring = RuntimeWiring {
            harness_attached: self.harness.is_some(),
            gh_available,
            ..workers
        };
        self.live_services
            .get_or_insert_with(Default::default)
            .runtime_capabilities = Some(snapshot(options, wiring));
    }
}

fn hud_provider_meter<'a>(snap: &'a Snapshot<'_>, key: &str) -> &'a Value {
    let meters = &snap.status["meters"];
    let live = match key {
        "gemini" => [
            &meters["antigravity"],
            &meters["gemini"],
            &snap.status["gemini_meter"],
            &snap.providers["gemini"],
        ]
        .into_iter()
        .find(|v| v.is_object()),
        "claude" => [
            &meters["claude"],
            &meters["anthropic"],
            &snap.providers["claude"],
        ]
        .into_iter()
        .find(|v| v.is_object())
        .or_else(|| snap.status["weekly_pct"].is_number().then_some(snap.status)),
        "codex" => [
            &meters["codex"],
            &meters["openai"],
            &snap.providers["codex"],
        ]
        .into_iter()
        .find(|v| v.is_object()),
        _ => [&meters[key], &snap.providers[key]]
            .into_iter()
            .find(|v| v.is_object()),
    };
    live.unwrap_or(&Value::Null)
}
