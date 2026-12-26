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
            live_services.and_then(|s| s.rag_root()),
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

#[test]
fn isolated_rag_writes_and_pending_purges_never_touch_home_shards() {
    use crate::live_routes::{LiveServices, LocalRagBackend};
    use crate::rag_admin::profile_rag_index;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use std::{
        fs,
        path::Path,
        sync::Arc,
        time::{Duration, Instant},
    };

    let temp = crate::storage::tests::TempDir::new("rag-profile-writes");
    let home = temp.path().join(".fleet-watch");
    let profile = temp.path().join("dev");
    let state = profile.join("daemon");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(profile.join("index")).unwrap();
    let repo = crate::rag_indexer::Fixture::new();
    fs::write(repo.0.join("lib.rs"), "pub fn retained() {}").unwrap();
    let db = Connection::open(profile.join("index/symbols.sqlite3")).unwrap();
    db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
        .unwrap();
    db.execute(
        "INSERT INTO repos VALUES('demo',?)",
        [repo.0.to_str().unwrap()],
    )
    .unwrap();
    db.execute_batch(
        "CREATE TABLE rag_pending_vector_purge(
        project TEXT NOT NULL, digest TEXT NOT NULL, PRIMARY KEY(project,digest))",
    )
    .unwrap();

    let shard = |root: &Path| root.join("index/vectors/symbols.vectors.sqlite3");
    crate::rag_collections::put_for_test(
        &home.join("index/vectors"),
        None,
        "symbols",
        "model",
        "obsolete",
        &[1., 0.],
    );
    let original = fs::read(shard(&home)).unwrap();
    let (path, root) = profile_rag_index(&state, &profile, &home);
    let mut live = LiveServices::new()
        .with_fw_dir(&home)
        .with_daemon_dir(&state)
        .with_rag(Arc::new(LocalRagBackend::new(path.unwrap())));
    live.rag_root = Some(root);
    assert_eq!(live.rag_root(), Some(profile.as_path()));
    let policy = RagPolicyStore::new(&state);
    let empty = json!({});
    let snap = Snapshot {
        status: &empty,
        providers: &empty,
    };
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(TOKEN).unwrap();
    let request = |method: &str, op: &str, body: &str| -> Value {
        let raw = format!(
            "{method} /v1/rag/{op} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let reply = route_full(
            raw.as_bytes(),
            &snap,
            RouteServices {
                live_services: Some(&live),
                rag_policy: Some(&policy),
                ..Default::default()
            },
            Some(&token),
            &T3QuotaConfig::default(),
            Utc::now(),
        );
        let result = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(reply.status, 200, "{op}: {result}");
        result
    };
    let count = || {
        Connection::open(shard(&profile))
            .unwrap()
            .query_row("SELECT count(*) FROM vectors", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    for op in ["sync", "rebuild", "projects"] {
        let write = json!({"action":"upsert","key":{"domain":"symbols"},
            "scope":"model","model":"synthetic/golden","digest":"obsolete","vector":[0,1]});
        assert_eq!(
            request("POST", "collections", &write.to_string())["ok"],
            true
        );
        assert_eq!(count(), 1);
        db.execute(
            "INSERT INTO rag_pending_vector_purge VALUES('demo','obsolete')",
            [],
        )
        .unwrap();
        let status = if op == "projects" {
            crate::rag_indexer::projects_changed(Some(&live), Some(&policy));
            "sync"
        } else {
            let body = if op == "rebuild" {
                r#"{"reindex":true}"#
            } else {
                "{}"
            };
            assert_eq!(request("POST", op, body)["state"], "running");
            op
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let job = request("GET", status, "");
            if job["state"] != "running" {
                assert_eq!(job["state"], "complete", "{op}: {job}");
                break;
            }
            assert!(Instant::now() < deadline, "{op}");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(count(), 0, "{op}");
        assert_eq!(fs::read(shard(&home)).unwrap(), original, "{op}");
    }
}
