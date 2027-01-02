use super::*;
use crate::storage::tests::{RedirectGuard, temp_root};
use serde_json::json;

const T0: f64 = 1_796_421_600.0;

fn row(id: &str, at: &str, input: u64) -> String {
    json!({
        "type": "assistant",
        "timestamp": at,
        "requestId": "req",
        "message": {
            "id": id,
            "model": "claude-opus-5-5",
            "usage": {"input_tokens": input}
        }
    })
    .to_string()
        + "\n"
}

#[test]
fn unchanged_root_uses_cached_fast_path_and_detects_watcher_failure() {
    let base = temp_root("fw-tokens-watch-fast");
    let root = base.join("projects");
    fs::create_dir_all(root.join("proj-a")).unwrap();
    let file = root.join("proj-a").join("s1.jsonl");
    fs::write(&file, row("m1", "2026-12-04T22:00:01Z", 100)).unwrap();

    let mut scan = Scanner::new(root);
    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 100.0)]);
    assert_eq!(scan.full_scans, 1);

    // Allow at most one trailing NTFS flush notification right after initial file creation,
    // then verify steady-state loads hit the watch fast path without full rescans.
    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 100.0)]);
    let steady = scan.full_scans;
    assert!(steady <= 2, "expected at most one post-create settle scan, got {steady}");

    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 100.0)]);
    #[cfg(windows)]
    assert_eq!(scan.full_scans, steady);

    // Cutoff expiration trims cached slice without rescanning when watch is unsignaled.
    assert!(scan.load(T0 + 5.0).unwrap().is_empty());
    #[cfg(windows)]
    assert_eq!(scan.full_scans, steady);

    // Watcher failure forces a full rescan and recovers a fresh watcher.
    scan.fail_next_watch_poll = true;
    assert!(scan.load(T0 + 5.0).unwrap().is_empty());
    #[cfg(windows)]
    assert_eq!(scan.full_scans, steady + 1);

    assert!(scan.load(T0 + 5.0).unwrap().is_empty());
    #[cfg(windows)]
    assert_eq!(scan.full_scans, steady + 1);

    drop(scan);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn equal_size_identical_mtime_replacement_is_detected() {
    let base = temp_root("fw-tokens-watch-eq-mtime");
    let root = base.join("projects");
    fs::create_dir_all(root.join("proj-a")).unwrap();
    let file = root.join("proj-a").join("s1.jsonl");
    let first = row("m1", "2026-12-04T22:00:01Z", 100);
    let second = row("m2", "2026-12-04T22:00:01Z", 250);
    assert_eq!(first.len(), second.len());

    fs::write(&file, &first).unwrap();
    let orig_mtime = fs::metadata(&file).unwrap().modified().unwrap();

    let mut scan = Scanner::new(root.clone());
    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 100.0)]);
    assert_eq!(scan.full_scans, 1);

    // Replace with a brand-new file of identical byte length and identical mtime.
    let staged = root.join("proj-a").join("s1.tmp");
    fs::write(&staged, &second).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&staged)
        .unwrap()
        .set_modified(orig_mtime)
        .unwrap();
    fs::remove_file(&file).unwrap();
    fs::rename(&staged, &file).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().len(), first.len() as u64);
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), orig_mtime);

    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 250.0)]);
    assert_eq!(scan.full_scans, 2);

    drop(scan);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn root_replacement_invalidates_watch_and_forces_full_rescan() {
    let base = temp_root("fw-tokens-watch-root-swap");
    let root = base.join("projects");
    let moved = base.join("projects-old");
    fs::create_dir_all(root.join("proj-a")).unwrap();
    fs::write(
        root.join("proj-a").join("s1.jsonl"),
        row("m1", "2026-12-04T22:00:01Z", 100),
    )
    .unwrap();

    let mut scan = Scanner::new(root.clone());
    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 100.0)]);
    assert_eq!(scan.full_scans, 1);

    // On Windows, a held change-notification handle may prevent renaming the watched
    // root directly. If rename succeeds live, the root_id mismatch must force a rescan;
    // if Windows blocks rename while watched, simulate a stale root_id to verify fail-safe.
    if fs::rename(&root, &moved).is_ok() {
        fs::create_dir_all(root.join("proj-a")).unwrap();
        fs::write(
            root.join("proj-a").join("s1.jsonl"),
            row("m2", "2026-12-04T22:00:02Z", 400),
        )
        .unwrap();
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 2.0, 400.0)]);
        assert_eq!(scan.full_scans, 2);
    } else {
        #[cfg(windows)]
        {
            let ws = scan.watch.as_mut().unwrap();
            ws.root_id.1 ^= 1;
            ws.verified_at = Instant::now() - Duration::from_secs(VERIFIED_DIR_RECHECK_INTERVAL_SECS);
            assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 100.0)]);
            assert_eq!(scan.full_scans, 2);
        }
    }

    drop(scan);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn ancestor_replacement_with_redirect_or_new_dir_fails_closed_or_rescans() {
    let base = temp_root("fw-tokens-watch-ancestor");
    let ancestor = base.join("claude");
    let root = ancestor.join("projects");
    let moved_ancestor = base.join("claude-old");
    fs::create_dir_all(root.join("proj-a")).unwrap();
    fs::write(
        root.join("proj-a").join("s1.jsonl"),
        row("m1", "2026-12-04T22:00:01Z", 100),
    )
    .unwrap();

    let mut scan = Scanner::new(root.clone());
    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 100.0)]);
    assert_eq!(scan.full_scans, 1);

    // 1. Replacing an ancestor (simulated by chain_id mismatch when OS holds watch)
    //    must invalidate the watch and force a full rescan.
    #[cfg(windows)]
    {
        if let Some(ws) = scan.watch.as_mut()
            && ws.chain_ids.len() >= 2
        {
            let parent_idx = ws.chain_ids.len() - 2;
            ws.chain_ids[parent_idx].1 ^= 1;
            ws.verified_at = Instant::now() - Duration::from_secs(VERIFIED_DIR_RECHECK_INTERVAL_SECS);
        }
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 100.0)]);
        assert_eq!(scan.full_scans, 2);
    }

    // 2. Replacing an ancestor with a symlink/junction must fail closed even after warm cache.
    if fs::rename(&ancestor, &moved_ancestor).is_err() {
        #[cfg(windows)]
        {
            scan.watch = None;
        }
        fs::rename(&ancestor, &moved_ancestor).unwrap();
    }
    #[cfg(windows)]
    if let Some(ws) = scan.watch.as_mut() {
        ws.verified_at = Instant::now() - Duration::from_secs(VERIFIED_DIR_RECHECK_INTERVAL_SECS);
    }
    let _redirect = RedirectGuard::new(ancestor, &moved_ancestor);
    assert!(scan.load(T0).is_err(), "redirected ancestor must fail closed");
    drop(_redirect);

    // 3. Real replacement ancestor with new transcript contents forces full rescan.
    fs::create_dir_all(root.join("proj-a")).unwrap();
    fs::write(
        root.join("proj-a").join("s1.jsonl"),
        row("m3", "2026-12-04T22:00:03Z", 700),
    )
    .unwrap();
    assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 3.0, 700.0)]);

    drop(scan);
    let _ = fs::remove_dir_all(&base);
}

#[cfg(windows)]
#[test]
fn root_replaced_during_scan_returns_no_events_and_keeps_no_cache() {
    let base = temp_root("fw-tokens-watch-post-scan");
    let root = base.join("projects");
    fs::create_dir_all(root.join("proj-a")).unwrap();
    let file = root.join("proj-a").join("s1.jsonl");
    fs::write(&file, row("m1", "2026-12-04T22:00:01Z", 100)).unwrap();

    let mut scan = Scanner::new(root);
    // Cold, then with a warm cache and unchanged files: neither may return events.
    for _ in 0..2 {
        scan.fail_next_root_check = true;
        scan.fail_next_watch_poll = true;
        assert!(scan.load(T0).is_err());
        assert!(scan.watch.is_none() && scan.events.is_none() && scan.files.is_empty());
        assert_eq!(scan.load(T0).unwrap().as_ref(), [(T0 + 1.0, 100.0)]);
    }

    drop(scan);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn evicting_expired_entry_with_compacted_dedupe_rebuilds_aggregate() {
    let base = temp_root("fw-tokens-evict-dedupe");
    let root = base.join("projects");
    fs::create_dir_all(root.join("proj-a")).unwrap();
    fs::create_dir_all(root.join("proj-b")).unwrap();

    let old_mtime = UNIX_EPOCH + Duration::from_secs(T0 as u64 + 10);
    let new_mtime = UNIX_EPOCH + Duration::from_secs(T0 as u64 + 100);
    let anon = |at: &str, input: u64| {
        json!({
            "type": "assistant",
            "timestamp": at,
            "message": {
                "model": "claude-opus-5-5",
                "usage": {"input_tokens": input}
            }
        })
        .to_string()
            + "\n"
    };

    // s1 precedes s2 lexicographically, so s1 claims "dup" and None at cutoff T0 + 5s.
    let s1 = root.join("proj-a").join("s1.jsonl");
    let s2 = root.join("proj-b").join("s2.jsonl");
    fs::write(
        &s1,
        [
            row("dup", "2026-12-04T22:00:01Z", 100),
            anon("2026-12-04T22:00:02Z", 150),
        ]
        .concat(),
    )
    .unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&s1)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();

    fs::write(
        &s2,
        [
            row("dup", "2026-12-04T22:00:30Z", 555),
            anon("2026-12-04T22:00:31Z", 333),
            row("new", "2026-12-04T22:00:35Z", 20),
        ]
        .concat(),
    )
    .unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&s2)
        .unwrap()
        .set_modified(new_mtime)
        .unwrap();

    let mut scan = Scanner::new(root.clone());
    assert_eq!(scan.load(T0 + 5.0).unwrap().as_ref(), [(T0 + 35.0, 20.0)]);
    assert_eq!(scan.load(T0 + 5.0).unwrap().as_ref(), [(T0 + 35.0, 20.0)]);
    #[cfg(windows)]
    let steady = scan.full_scans;
    assert_eq!(scan.load(T0 + 5.0).unwrap().as_ref(), [(T0 + 35.0, 20.0)]);
    #[cfg(windows)]
    assert_eq!(scan.full_scans, steady);
    assert!(scan.files[&s1].records.is_empty());
    assert_eq!(scan.files[&s1].pruned_ids.len(), 1);
    assert!(scan.files[&s1].pruned_none_id);

    // Advancing cutoff past s1's mtime evicts s1 without any file change on disk;
    // the rebuilt aggregate must un-deduplicate s2 and match a fresh full scan.
    let after = scan.load(T0 + 20.0).unwrap();
    let cold = Scanner::new(root).load(T0 + 20.0).unwrap();
    assert!(!scan.files.contains_key(&s1));
    assert_eq!(
        after.as_ref(),
        [(T0 + 30.0, 555.0), (T0 + 31.0, 333.0), (T0 + 35.0, 20.0)]
    );
    assert_eq!(after, cold);
    #[cfg(windows)]
    assert_eq!(scan.full_scans, steady + 1);
    assert_eq!(scan.load(T0 + 20.0).unwrap(), cold);
    #[cfg(windows)]
    assert_eq!(scan.full_scans, steady + 1);

    // Also cover an expired entry whose only compacted dedup state is pruned_none_id.
    let base_none = temp_root("fw-tokens-evict-none-id");
    let root_none = base_none.join("projects");
    fs::create_dir_all(root_none.join("proj-a")).unwrap();
    fs::create_dir_all(root_none.join("proj-b")).unwrap();
    let n1 = root_none.join("proj-a").join("s1.jsonl");
    let n2 = root_none.join("proj-b").join("s2.jsonl");
    fs::write(&n1, anon("2026-12-04T22:00:02Z", 150)).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&n1)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();
    fs::write(&n2, anon("2026-12-04T22:00:31Z", 333)).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&n2)
        .unwrap()
        .set_modified(new_mtime)
        .unwrap();

    let mut scan_none = Scanner::new(root_none.clone());
    assert!(scan_none.load(T0 + 5.0).unwrap().is_empty());
    assert!(scan_none.load(T0 + 5.0).unwrap().is_empty());
    #[cfg(windows)]
    let steady_none = scan_none.full_scans;
    assert!(scan_none.load(T0 + 5.0).unwrap().is_empty());
    #[cfg(windows)]
    assert_eq!(scan_none.full_scans, steady_none);
    assert!(scan_none.files[&n1].pruned_ids.is_empty());
    assert!(scan_none.files[&n1].pruned_none_id);

    let after_none = scan_none.load(T0 + 20.0).unwrap();
    let cold_none = Scanner::new(root_none).load(T0 + 20.0).unwrap();
    assert!(!scan_none.files.contains_key(&n1));
    assert_eq!(after_none.as_ref(), [(T0 + 31.0, 333.0)]);
    assert_eq!(after_none, cold_none);
    #[cfg(windows)]
    assert_eq!(scan_none.full_scans, steady_none + 1);

    // Also cover an expired transcript whose final JSON row lacks a trailing newline
    // (retained in `state.partial`), ensuring pruning evicts it and matches a cold scan.
    let base_partial = temp_root("fw-tokens-evict-partial");
    let root_partial = base_partial.join("projects");
    fs::create_dir_all(root_partial.join("proj-a")).unwrap();
    fs::create_dir_all(root_partial.join("proj-b")).unwrap();
    let p1 = root_partial.join("proj-a").join("s1.jsonl");
    let p2 = root_partial.join("proj-b").join("s2.jsonl");
    let p1_row = row("dup-partial", "2026-12-04T22:00:02Z", 100);
    fs::write(&p1, p1_row.trim_end_matches('\n')).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&p1)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();
    fs::write(&p2, row("dup-partial", "2026-12-04T22:00:30Z", 444)).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&p2)
        .unwrap()
        .set_modified(new_mtime)
        .unwrap();

    let mut scan_partial = Scanner::new(root_partial.clone());
    assert!(scan_partial.load(T0 + 5.0).unwrap().is_empty());
    assert!(scan_partial.load(T0 + 5.0).unwrap().is_empty());
    #[cfg(windows)]
    let steady_partial = scan_partial.full_scans;
    assert!(scan_partial.load(T0 + 5.0).unwrap().is_empty());
    #[cfg(windows)]
    assert_eq!(scan_partial.full_scans, steady_partial);
    assert!(scan_partial.files[&p1].partial.is_empty());
    assert_eq!(scan_partial.files[&p1].pruned_ids.len(), 1);

    let after_partial = scan_partial.load(T0 + 20.0).unwrap();
    let cold_partial = Scanner::new(root_partial).load(T0 + 20.0).unwrap();
    assert!(!scan_partial.files.contains_key(&p1));
    assert_eq!(after_partial.as_ref(), [(T0 + 30.0, 444.0)]);
    assert_eq!(after_partial, cold_partial);
    #[cfg(windows)]
    assert_eq!(scan_partial.full_scans, steady_partial + 1);

    drop(scan);
    drop(scan_none);
    drop(scan_partial);
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&base_none);
    let _ = fs::remove_dir_all(&base_partial);
}
