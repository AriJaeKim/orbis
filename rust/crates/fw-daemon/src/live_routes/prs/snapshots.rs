fn parse_open_prs_value(val: &Value, fetched: Option<DateTime<Utc>>) -> Option<OpenPrsSnapshot> {
    match val {
        Value::Array(arr) => {
            let items = parse_open_prs_items_array(arr)?;
            let count = items.len();
            if count != arr.len() {
                return None;
            }
            Some(OpenPrsSnapshot {
                ok: true,
                items,
                count: Some(count),
                fetched_at: fetched.map(|ts| ts.to_rfc3339()),
            })
        }
        Value::Object(map) => {
            if map.get("ok").is_some_and(|v| v != true)
                || map.get("truncated").is_some_and(|v| v != false)
            {
                return Some(OpenPrsSnapshot::unavailable());
            }
            if let Some(inner) = map.get("open_prs") {
                return parse_open_prs_value(inner, fetched);
            }
            let arr = map.get("items").and_then(Value::as_array)?;
            let items = parse_open_prs_items_array(arr)?;
            let count = items.len();
            if count != arr.len()
                || map
                    .get("count")
                    .is_some_and(|v| v.as_u64() != Some(count as u64))
            {
                return None;
            }
            let fetched_at = map
                .get("fetched_at")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_string);
            Some(OpenPrsSnapshot {
                ok: true,
                items,
                count: Some(count),
                fetched_at,
            })
        }
        _ => None,
    }
}

fn parse_merged_prs_json_bytes(bytes: &[u8]) -> Option<MergedPrsSnapshot> {
    let val = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_PR_CACHE_BYTES,
            max_depth: 16,
        },
    )
    .ok()?;
    parse_merged_prs_value(&val)
}

fn parse_merged_prs_value(val: &Value) -> Option<MergedPrsSnapshot> {
    match val {
        Value::Array(arr) => {
            let items = parse_merged_prs_items_array(arr)?;
            let count = items.len();
            Some(MergedPrsSnapshot {
                count: Some(count),
                items,
                status: None,
            })
        }
        Value::Object(map) => {
            if map.get("status").and_then(Value::as_str) == Some("unavailable") {
                return Some(MergedPrsSnapshot::unavailable());
            }
            let arr = map.get("items").and_then(Value::as_array)?;
            let items = parse_merged_prs_items_array(arr)?;
            let count = items.len();
            Some(MergedPrsSnapshot {
                count: Some(count),
                items,
                status: None,
            })
        }
        _ => None,
    }
}

pub(super) enum CachePresence {
    Missing,
    Present(PathBuf),
    Invalid,
}

pub(super) fn inspect_daemon_cache_file(daemon_dir: &Path, file_name: &str) -> CachePresence {
    if daemon_dir.as_os_str().is_empty()
        || has_parent_dir(daemon_dir)
        || verify_dir_no_reparse(daemon_dir).is_err()
    {
        return CachePresence::Invalid;
    }
    let path = daemon_dir.join(file_name);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            if verify_parent_no_reparse(&path).is_ok()
                && regular_exists_no_follow(&path).unwrap_or(false)
            {
                CachePresence::Present(path)
            } else {
                CachePresence::Invalid
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => CachePresence::Missing,
        Err(_) => CachePresence::Invalid,
    }
}

pub(super) fn read_pr_snapshots_from_cache_files(
    daemon_dir: &Path,
    _now: DateTime<Utc>,
) -> Option<PrSnapshots> {
    match inspect_daemon_cache_file(daemon_dir, "open_prs_cache.json") {
        CachePresence::Missing => None,
        CachePresence::Invalid => Some(PrSnapshots::unavailable()),
        CachePresence::Present(open_path) => {
            let Ok(bytes) = storage_read(&open_path, MAX_PR_CACHE_BYTES) else {
                return Some(PrSnapshots::unavailable());
            };
            let Ok(val) = parse_strict(
                &bytes,
                Limits {
                    max_bytes: MAX_PR_CACHE_BYTES,
                    max_depth: 16,
                },
            ) else {
                return Some(PrSnapshots::unavailable());
            };
            let Some(open_prs) = parse_open_prs_value(&val, None) else {
                return Some(PrSnapshots::unavailable());
            };
            let embedded_merged = val
                .as_object()
                .and_then(|m| m.get("merged_prs"))
                .and_then(parse_merged_prs_value);
            let merged_prs = if let Some(merged) = embedded_merged {
                merged
            } else {
                match inspect_daemon_cache_file(daemon_dir, "merged_prs_cache.json") {
                    CachePresence::Present(merged_path) => {
                        storage_read(&merged_path, MAX_PR_CACHE_BYTES)
                            .ok()
                            .and_then(|b| parse_merged_prs_json_bytes(&b))
                            .unwrap_or_else(MergedPrsSnapshot::unavailable)
                    }
                    CachePresence::Missing | CachePresence::Invalid => {
                        MergedPrsSnapshot::unavailable()
                    }
                }
            };
            Some(PrSnapshots {
                open_prs,
                merged_prs,
            })
        }
    }
}

impl PrSnapshotBackend for LocalPrSnapshotBackend {
    fn pr_snapshot(
        &self,
        daemon_dir: Option<&Path>,
        now: DateTime<Utc>,
        force_refresh: bool,
    ) -> PrSnapshots {
        if let Some(dir) = daemon_dir
            && let Some(cached) = read_pr_snapshots_from_cache_files(dir, now)
        {
            return cached;
        }

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fresh = guard.cached_at.is_some_and(|ts| ts.elapsed() < self.ttl);
        if (!fresh || force_refresh)
            && !guard.in_flight
            && let Some(runner) = self.runner.as_ref().map(Arc::clone)
        {
            guard.in_flight = true;
            guard.cached_at = Some(Instant::now());
            let state = Arc::clone(&self.state);
            let spawn_res = thread::Builder::new()
                .name("fw-pr-snapshot".into())
                .spawn(move || {
                    let fetched_at = Utc::now();
                    let open_prs = runner
                        .fetch_open_prs_json()
                        .and_then(|b| parse_open_prs_json_bytes(&b, fetched_at))
                        .unwrap_or_else(OpenPrsSnapshot::unavailable);
                    if !open_prs.ok {
                        // Admission must fail closed even if the merged PR fetch stalls.
                        let mut guard = state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(previous) = &mut guard.snapshot {
                            previous.open_prs = OpenPrsSnapshot::unavailable();
                        }
                    }
                    let merged_prs = runner
                        .fetch_merged_prs_json()
                        .and_then(|b| parse_merged_prs_json_bytes(&b))
                        .unwrap_or_else(MergedPrsSnapshot::unavailable);
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.snapshot = Some(PrSnapshots {
                        open_prs,
                        merged_prs,
                    });
                    guard.cached_at = Some(Instant::now());
                    guard.in_flight = false;
                });
            if spawn_res.is_err() {
                guard.snapshot = None;
                guard.in_flight = false;
            }
        }
        guard
            .snapshot
            .clone()
            .unwrap_or_else(PrSnapshots::unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_repo_uses_first_valid_override_or_orbis() {
        assert_eq!(resolve_github_repo(|_| None), "AriJaeKim/orbis");
        let resolve = |primary: &str| {
            resolve_github_repo(|key| match key {
                "ORBIS_GITHUB_REPO" => Some(primary.to_owned()),
                "FW_GITHUB_REPO" => Some("legacy/repo".to_owned()),
                _ => None,
            })
        };
        assert_eq!(resolve("org_1/project.v2-rc"), "org_1/project.v2-rc");
        assert_eq!(resolve("9Org/2project_v1"), "9Org/2project_v1");
        for bad in [
            "--help/repo",
            "../repo",
            "owner/..",
            "./repo",
            "owner/-flag",
            "_org/repo",
            "a/.git",
            "",
            "owner",
            "/repo",
            "org/",
            "a/b/c",
            "a/b c",
            "a/b?",
            "a/\u{e9}",
            "a/b\n",
        ] {
            assert_eq!(resolve(bad), "legacy/repo");
            assert_eq!(
                resolve_github_repo(|_| Some(bad.to_owned())),
                DEFAULT_GITHUB_REPO
            );
        }
    }

    #[test]
    fn open_pr_branch_survives_live_projection_and_deserialization() {
        let data = br#"[{"number":7,"title":"Fix","headRefName":"fix/drawer"}]"#;
        let snapshot = parse_open_prs_json_bytes(data, Utc::now()).unwrap();
        let item = serde_json::to_value(&snapshot.items[0]).unwrap();
        assert_eq!(item["headRefName"], "fix/drawer");
        let parsed: OpenPrItem = serde_json::from_value(item).unwrap();
        assert_eq!(parsed.head_ref_name.as_deref(), Some("fix/drawer"));
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[test]
    fn pr_snapshot_rejects_truncation_and_does_not_redate_disk_data() {
        let row = serde_json::json!({"number": 1, "title": "test"});
        let oversized = Value::Array(vec![row; 65]);
        assert!(parse_open_prs_value(&oversized, Some(Utc::now())).is_none());
        for value in [
            serde_json::json!({"items": [], "count": 1}),
            serde_json::json!({"items": [], "truncated": true}),
            serde_json::json!({"ok": false, "open_prs": []}),
        ] {
            assert!(!parse_open_prs_value(&value, Some(Utc::now())).is_some_and(|s| s.ok));
        }
        let disk = parse_open_prs_value(&serde_json::json!([]), None).unwrap();
        assert!(disk.fetched_at.is_none());
    }

    #[test]
    fn pr_snapshot_failed_refresh_invalidates_previous_success() {
        struct Failing;
        impl PrCommandRunner for Failing {
            fn fetch_open_prs_json(&self) -> Option<Vec<u8>> {
                None
            }
            fn fetch_merged_prs_json(&self) -> Option<Vec<u8>> {
                None
            }
        }
        let backend =
            LocalPrSnapshotBackend::with_runner_and_ttl(Some(Arc::new(Failing)), PR_CACHE_TTL);
        let now = Utc::now();
        let mut previous = PrSnapshots::unavailable();
        previous.open_prs = parse_open_prs_json_bytes(b"[]", now).unwrap();
        assert!(previous.open_prs.ok);
        backend.state.lock().unwrap().snapshot = Some(previous);
        backend.pr_snapshot(None, now, true);
        let deadline = Instant::now() + Duration::from_secs(2);
        while backend.state.lock().unwrap().in_flight {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let refreshed = backend.pr_snapshot(None, now, false);
        assert!(!refreshed.open_prs.ok);
        assert_eq!(refreshed.open_prs.count, None);
    }
}
