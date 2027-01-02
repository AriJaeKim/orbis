//! Read-only bridge evidence. Repository commands are inspected, never executed.
use crate::{
    live_routes::{LiveServices, LocalServiceProber},
    storage::{regular_exists_no_follow, verify_parent_no_reparse},
    t3_quota::{T3QuotaConfig, project_quota},
    workspace_lease::GLOBAL_COORDINATOR,
    workspace_routes::WorkspaceRoots,
    worktrees::WorktreeService,
};
use chrono::{DateTime, Utc};
use fw_core::{
    project_config::{CommandKind, command_fingerprint, parse_project_config},
    project_trust::{ProjectTrustStore, TrustStatus},
    shared_checkout_guard::{ActiveCheckout, check_shared_checkout_operation},
    storage::VerifiedDir,
    usage_merge::{
        EnvironmentUsage, USAGE_CONTRACT_VERSION, UsageSource, UsageSourceFingerprint,
        UsageSourceStatus, merge_usage,
    },
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) fn userdata() -> Option<PathBuf> {
    let home = std::env::var_os("T3CODE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|p| p.join(".t3")))?;
    Some(home.join("userdata"))
}

pub(crate) fn state_path() -> Option<PathBuf> {
    installed_state_db(userdata()?.join("statev2.sqlite"))
}

/// An installation discovered at startup must stay readable. Never create a missing DB.
/// A dangling link is not a missing DB: keep it so [`open_state_db`] refuses it.
fn installed_state_db(path: PathBuf) -> Option<PathBuf> {
    let absent =
        matches!(path.symlink_metadata(), Err(err) if err.kind() == std::io::ErrorKind::NotFound);
    (!absent).then_some(path)
}

/// Open T3's state database read-only. SQLite ignores `NOFOLLOW` on Windows, so
/// first refuse a redirected parent, database or sidecar.
pub(crate) fn open_state_db(db: &Path) -> rusqlite::Result<Connection> {
    let refused = |_| rusqlite::Error::InvalidPath(db.to_path_buf());
    verify_parent_no_reparse(db).map_err(refused)?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file = db.as_os_str().to_owned();
        file.push(suffix);
        regular_exists_no_follow(Path::new(&file)).map_err(refused)?;
    }
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(crate::sqlite_pool::MIN_BUSY_TIMEOUT)?;
    conn.pragma_update(None, "trusted_schema", false)?;
    Ok(conn)
}

const UNKNOWN: &str = "active checkout state unavailable";
pub(crate) fn check_idle(
    db: &Path,
    target: &Path,
    requesting_thread_id: &str,
    operation: &[&str],
) -> Result<(), std::borrow::Cow<'static, str>> {
    use crate::shared_checkout_guard::{CheckoutIdleInput, CheckoutThread, assert_checkout_idle};

    let conn = open_state_db(db).map_err(|_| UNKNOWN)?;
    // Legacy projection_threads doesn't contain v2 threads. Keep archived runs, and
    // use LEFT JOIN so orphaned active records cannot silently grant permission.
    let mut query = conn
        .prepare(
            "SELECT r.thread_id, json_extract(t.payload_json, '$.worktreePath'),
                p.workspace_root, p.tracked_folders_json
         FROM orchestration_v2_projection_runs r
         LEFT JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id
         LEFT JOIN projection_projects p ON p.project_id=t.project_id
         WHERE r.completed_at IS NULL LIMIT 1025",
        )
        .map_err(|_| UNKNOWN)?;
    let mut rows = query.query([]).map_err(|_| UNKNOWN)?;
    let mut active = Vec::new();
    while let Some(row) = rows.next().map_err(|_| UNKNOWN)? {
        let id: String = row.get(0).map_err(|_| UNKNOWN)?;
        let mut add = |path: &str| {
            if id.is_empty() || !Path::new(path).is_absolute() || active.len() >= 1024 {
                return Err(UNKNOWN);
            }
            active.push((id.clone(), path.to_owned()));
            Ok(())
        };
        if let Some(path) = row.get::<_, Option<String>>(1).map_err(|_| UNKNOWN)? {
            add(&path)?;
        } else {
            add(row
                .get_ref(2)
                .map_err(|_| UNKNOWN)?
                .as_str()
                .map_err(|_| UNKNOWN)?)?;
            let raw: Option<String> = row.get(3).map_err(|_| UNKNOWN)?;
            if let Some(raw) = raw {
                if raw.len() > 256 * 1024 {
                    return Err(UNKNOWN.into());
                }
                let folders: Vec<Value> = serde_json::from_str(&raw).map_err(|_| UNKNOWN)?;
                for folder in folders {
                    add(folder["path"].as_str().ok_or(UNKNOWN)?)?;
                }
            }
        }
    }
    // The bridge has already expanded project roots and tracked folders into
    // individual paths. Check their recorded spelling before resolving aliases.
    if operation == ["worktree"] && let Some(cwd) = target.to_str() {
        let mut numbers = std::collections::HashMap::new();
        let threads: Vec<_> = active.iter()
            .filter(|(id, _)| id != requesting_thread_id)
            .map(|(id, path)| CheckoutThread {
                id: id.clone(),
                // Keep private bridge titles and IDs out of HTTP refusals.
                title: {
                    let next = numbers.len() + 1;
                    format!("Active thread {}", numbers.entry(id).or_insert(next))
                },
                project_id: String::new(),
                worktree_path: Some(path.clone()),
                activity_run_status: Some("active".into()),
            })
            .collect();
        assert_checkout_idle(&CheckoutIdleInput {
            operation: "worktree",
            cwd,
            repository_root: None,
            task_project_paths: &[],
            projects: &[],
            threads: &threads,
        }, &|_| None).map_err(|denial| std::borrow::Cow::Owned(denial.detail))?;
    }
    // Core remains mandatory for nested checkouts, aliases and resolution errors.
    let checkouts: Vec<_> = active
        .iter()
        .map(|(id, path)| ActiveCheckout {
            thread_id: id,
            checkout_root: Path::new(path),
        })
        .collect();
    check_shared_checkout_operation(target, requesting_thread_id, operation, &checkouts)
        .map_err(|_| "checkout busy or unresolved".into())
}

fn config_summary(root: &Path, store: &ProjectTrustStore) -> Option<Value> {
    let Ok((trust, config)) = store.inspect_config(root) else {
        return Some(json!({"status":"unknown"}));
    };
    let (file, bytes) = config?;
    let Some(config) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| parse_project_config(s).ok())
    else {
        return Some(json!({"file":file,"status":"invalid"}));
    };
    let commands: Vec<_> = config
        .approvable_commands()
        .into_iter()
        .map(|cmd| {
            let trigger = match cmd.kind {
                CommandKind::RunOnWorktreeCreate(_) => "runOnWorktreeCreate",
                CommandKind::RunOnSettle(_) => "runOnSettle",
                CommandKind::LayoutCreate => "worktreeLayout.create",
                CommandKind::LayoutRemove => "worktreeLayout.remove",
            };
            json!({"trigger":trigger,"fingerprint":command_fingerprint(&cmd.command)})
        })
        .collect();
    let status = match trust {
        TrustStatus::Trusted => "trusted",
        TrustStatus::FingerprintMismatch => "fingerprint_mismatch",
        TrustStatus::Unknown => "unknown",
        TrustStatus::Untrusted => "untrusted",
    };
    Some(json!({"file":file,"status":status,"commands":commands}))
}

// Cache entries represent different queries. Only the latest summary describes
// the current scan. Its sources may alias one another across mounted homes.
fn usage_snapshot(cache: &Value, now: DateTime<Utc>) -> Option<Value> {
    let (read_at, summary) = cache["entries"]
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let s = &entry["summary"];
            Some((s["readAt"].as_str()?.parse::<DateTime<Utc>>().ok()?, s))
        })
        .max_by_key(|(stamp, _)| *stamp)?;
    if read_at > now {
        return None;
    }
    let mut sources = Vec::new();
    for source in summary["sources"].as_array()? {
        if source["status"] == "missing" {
            continue;
        }
        if source["status"] != "ok" {
            return None;
        }
        let fp = &source["fingerprint"];
        sources.push(UsageSource {
            fingerprint: UsageSourceFingerprint {
                host_id: fp["hostId"].as_str()?.into(),
                provider: fp["provider"].as_str()?.into(),
                resolved_home_path: fp["resolvedHomePath"].as_str()?.into(),
                volume_id: fp["volumeId"].as_str()?.into(),
                physical_source_id: fp["physicalSourceId"].as_str().map(str::to_owned),
            },
            status: UsageSourceStatus::Complete,
            distinct_sessions: source["distinctSessions"].as_u64()?,
        });
    }
    let merged = merge_usage(
        &[EnvironmentUsage {
            environment_id: "bridge".into(),
            label: "bridge".into(),
            contract_version: summary["contractVersion"].as_u64()?.try_into().ok()?,
            read_at,
            time_zone: summary["timeZone"].as_str()?.into(),
            model_filter: None,
            sources,
            buckets: vec![],
        }],
        USAGE_CONTRACT_VERSION,
    );
    if merged.sessions_by_provider.is_empty() {
        return None;
    }
    Some(json!({"readAt":read_at,"sessions":merged.sessions}))
}

pub(crate) fn bridge(live: Option<&LiveServices>) -> Option<crate::live_routes::LocalServiceStatus> {
    match live.and_then(|s| s.service_prober.as_deref()) {
        Some(prober) => prober.probe_services(),
        None => LocalServiceProber::probe_ports(
            &[("t3_code", crate::live_routes::DEFAULT_T3_CODE_PORT)],
            Duration::from_millis(50),
        ),
    }
    .remove("t3_code")
}

pub(crate) fn status(
    snapshot: &Value,
    config: &T3QuotaConfig,
    now: DateTime<Utc>,
    live: Option<&LiveServices>,
    worktrees: Option<&WorktreeService>,
    roots: Option<&WorkspaceRoots>,
) -> Value {
    let service = bridge(live);
    let online = service.as_ref().is_some_and(|s| s.up);
    let projected = project_quota(snapshot, config, now, None);
    let fresh = projected["accounts"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    let usage = online
        .then(|| {
            let dir = VerifiedDir::strict(live?.bridge_userdata.as_deref()?).ok()?;
            let bytes = dir
                .bounded_read("usage-summary-cache-v1.json", 4 * 1024 * 1024)
                .ok()?;
            usage_snapshot(&serde_json::from_slice(&bytes).ok()?, now)
        })
        .flatten();
    let paths: BTreeSet<_> = worktrees
        .into_iter()
        .flat_map(|w| w.project_paths())
        .chain(roots.into_iter().flat_map(|r| r.project_paths()))
        .collect();
    let projects = live.and_then(|s| s.skill_dir.as_ref()).map(|dir| {
        let store = ProjectTrustStore::new(dir);
        paths
            .into_iter()
            .filter_map(|root| {
                let mut summary = config_summary(root, &store)?;
                summary["root"] = json!(root.to_string_lossy());
                Some(summary)
            })
            .collect::<Vec<_>>()
    });
    let inventory = online.then(|| crate::t3_chat::inventory(live)).flatten().unwrap_or_default();
    json!({
        "bridge":service, "thread_count":inventory["thread_count"],
        "projects":projects, "leases":GLOBAL_COORDINATOR.snapshot(),
        "quota":{"syncConfirmed":null,"freshness":if online && fresh {"fresh"} else {"unknown"},
                 "updatedAt":if online && fresh {snapshot.get("updated_at")} else {None}},
        "usage":usage, "t3_projects":inventory["projects"], "t3_leases":inventory["leases"],
        "t3_subagents":inventory["subagents"]
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        storage::tests::{TempDir, create_dir_redirect, remove_dir_redirect},
        worktrees::{WorktreeError, tests::TempGitFixture},
    };

    #[test]
    fn compatibility_files_share_fingerprints_but_changes_revoke_trust() {
        let fix = TempGitFixture::new("example-config");
        let store = ProjectTrustStore::new(&fix.outside);
        let summary = || config_summary(&fix.repo, &store).unwrap();
        let content = r#"{"scripts":[{"name":"example","command":"example command","runOnWorktreeCreate":true,"runOnSettle":true}],"worktreeLayout":{"create":"example create","remove":"example remove"}}"#;
        assert!(config_summary(&fix.repo, &store).is_none());
        std::fs::write(fix.repo.join("t3.json"), content).unwrap();
        let legacy = summary();
        assert_eq!(legacy["status"], "untrusted");
        assert_eq!(legacy["commands"].as_array().unwrap().len(), 4);
        assert!(!legacy.to_string().contains("example command"));
        store.grant(&fix.repo, &[]).unwrap();
        assert_eq!(summary()["status"], "trusted");
        let primary = fix.repo.join("orbis.json");
        std::fs::write(&primary, content).unwrap();
        assert_eq!(summary()["file"], "orbis.json");
        assert_eq!(summary()["commands"], legacy["commands"]);
        assert_eq!(summary()["status"], "fingerprint_mismatch");
        store.grant(&fix.repo, &[]).unwrap();
        std::fs::write(
            &primary,
            content.replace("example command", "example changed"),
        )
        .unwrap();
        assert_ne!(summary()["commands"][0], legacy["commands"][0]);
        assert_eq!(summary()["status"], "fingerprint_mismatch");
        std::fs::write(&primary, "{").unwrap();
        assert_eq!(summary()["status"], "invalid");
    }

    pub(crate) fn active_parent(db: &Path) -> Connection {
        let conn = Connection::open(db).unwrap();
        conn.execute_batch("CREATE TABLE orchestration_v2_projection_runs(thread_id,completed_at);
        CREATE TABLE orchestration_v2_projection_threads(thread_id,project_id,payload_json);
        CREATE TABLE projection_projects(project_id,workspace_root,tracked_folders_json);
        INSERT INTO orchestration_v2_projection_runs VALUES('thr-parent',NULL);
        INSERT INTO orchestration_v2_projection_threads VALUES('thr-parent',1,'{\"worktreePath\":null}');").unwrap();
        conn
    }

    #[test]
    fn active_parent_in_repo_allows_isolated_worktree_lifecycle() {
        let fix = TempGitFixture::new("example-parent");
        let db = fix.outside.join("example.sqlite");
        let conn = active_parent(&db);
        conn.execute(
            "INSERT INTO projection_projects VALUES(1,?1,NULL)",
            [fix.repo.to_str().unwrap()],
        )
        .unwrap();
        let mut service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        service.bridge_db = Some(db);
        service.create("example", "example", None, None).unwrap();
        let target = fix.worktree_root.join("example");
        assert!(target.join("README.md").is_file());
        assert!(service.remove("example", false).unwrap().removed);
        assert!(!target.exists());
    }

    #[test]
    fn active_bridge_checkout_blocks_create_and_force_remove() {
        let fix = TempGitFixture::new("example-bridge");
        let db = fix.outside.join("example.sqlite");
        let mut service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        service.bridge_db = Some(db.clone());
        let create = || service.create("example", "example", None, None);
        assert!(matches!(create(), Err(WorktreeError::Conflict(_))));
        assert!(!db.exists());
        let conn = active_parent(&db);
        assert!(matches!(create(), Err(WorktreeError::Conflict(_))));
        let target = fix.worktree_root.join("example");
        conn.execute(
            "INSERT INTO projection_projects VALUES(1,?1,?2)",
            rusqlite::params![
                fix.repo.to_str().unwrap(),
                json!([{"path":target}]).to_string()
            ],
        )
        .unwrap();
        assert!(matches!(create(), Err(WorktreeError::Conflict(_))));
        let refusal = check_idle(&db, &target, "", &["worktree"]).unwrap_err();
        assert!(refusal.contains("Active thread 1"), "{refusal}");
        assert!(!target.exists());
        let set_path = |path: &Path| {
            conn.execute(
                "UPDATE orchestration_v2_projection_threads SET payload_json=?1",
                [json!({"worktreePath":path}).to_string()],
            )
            .unwrap()
        };
        set_path(&fix.repo);
        create().unwrap();
        set_path(&target);
        let refusal = check_idle(&db, &target, "", &["worktree"]).unwrap_err();
        assert!(refusal.contains("still working in this checkout"));
        assert!(!refusal.contains("thr-parent"));
        assert!(check_idle(&db, &target, "thr-parent", &["worktree"]).is_ok());
        assert!(matches!(service.remove("example", true), Err(WorktreeError::Conflict(_))));
        set_path(&target.join("nested"));
        assert!(matches!(
            service.remove("example", true),
            Err(WorktreeError::Conflict(_))
        ));
        assert!(target.join("README.md").is_file());
        conn.execute(
            "UPDATE orchestration_v2_projection_runs SET completed_at=1",
            [],
        )
        .unwrap();
        assert!(service.remove("example", true).unwrap().removed);
    }

    #[test]
    fn usage_deduplicates_physical_sources_and_rejects_missing_counts() {
        let now = Utc::now();
        let source = |host: &str| {
            json!({"status":"ok","distinctSessions":4,"fingerprint":{
                "hostId":host,"provider":"example","resolvedHomePath":"/example","volumeId":host,"physicalSourceId":"example"
            }})
        };
        let mut cache = json!({"entries":[{"summary":{"contractVersion":USAGE_CONTRACT_VERSION,"readAt":now,"timeZone":"UTC","sources":[source("example"),source("example2")]}}]});
        assert_eq!(usage_snapshot(&cache, now).unwrap()["sessions"], 4);
        cache["entries"][0]["summary"]["sources"][0]["distinctSessions"] = Value::Null;
        assert!(usage_snapshot(&cache, now).is_none());
    }

    #[test]
    fn state_db_opens_distrust_the_stored_schema() {
        let root = TempDir::new("t3-state-pragma");
        let path = root.path().join("statev2.sqlite");
        drop(active_parent(&path));
        for db in [
            open_state_db(&path).unwrap(),
            crate::t3_chat::open(root.path()).unwrap(),
        ] {
            let trusted: i64 = db
                .pragma_query_value(None, "trusted_schema", |r| r.get(0))
                .unwrap();
            assert_eq!(trusted, 0);
        }
    }

    fn assert_state_db_refused(dir: &Path) {
        let path = dir.join("statev2.sqlite");
        for opened in [open_state_db(&path), crate::t3_chat::open(dir)] {
            assert!(matches!(opened, Err(rusqlite::Error::InvalidPath(_))));
        }
        assert_eq!(
            check_idle(&path, dir, "", &["worktree"]).unwrap_err(),
            UNKNOWN
        );
    }

    #[test]
    fn state_db_rejects_redirected_parent_database_and_sidecars() {
        let root = TempDir::new("t3-state-redirect");
        let target = root.path().join("target");
        std::fs::create_dir(&target).unwrap();
        drop(active_parent(&target.join("statev2.sqlite")));
        let before = std::fs::read(target.join("statev2.sqlite")).unwrap();

        // The directory holding the database, then a directory further up.
        let linked = root.path().join("linked");
        create_dir_redirect(&linked, &target).unwrap();
        assert_state_db_refused(&linked);
        remove_dir_redirect(&linked);
        let nested = target.join("nested");
        std::fs::create_dir(&nested).unwrap();
        drop(active_parent(&nested.join("statev2.sqlite")));
        create_dir_redirect(&linked, &target).unwrap();
        assert_state_db_refused(&linked.join("nested"));
        remove_dir_redirect(&linked);

        // A redirect sitting at the database name or a sidecar name.
        for (index, name) in [
            "statev2.sqlite",
            "statev2.sqlite-wal",
            "statev2.sqlite-shm",
            "statev2.sqlite-journal",
        ]
        .iter()
        .enumerate()
        {
            let dir = root.path().join(format!("case-{index}"));
            std::fs::create_dir(&dir).unwrap();
            if index > 0 {
                drop(active_parent(&dir.join("statev2.sqlite")));
            }
            create_dir_redirect(&dir.join(name), &target).unwrap();
            assert_state_db_refused(&dir);
            remove_dir_redirect(&dir.join(name));
        }
        assert_eq!(
            std::fs::read(target.join("statev2.sqlite")).unwrap(),
            before
        );
        assert!(!target.join("statev2.sqlite-wal").exists());
    }

    #[test]
    fn state_db_rejects_file_symlinks() {
        let root = TempDir::new("t3-state-file-link");
        let target = root.path().join("outside.sqlite");
        drop(active_parent(&target));
        for name in ["statev2.sqlite", "statev2.sqlite-wal"] {
            let dir = root.path().join(format!("{name}-case"));
            std::fs::create_dir(&dir).unwrap();
            if name != "statev2.sqlite" {
                drop(active_parent(&dir.join("statev2.sqlite")));
            }
            #[cfg(unix)]
            let linked = std::os::unix::fs::symlink(&target, dir.join(name));
            #[cfg(windows)]
            let linked = std::os::windows::fs::symlink_file(&target, dir.join(name));
            // Windows needs Developer Mode or elevation for file symlinks.
            // The junction cases above cover reparse rejection without either.
            if cfg!(windows) && linked.is_err() {
                return;
            }
            linked.unwrap();
            assert_state_db_refused(&dir);
        }
    }

    #[test]
    fn only_a_plainly_missing_state_db_counts_as_not_installed() {
        let root = TempDir::new("t3-state-discovery");
        let path = root.path().join("statev2.sqlite");
        assert_eq!(installed_state_db(path.clone()), None);
        // Link first, then remove the target, so the link dangles.
        let gone = root.path().join("gone");
        std::fs::create_dir(&gone).unwrap();
        create_dir_redirect(&path, &gone).unwrap();
        std::fs::remove_dir(&gone).unwrap();
        assert_eq!(installed_state_db(path.clone()), Some(path.clone()));
        assert!(open_state_db(&path).is_err());
        remove_dir_redirect(&path);
    }
}
