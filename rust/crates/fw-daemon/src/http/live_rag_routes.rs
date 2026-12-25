//! Live services, provider probes, retrieval and configuration transfer.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn respond(
    res: Resource<'_>,
    head: &Head,
    snap: &Snapshot,
    rw: Option<&RwOptions>,
    sessions: Option<&SessionService>,
    toggles: Option<&ToggleStore>,
    live_services: Option<&crate::live_routes::LiveServices>,
    effective_daemon_dir: Option<&std::path::Path>,
    custom_providers: Option<&CustomProviderStore>,
    coach_lessons_path: Option<&std::path::Path>,
    schedules: Option<&ScheduleAccess>,
    t3_quota: &T3QuotaConfig,
    rag_policy: Option<&RagPolicyStore>,
    policy_dir: Option<&std::path::Path>,
    now: DateTime<Utc>,
) -> Option<Response> {
    let skill_dir = || {
        rw.map(|r| r.skill_dir.as_path())
            .or_else(|| live_services.and_then(|s| s.skill_dir.as_deref()))
    };
    Some(match res {
        Resource::Live => crate::live_routes::respond_live(
            head,
            snap,
            toggles,
            live_services,
            effective_daemon_dir.or_else(|| custom_providers.map(CustomProviderStore::state_dir)),
            skill_dir(),
            coach_lessons_path,
            schedules,
            policy_dir,
            now,
        ),
        Resource::FleetPeers => {
            crate::live_routes::respond_fleet_peers(head, toggles, live_services)
        }
        Resource::ProvidersTest => {
            crate::live_routes::respond_provider_test(head, live_services, skill_dir(), t3_quota)
        }
        Resource::ProvidersScript => crate::live_routes::respond_provider_script(
            head,
            live_services,
            skill_dir(),
            t3_quota,
            now,
        ),
        Resource::RagSync => crate::rag_indexer::respond(head, live_services, rag_policy),
        Resource::RagSyncConfig => crate::rag_indexer::respond_config(head, live_services),
        Resource::RagRebuild => crate::rag_rebuild::respond(head, live_services, rag_policy),
        Resource::RagCollections => crate::rag_collections::respond(
            head,
            live_services.and_then(|s| s.fw_dir.as_deref()),
            rag_policy,
        ),
        Resource::RagContents => {
            crate::live_routes::respond_rag_contents(head, live_services, policy_dir)
        }
        Resource::RagProbe => {
            crate::live_routes::respond_rag_probe(head, live_services, policy_dir)
        }
        Resource::RagThreadsSearch => crate::thread_rag::respond_thread_rag_search(head, sessions),
        Resource::ExportConfigsMd => crate::export_import_routes::respond_export_configs_md(
            head,
            toggles,
            live_services,
            now,
        ),
        Resource::ExportInfo => {
            crate::export_import_routes::respond_export_info(head, snap, live_services, now)
        }
        Resource::ImportService => {
            crate::export_import_routes::respond_import_service(head, live_services, now)
        }
        Resource::DiagnosticsExport => {
            crate::export_import_routes::respond_diagnostics_export(head, snap, skill_dir(), now)
        }
        _ => return None,
    })
}
