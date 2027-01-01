use super::*;
use crate::hook_timers::{HookRunStatus, HookTimerAccess};
use std::fs;

#[test]
fn estop_before_write_fails_closed_without_waiting_for_a_mutation() {
    let dir = storage::tests::temp_root("estop-before-write");
    let check = DispatchCheck::prepare(&dir).unwrap();
    let other = storage::tests::temp_root("estop-independent");
    let independent = DispatchCheck::prepare(&other).unwrap();
    let slot = pause_slot(&dir).unwrap();
    let held = slot.lock().unwrap();
    assert!(!independent.blocked_before_write());
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = send.send(check.blocked_before_write());
    });
    let denied = receive.recv_timeout(std::time::Duration::from_secs(3));
    drop(held);
    worker.join().unwrap();
    assert!(denied.unwrap());
}

#[test]
fn estop_cross_process_lock_serializes_concurrent_engage_and_clear() {
    use std::{thread, time::Duration};
    let tmp = storage::tests::TempDir::new("estop-xproc");
    let dir = tmp.path().join("daemon");
    let latch = estop_latch_path(&dir).unwrap();
    let lock_path = estop_lock_path(&dir).unwrap();
    engage(&dir, Some("initial".into()), Utc::now()).unwrap();
    assert!(dir.join(NAME).is_file() && latch.is_file());

    // Hold the sibling OS lock (simulating another process mid-mutation) without
    // holding PAUSED; clear must wait before removing either file, and active()
    // must remain responsive without deadlocking.
    let guard = storage::store_lock(&lock_path).unwrap();
    let clear_dir = dir.clone();
    let clearer = thread::spawn(move || clear(&clear_dir));
    thread::sleep(Duration::from_millis(80));
    assert!(!clearer.is_finished(), "clear must wait for sibling OS lock");
    assert!(active(&dir));
    assert!(dir.join(NAME).is_file() && latch.is_file());
    drop(guard);
    clearer.join().unwrap().unwrap();
    assert!(!dir.join(NAME).exists() && !latch.exists());

    // Simulate the P1 interleaving: Process A holds the lock mid-DELETE (ESTOP
    // already removed, latch about to be removed) while Process B starts POST.
    // Process B must serialize behind Process A so A cannot strip B's latch.
    engage(&dir, Some("before-race".into()), Utc::now()).unwrap();
    let guard = storage::store_lock(&lock_path).unwrap();
    fs::remove_file(dir.join(NAME)).unwrap();
    let engage_dir = dir.clone();
    let engager =
        thread::spawn(move || engage(&engage_dir, Some("after-race".into()), Utc::now()));
    thread::sleep(Duration::from_millis(80));
    assert!(!engager.is_finished(), "engage must wait for sibling OS lock");
    assert!(!dir.join(NAME).exists(), "engage must not write ESTOP before lock");
    fs::remove_file(&latch).unwrap();
    drop(guard);
    engager.join().unwrap().unwrap();

    // Both files must be intact, surviving directory replacement + restart.
    assert!(dir.join(NAME).is_file() && latch.is_file());
    fs::rename(&dir, tmp.path().join("old")).unwrap();
    fs::create_dir(&dir).unwrap();
    assert!(PAUSED.lock().unwrap().remove(&pause_key(&dir)).is_some());
    assert!(active(&dir));
    clear(&dir).unwrap();
    assert!(!active(&dir) && !latch.exists());
}

#[test]
fn estop_second_daemon_resumes_after_directory_replacement_and_external_clear() {
    let tmp = storage::tests::TempDir::new("estop-second-daemon");
    let dir = tmp.path().join("daemon");
    let latch = estop_latch_path(&dir).unwrap();
    engage(&dir, Some("halt".into()), Utc::now()).unwrap();
    assert!(active(&dir));
    // Capture Daemon A's PAUSED record (original dir handle + clear_gen = 0).
    let daemon_a_record = PAUSED.lock().unwrap().remove(&pause_key(&dir)).unwrap();

    // Directory is replaced while paused.
    fs::rename(&dir, tmp.path().join("old-dir")).unwrap();
    fs::create_dir(&dir).unwrap();

    // Restore Daemon A's stale record: WITHOUT an explicit clear, Daemon A must stay paused.
    PAUSED
        .lock()
        .unwrap()
        .insert(pause_key(&dir), daemon_a_record);
    assert!(active(&dir));

    // Simulate Daemon B (an independent process without Daemon A's PAUSED entry) calling clear().
    let daemon_a_saved = PAUSED.lock().unwrap().remove(&pause_key(&dir)).unwrap();
    clear(&dir).unwrap();
    assert!(!latch.exists());

    // Restore Daemon A's stale handle (pointing at old-dir with old clear_gen):
    // Daemon A now sees the advanced persisted clear generation and resumes cleanly.
    PAUSED
        .lock()
        .unwrap()
        .insert(pause_key(&dir), daemon_a_saved);
    assert!(!active(&dir));

    // A subsequent manual pause + directory replacement WITHOUT clear must still fail closed.
    fs::write(dir.join(NAME), b"").unwrap();
    assert!(active(&dir));
    fs::rename(&dir, tmp.path().join("old-dir-2")).unwrap();
    fs::create_dir(&dir).unwrap();
    assert!(active(&dir));
    clear(&dir).unwrap();
    assert!(!active(&dir));
}

#[test]
fn estop_clear_rejects_directory_replacement_or_latch_swap_during_mutation() {
    // 1. Directory replaced between ESTOP removal and latch removal -> fail closed, keep latch.
    let tmp = storage::tests::TempDir::new("estop-clear-dir-race");
    let dir = tmp.path().join("daemon");
    let latch = estop_latch_path(&dir).unwrap();
    let gen_file = estop_gen_path(&dir).unwrap();
    engage(&dir, Some("race".into()), Utc::now()).unwrap();
    // Drop PAUSED handle so Windows allows renaming `dir` if needed; the hook runs
    // while `clear_with_hook` holds `state_vdir` (Unix allows rename, Windows blocks it).
    let moved = tmp.path().join("replaced");
    let result = clear_with_hook(&dir, || {
        if fs::rename(&dir, &moved).is_ok() {
            let _ = fs::create_dir(&dir);
        }
    });
    if moved.exists() {
        assert!(result.is_err(), "directory replacement during clear must fail");
        assert!(latch.is_file(), "latch must survive mid-clear directory swap");
        assert!(!gen_file.exists(), "clear_gen must not advance on failed clear");
        assert!(active(&dir));
        clear(&dir).unwrap();
        assert!(!active(&dir));
    } else {
        // On Windows, VerifiedDir's open handle prevents renaming `dir` mid-clear entirely.
        assert!(result.is_ok());
        assert!(!active(&dir));
    }

    // 2. Unrelated file swapped into latch path between pre-check and delete -> never deleted.
    let tmp2 = storage::tests::TempDir::new("estop-clear-latch-race");
    let dir2 = tmp2.path().join("daemon");
    let latch2 = estop_latch_path(&dir2).unwrap();
    let gen2 = estop_gen_path(&dir2).unwrap();
    engage(&dir2, Some("latch-swap".into()), Utc::now()).unwrap();
    let res2 = clear_with_hook(&dir2, || {
        fs::write(&latch2, b"unrelated!").unwrap();
    });
    assert!(res2.is_err(), "swapped latch content must abort deletion");
    assert_eq!(fs::read(&latch2).unwrap(), b"unrelated!");
    assert!(!gen2.exists(), "clear_gen must not advance when latch verification fails");
    assert!(active(&dir2));
    fs::remove_file(&latch2).unwrap();
    clear(&dir2).unwrap();
    assert!(!active(&dir2));
}

#[test]
fn estop_preserves_unrelated_gen_sibling_and_rejects_gen_redirect() {
    let tmp = storage::tests::TempDir::new("estop-gen-collision");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let gen_file = estop_gen_path(&dir).unwrap();
    fs::write(&gen_file, b"unrelated-gen").unwrap();
    assert!(active(&dir));
    assert!(engage(&dir, None, Utc::now()).is_err());
    assert!(clear(&dir).is_err());
    assert_eq!(fs::read(&gen_file).unwrap(), b"unrelated-gen");
    fs::remove_file(&gen_file).unwrap();

    let target = tmp.path().join("other");
    fs::create_dir(&target).unwrap();
    let _guard = storage::tests::RedirectGuard::new(gen_file, &target);
    assert!(active(&dir));
    assert!(engage(&dir, None, Utc::now()).is_err());
    assert!(clear(&dir).is_err());
    assert!(target.is_dir());
}

#[test]
fn estop_lock_redirect_fails_closed_on_engage_and_clear() {
    let tmp = storage::tests::TempDir::new("estop-lock-link");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let target = tmp.path().join("other");
    fs::create_dir(&target).unwrap();
    let _guard = storage::tests::RedirectGuard::new(estop_lock_path(&dir).unwrap(), &target);
    assert!(engage(&dir, Some("locked-out".into()), Utc::now()).is_err());
    assert!(active(&dir) && dir.join(NAME).is_file());
    assert!(clear(&dir).is_err());
    assert!(active(&dir) && dir.join(NAME).is_file());
    drop(_guard);
    clear(&dir).unwrap();
    assert!(!active(&dir));
}

#[test]
fn estop_survives_restart_after_directory_replacement() {
    let tmp = storage::tests::TempDir::new("estop-restart");
    let dir = tmp.path().join("daemon");
    let latch = estop_latch_path(&dir).unwrap();
    engage(&dir, None, Utc::now()).unwrap();
    assert!(latch.is_file());
    fs::rename(&dir, tmp.path().join("old")).unwrap();
    fs::create_dir(&dir).unwrap();
    // Forget only this test's handle to simulate a fresh process.
    assert!(PAUSED.lock().unwrap().remove(&pause_key(&dir)).is_some());
    assert!(active(&dir));
    let state = status(&dir);
    assert!(state.active && state.corrupt);
    clear(&dir).unwrap();
    assert!(!active(&dir) && !latch.exists() && !dir.join(NAME).exists());
}

#[cfg(windows)]
#[test]
fn estop_manual_pause_survives_case_variant_after_replacement() {
    let tmp = storage::tests::TempDir::new("estop-case");
    let dir = tmp.path().join("Daemon");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(NAME), []).unwrap();
    assert!(active(&dir));
    fs::rename(&dir, tmp.path().join("old")).unwrap();
    fs::create_dir(&dir).unwrap();
    let alias = tmp.path().join("daemon");
    assert!(active(&alias));
    clear(&alias).unwrap();
    assert!(!active(&dir));
}

#[test]
fn estop_preserves_unrelated_sibling_file() {
    let tmp = storage::tests::TempDir::new("estop-collision");
    let dir = tmp.path().join("daemon");
    let latch = estop_latch_path(&dir).unwrap();
    fs::write(&latch, b"unrelated").unwrap();
    assert!(engage(&dir, None, Utc::now()).is_err());
    assert!(active(&dir));
    assert!(clear(&dir).is_err());
    assert_eq!(fs::read(latch).unwrap(), b"unrelated");
}

#[test]
fn estop_latch_rejects_redirects() {
    let tmp = storage::tests::TempDir::new("estop-latch-link");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let target = tmp.path().join("other");
    fs::create_dir(&target).unwrap();
    let _guard = storage::tests::RedirectGuard::new(estop_latch_path(&dir).unwrap(), &target);
    assert!(active(&dir));
    assert!(engage(&dir, None, Utc::now()).is_err());
    assert!(clear(&dir).is_err());
    assert!(target.is_dir());
}

#[test]
fn estop_survives_hook_tick_and_another_writer_recreating_the_directory() {
    let tmp = storage::tests::TempDir::new("estop-hook-rename");
    let dir = tmp.path().join("daemon");
    engage(&dir, None, Utc::now()).unwrap();
    let access = HookTimerAccess::open(&dir);
    fs::rename(&dir, tmp.path().join("paused")).unwrap();
    assert_eq!(access.service().unwrap().tick(0).executed, 0);
    assert!(!dir.exists());
    storage::ensure_dir_no_reparse(&dir).unwrap();
    assert!(active(&dir) && status(&dir).corrupt);
    clear(&dir).unwrap();
    assert!(!active(&dir));
}

#[test]
fn estop_replacement_between_checks_does_not_release_manual_pause() {
    let tmp = storage::tests::TempDir::new("estop-manual-rename");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(NAME), b"").unwrap();
    assert!(active(&dir));
    fs::rename(&dir, tmp.path().join("paused")).unwrap();
    fs::create_dir(&dir).unwrap();
    assert!(active(&dir));
    clear(&dir).unwrap();
}

#[test]
fn estop_clear_requires_an_existing_directory() {
    let tmp = storage::tests::TempDir::new("estop-missing");
    let dir = tmp.path().join("missing");
    assert_eq!(clear(&dir).unwrap_err().kind(), io::ErrorKind::NotFound);
    assert!(!dir.exists());
}

#[test]
fn missing_or_renamed_directory_never_releases_estop() {
    let tmp = storage::tests::TempDir::new("estop-rename");
    let dir = tmp.path().join("daemon");
    assert!(active(&dir));
    fs::create_dir(&dir).unwrap();
    assert!(!active(&dir));
    engage(&dir, None, Utc::now()).unwrap();
    fs::rename(&dir, tmp.path().join("paused")).unwrap();
    let state = status(&dir);
    assert!(state.active && state.corrupt);
}

#[test]
fn estop_only_absence_releases_admission() {
    let tmp = storage::tests::TempDir::new("estop");
    let dir = tmp.path();
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(NAME);
    assert!(!active(dir));
    for bytes in [
        b"".as_slice(),
        b"{",
        br#"{"active":false}"#,
        &[b' '; MAX_SENTINEL_BYTES + 1],
    ] {
        fs::write(&path, bytes).unwrap();
        let state = status(dir);
        assert!(state.active && state.corrupt);
        assert!(state.reason.unwrap().contains("fail-closed"));
    }
    clear(dir).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(active(dir) && status(dir).corrupt);
    assert!(clear(dir).is_err());
    assert!(active(dir));
}

#[test]
fn estop_blocks_background_hook_processes() {
    let tmp = storage::tests::TempDir::new("estop-hook");
    let access = HookTimerAccess::open(tmp.path());
    let service = access.service().unwrap();
    let input = serde_json::from_value(serde_json::json!({
        "name": "paused", "command": std::env::current_exe().unwrap(),
        "args": ["--help"],
        "cadence": {"kind":"interval", "interval_secs": 3600}
    }))
    .unwrap();
    let timer = service.store().create(input, 0).unwrap();
    service.request_run(&timer.id, 1).unwrap();
    engage(tmp.path(), None, Utc::now()).unwrap();
    assert_eq!(service.tick(3_600_000).executed, 0);
    assert_eq!(service.pending_runs(), 1);
    assert!(service.run_timer_now(&timer.id, 3_600_000).is_err());
    assert_eq!(service.drain_pending(3_600_000).executed, 0);
    assert_eq!(service.pending_runs(), 1);
    let timer = service.store().get(&timer.id).unwrap().unwrap();
    assert_eq!(timer.run_count, 1);
    assert_eq!(timer.last_error, None);
    clear(tmp.path()).unwrap();
    assert_eq!(service.drain_pending(3_600_000).executed, 1);
    let log = service.run_timer_now(&timer.id, 3_600_001).unwrap();
    assert_eq!(log.status, HookRunStatus::Succeeded, "{log:?}");
}

#[test]
fn estop_metadata_is_strict_and_accepts_bom_and_sanitizes_activated_by() {
    let tmp = storage::tests::TempDir::new("estop-metadata");
    let dir = tmp.path();
    let path = dir.join(NAME);
    engage(dir, Some(" \u{202a}\0go\n\u{2069}od\x7f ".into()), Utc::now()).unwrap();
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, [b"\xef\xbb\xbf".as_slice(), &bytes].concat()).unwrap();
    assert_eq!(status(dir).reason.as_deref(), Some("go  od"));
    // Hand-edited activated_by with control/bidi chars is stripped; control-only is corrupt.
    let mut dirty_actor: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    dirty_actor["activated_by"] = " \u{202e}ops\x07\n_user\u{2069} ".into();
    fs::write(&path, dirty_actor.to_string()).unwrap();
    let cleaned = status(dir);
    assert!(cleaned.active && !cleaned.corrupt);
    assert_eq!(cleaned.activated_by.as_deref(), Some("ops_user"));

    for (key, value) in [
        ("scope", "local"),
        ("activated_by", "  "),
        ("activated_by", "\x00\u{202e}\n"),
        ("extra", "value"),
    ] {
        let mut data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        data[key] = value.into();
        fs::write(&path, data.to_string()).unwrap();
        let state = status(dir);
        assert!(state.active && state.corrupt);
    }
    engage(dir, Some(" \t ".into()), Utc::now()).unwrap();
    assert_eq!(status(dir).reason, None);
    clear(dir).unwrap();
}

#[test]
fn estop_audit_records_sanitized_mutations_and_rejects_redirects() {
    let tmp = storage::tests::TempDir::new("estop-audit");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    record_audit(
        &dir,
        EstopAuditRecord {
            timestamp: "2026-12-22T05:00:00Z".into(),
            action: "engage".into(),
            actor: "\u{202e}local_api\n".into(),
            outcome: "ok".into(),
            error: None,
            active: true,
            corrupt: false,
            reason: Some(" \x00deploy\nfreeze\u{2069} ".into()),
            prior_activated_at: None,
            prior_activated_by: None,
        },
    )
    .unwrap();
    let lines = fs::read_to_string(dir.join(audit::AUDIT_FILE)).unwrap();
    let entry: EstopAuditRecord = serde_json::from_str(lines.trim()).unwrap();
    assert_eq!(entry.action, "engage");
    assert_eq!(entry.actor, "local_api");
    assert_eq!(entry.reason.as_deref(), Some("deploy freeze"));
    assert_eq!(entry.outcome, "ok");

    // Redirect at audit file must fail closed without touching target.
    fs::remove_file(dir.join(audit::AUDIT_FILE)).unwrap();
    let target = tmp.path().join("victim");
    fs::write(&target, b"keep").unwrap();
    let _guard = storage::tests::RedirectGuard::new(dir.join(audit::AUDIT_FILE), &target);
    assert!(record_audit(&dir, entry.clone()).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"keep");
    drop(_guard);

    // Lock must be acquired BEFORE VerifiedDir::strict so a directory replacement
    // occurring while waiting on the lock writes the audit record to the new dir.
    let lock_path = estop_lock_path(&dir).unwrap();
    let guard = storage::store_lock(&lock_path).unwrap();
    let audit_dir = dir.clone();
    let writer = std::thread::spawn(move || record_audit(&audit_dir, entry));
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(!writer.is_finished(), "record_audit must wait on ESTOP lock");
    let moved = tmp.path().join("daemon-old");
    fs::rename(&dir, &moved).unwrap();
    fs::create_dir(&dir).unwrap();
    drop(guard);
    writer.join().unwrap().unwrap();
    assert!(!moved.join(audit::AUDIT_FILE).exists());
    assert!(dir.join(audit::AUDIT_FILE).is_file());
}

#[test]
fn estop_clear_generation_overflow_and_failed_gen_write_never_reopen() {
    let tmp = storage::tests::TempDir::new("estop-gen-overflow");
    let dir = tmp.path().join("daemon");
    let latch = estop_latch_path(&dir).unwrap();
    let gen_file = estop_gen_path(&dir).unwrap();

    // 1. u64::MAX generation overflow must fail BEFORE removing ESTOP or latch.
    engage(&dir, Some("keep-on-overflow".into()), Utc::now()).unwrap();
    fs::write(&gen_file, format!("Orbis ESTOP gen {}\n", u64::MAX)).unwrap();
    assert!(clear(&dir).is_err());
    assert!(dir.join(NAME).is_file(), "ESTOP must remain intact on gen overflow");
    assert!(latch.is_file(), "latch must remain intact on gen overflow");
    let st = status(&dir);
    assert!(st.active && !st.corrupt);
    assert_eq!(st.reason.as_deref(), Some("keep-on-overflow"));

    // 2. Manual ESTOP (no latch) at u64::MAX also fails before removing ESTOP.
    fs::remove_file(&latch).unwrap();
    assert!(clear(&dir).is_err());
    assert!(dir.join(NAME).is_file(), "manual ESTOP must remain intact on gen overflow");
    assert!(active(&dir));

    // 3. Failed clear_gen write mid-clear (with latch) must keep latch intact so admission stays closed.
    fs::remove_file(&gen_file).unwrap();
    engage(&dir, Some("keep-on-gen-fail".into()), Utc::now()).unwrap();
    let res = clear_with_hook(&dir, || {
        fs::write(&gen_file, b"corrupt-gen").unwrap();
    });
    assert!(res.is_err(), "corrupted gen file mid-clear must fail");
    assert!(latch.is_file(), "latch must survive failed gen write");
    assert!(active(&dir), "failed DELETE must never reopen admission");
    fs::remove_file(&gen_file).unwrap();
    clear(&dir).unwrap();
    assert!(!active(&dir));
}

#[test]
fn estop_failed_write_pauses_without_overwriting_existing_reason() {
    let tmp = storage::tests::TempDir::new("estop-size");
    let dir = tmp.path();
    let oversized = || Some("x".repeat(MAX_SENTINEL_BYTES));
    assert!(engage(dir, oversized(), Utc::now()).is_err());
    assert!(active(dir) && status(dir).corrupt);
    engage(dir, Some("keep".into()), Utc::now()).unwrap();
    assert!(engage(dir, oversized(), Utc::now()).is_err());
    assert_eq!(status(dir).reason.as_deref(), Some("keep"));
    clear(dir).unwrap();
}

#[test]
fn estop_rejects_redirects() {
    let tmp = storage::tests::TempDir::new("estop-link");
    let dir = tmp.path();
    let target = dir.join("other");
    engage(&target, None, Utc::now()).unwrap();
    let _guard = storage::tests::RedirectGuard::new(dir.join(NAME), &target);
    assert!(active(dir) && status(dir).corrupt);
    assert!(engage(dir, None, Utc::now()).is_err());
    assert!(clear(dir).is_err());
    assert!(active(&target) && !status(&target).corrupt);
}

#[cfg(unix)]
#[test]
fn estop_unreadable_file_keeps_pause() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = storage::tests::TempDir::new("estop-mode");
    let dir = tmp.path();
    engage(dir, None, Utc::now()).unwrap();
    let path = dir.join(NAME);
    let mode = fs::metadata(&path).unwrap().permissions();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    // Privileged CI processes can bypass mode bits.
    let unreadable = fs::File::open(&path).is_err();
    let state = status(dir);
    fs::set_permissions(&path, mode).unwrap();
    assert!(state.active);
    if unreadable {
        assert!(state.corrupt);
    }
    assert!(!status(dir).corrupt);
    clear(dir).unwrap();
}

#[cfg(windows)]
#[test]
fn estop_unreadable_file_keeps_pause() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = storage::tests::TempDir::new("estop-lock");
    let dir = tmp.path();
    engage(dir, None, Utc::now()).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(dir.join(NAME))
        .unwrap();
    assert!(active(dir) && status(dir).corrupt);
    assert!(clear(dir).is_err());
    drop(lock);
    assert!(!status(dir).corrupt);
    clear(dir).unwrap();
}

#[test]
fn estop_failed_removal_preserves_pause_after_replacement() {
    for manual in [true, false] {
        let tmp = storage::tests::TempDir::new("estop-unlink");
        let dir = tmp.path().join("daemon");
        fs::create_dir(&dir).unwrap();
        if manual {
            fs::write(dir.join(NAME), b"manual").unwrap();
        } else {
            engage(&dir, None, Utc::now()).unwrap();
        }
        assert!(active(&dir));
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(NAME)).unwrap()
        };
        #[cfg(unix)]
        let original = {
            use std::os::unix::fs::PermissionsExt;
            let original = fs::metadata(&dir).unwrap().permissions();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
            if fs::File::create(dir.join("privileged")).is_ok() {
                fs::set_permissions(&dir, original).unwrap();
                continue;
            }
            original
        };
        assert!(clear(&dir).is_err());
        assert!(!estop_gen_path(&dir).unwrap().exists());
        #[cfg(windows)]
        drop(held);
        #[cfg(unix)]
        fs::set_permissions(&dir, original).unwrap();
        fs::rename(&dir, tmp.path().join("old")).unwrap();
        fs::create_dir(&dir).unwrap();
        assert!(active(&dir));
        clear(&dir).unwrap();
    }
}

#[test]
fn estop_concurrent_post_delete_audit_order_matches_admission() {
    let tmp = storage::tests::TempDir::new("estop-order");
    let dir = tmp.path();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for post in [false, true] {
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                audit::mutate(dir, post, None, Utc::now()).unwrap();
            });
        }
    });
    let raw = fs::read_to_string(dir.join(audit::AUDIT_FILE)).unwrap();
    let rows: Vec<EstopAuditRecord> = raw.lines().map(|s| serde_json::from_str(s).unwrap()).collect();
    assert_eq!(rows.len(), 3);
    let intent = rows.iter().position(|r| r.outcome == "intent").unwrap();
    assert_eq!(rows[intent + 1].action, "clear");
    assert_eq!(rows[intent + 1].outcome, "ok");
    assert_eq!(rows[intent].active, intent == 1);
    assert_eq!(active(dir), rows[2].action == "engage");
    clear(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn estop_interrupted_latch_unlink_blocks_until_explicit_retry() {
    let tmp = storage::tests::TempDir::new("estop-staged");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let staged = tmp.path().join(".daemon.estop-latch.removing");
    fs::write(&staged, LATCH).unwrap();
    assert!(active(&dir));
    clear(&dir).unwrap();
    assert!(!staged.exists());
    assert!(!active(&dir));
}

#[test]
fn estop_closes_t3_sessions_once_per_engage_and_repeats_only_the_stop_action() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    let closed = || crate::t3_chat::CLOSED.get();
    let tmp = storage::tests::TempDir::new("estop-sessions");
    let dir = tmp.path().join("daemon");
    // Without an event bus, for both the direct call and the HTTP path.
    let before = closed();
    engage(&dir, None, Utc::now()).unwrap();
    assert_eq!(closed(), before + 1);
    audit::mutate(&dir, true, None, Utc::now()).unwrap();
    assert_eq!(closed(), before + 2);

    // An ESTOP from another process is first seen by a poll.
    let bus = crate::sse::EventBus::new();
    let actions = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&actions);
    on_active(&bus, move || { count.fetch_add(1, Ordering::SeqCst); });
    let before = closed();
    for _ in 0..5 {
        poll(&dir, &bus);
    }
    notify(&bus, true);
    assert_eq!((closed(), actions.load(Ordering::SeqCst)), (before + 1, 6));
    clear(&dir).unwrap();
    poll(&dir, &bus);
    assert_eq!(closed(), before + 1);
    engage(&dir, None, Utc::now()).unwrap();
    let before = closed();
    poll(&dir, &bus);
    assert_eq!(closed(), before + 1);
    clear(&dir).unwrap();
}

#[test]
fn estop_poller_wakes_on_external_sentinel_latch_and_coexists_with_engage_clear() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    let tmp = storage::tests::TempDir::new("estop-poller");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let bus = crate::sse::EventBus::new();
    let actions = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&actions);
    on_active(&bus, move || { count.fetch_add(1, Ordering::SeqCst); });

    let mut poller = Poller::new(&dir);
    // Prime watch while inactive; repeated idle polls must keep working and
    // must not block direct active()/engage()/clear() checks.
    poller.poll(&bus);
    poller.poll(&bus);
    assert_eq!(actions.load(Ordering::SeqCst), 0);
    assert!(!active(&dir));

    // External process drops ESTOP file directly.
    fs::write(dir.join(NAME), b"{}").unwrap();
    poller.poll(&bus);
    assert_eq!(actions.load(Ordering::SeqCst), 1);
    assert!(active(&dir));

    // Explicit clear works while Poller exists, and subsequent poll clears bus state.
    clear(&dir).unwrap();
    poller.poll(&bus);
    assert!(!*bus.last_estop.lock().unwrap());
    poller.poll(&bus);
    assert_eq!(actions.load(Ordering::SeqCst), 1);

    // Engage via API path while Poller holds watch, then clear cleanly.
    engage(&dir, Some("poller-test".into()), Utc::now()).unwrap();
    poller.poll(&bus);
    assert_eq!(actions.load(Ordering::SeqCst), 2);
    clear(&dir).unwrap();
    poller.poll(&bus);
    assert!(!*bus.last_estop.lock().unwrap());

    // External sibling latch creation wakes the watcher immediately.
    fs::write(estop_latch_path(&dir).unwrap(), LATCH).unwrap();
    poller.poll(&bus);
    assert_eq!(actions.load(Ordering::SeqCst), 3);
    clear(&dir).unwrap();
    poller.poll(&bus);
    assert!(!*bus.last_estop.lock().unwrap());
    drop(poller);
}

#[test]
fn estop_poller_follows_a_renamed_and_recreated_state_dir() {
    let tmp = storage::tests::TempDir::new("estop-poller-swap");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let bus = crate::sse::EventBus::new();
    let mut poller = Poller::new(&dir);
    poller.poll(&bus);
    poller.poll(&bus);

    fs::rename(&dir, tmp.path().join("daemon-old")).unwrap();
    fs::create_dir(&dir).unwrap();
    poller.poll(&bus);
    assert!(!*bus.last_estop.lock().unwrap());
    // The state watch alone must see the new directory. A file created there can also
    // touch the parent, which would hide a watch still bound to the old directory.
    #[cfg(windows)]
    {
        let (_, state_watch) = poller.watches.as_mut().unwrap();
        fs::write(dir.join("probe"), b"").unwrap();
        assert!(state_watch.poll_changed().unwrap());
    }

    fs::write(dir.join(NAME), b"{}").unwrap();
    poller.poll(&bus);
    assert!(*bus.last_estop.lock().unwrap());
}

#[test]
fn estop_check_fails_closed_when_an_ancestor_is_replaced_during_the_check() {
    let tmp = storage::tests::TempDir::new("estop-ancestor-swap");
    let ancestor = tmp.path().join("home");
    let dir = ancestor.join("state").join("daemon");
    fs::create_dir_all(&dir).unwrap();
    assert!(!active(&dir));

    let mut swapped = false;
    let blocked = check_with_hook(&dir, None, || {
        swapped = fs::rename(&ancestor, tmp.path().join("home-old")).is_ok();
        if swapped {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(NAME), b"{}").unwrap();
        }
    });
    // Windows refuses the rename while the check holds its ancestors open.
    assert_eq!(swapped, cfg!(unix));
    assert_eq!(blocked.unwrap(), swapped);
    assert_eq!(active(&dir), swapped);
}

#[test]
fn estop_pin_confirms_only_a_sentinel_on_disk_at_the_current_path() {
    let tmp = storage::tests::TempDir::new("estop-pin");
    let dir = tmp.path().join("daemon");
    fs::create_dir(&dir).unwrap();
    let pin = Pinned::open(&dir).unwrap();
    assert!(!pin.status().active && !pin.holds_sentinel());

    engage_locked(&dir, Some("halt".into()), Utc::now(), true, "local_api", Some(&pin)).unwrap();
    assert!(pin.holds_sentinel());
    assert_eq!(pin.status().reason.as_deref(), Some("halt"));
    // The pause in memory and the latch still block work, but neither confirms the write.
    fs::remove_file(dir.join(NAME)).unwrap();
    assert!(active(&dir));
    assert!(!pin.holds_sentinel());
    assert!(pin.status().active && pin.status().corrupt);

    // Windows refuses to replace a pinned directory. Elsewhere a pin whose directory was
    // replaced confirms nothing, and the write follows the path.
    let moved = tmp.path().join("daemon-old");
    let replaced = fs::rename(&dir, &moved).is_ok();
    assert_eq!(replaced, cfg!(unix));
    if replaced {
        fs::create_dir(&dir).unwrap();
        assert!(pin.verify().is_err() && !pin.holds_sentinel());
    }
    engage_locked(&dir, Some("again".into()), Utc::now(), true, "local_api", Some(&pin)).unwrap();
    assert_eq!(pin.holds_sentinel(), !replaced);
    assert!(!moved.join(NAME).exists());
    assert_eq!(status(&dir).reason.as_deref(), Some("again"));
    drop(pin);
    clear(&dir).unwrap();
    assert!(!active(&dir));
}

#[cfg(unix)]
#[test]
fn estop_pin_notices_a_replaced_ancestor() {
    let tmp = storage::tests::TempDir::new("estop-pin-ancestor");
    let ancestor = tmp.path().join("home");
    let dir = ancestor.join("state").join("daemon");
    fs::create_dir_all(&dir).unwrap();
    let pin = Pinned::open(&dir).unwrap();
    engage_locked(&dir, None, Utc::now(), true, "local_api", Some(&pin)).unwrap();
    assert!(pin.holds_sentinel());
    fs::rename(&ancestor, tmp.path().join("home-old")).unwrap();
    fs::create_dir_all(&dir).unwrap();
    assert!(pin.verify().is_err() && !pin.holds_sentinel());
    engage_locked(&dir, None, Utc::now(), true, "local_api", Some(&pin)).unwrap();
    assert!(dir.join(NAME).is_file());
}
