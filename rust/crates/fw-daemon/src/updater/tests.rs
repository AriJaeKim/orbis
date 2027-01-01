use super::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime};

const PLENTY: Option<u64> = Some(u64::MAX);
/// Payload size in the fixture ("new release"), as staged beside the target.
const PAYLOAD_LEN: u64 = 11;
/// Base executable size in the fixture ("old release"), as written to the snapshot.
const BASE_LEN: u64 = 11;

struct Fixture {
    dir: PathBuf,
    bundle: PathBuf,
    key: SigningKey,
}
impl Fixture {
    fn new() -> Self {
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).unwrap();
        let dir = base.join(format!(
            "fw-update-test-{}",
            crate::storage::nonce().unwrap()
        ));
        let bundle = dir.join("bundle");
        fs::create_dir_all(&bundle).unwrap();
        fs::write(dir.join(TARGET), b"old release").unwrap();
        fs::write(bundle.join("payload"), b"new release").unwrap();
        let f = Self {
            dir,
            bundle,
            key: SigningKey::from_bytes(&[29; 32]),
        };
        f.sign(f.fields());
        f
    }
    fn fields(&self) -> Value {
        json!({"schema":1,"size":11,"product":"fleet-watch","target":platform(),"from_version":"1.2.3",
            "version":"1.2.4","sha256":digest(b"new release"),"from_sha256":digest(b"old release")})
    }
    fn sign(&self, mut fields: Value) {
        let sorted: std::collections::BTreeMap<_, _> = fields.as_object().unwrap().iter().collect();
        let bytes = serde_json::to_vec(&sorted).unwrap();
        fields["signature"] = json!(hex::encode(self.key.sign(&bytes).to_bytes()));
        fs::write(
            self.bundle.join("manifest.json"),
            serde_json::to_vec_pretty(&fields).unwrap(),
        )
        .unwrap()
    }
    fn run(&self, health: impl FnOnce(&Path, &str) -> io::Result<()>) -> io::Result<Applied> {
        self.run_trial(PLENTY, |p, v| health(p, v).map(|()| TrialReport::Prepared))
    }
    fn run_trial(
        &self,
        free: Option<u64>,
        trial: impl FnOnce(&Path, &str) -> io::Result<TrialReport>,
    ) -> io::Result<Applied> {
        apply_key(
            &self.dir,
            &self.bundle,
            self.key.verifying_key().to_bytes(),
            |_| free,
            trial,
        )
    }
    fn rollbacks(&self) -> u32 {
        state(&self.dir).unwrap().consecutive_rollbacks
    }
    /// Leaves the directory as a crash mid-trial would: journal + snapshot + trial binary.
    fn interrupted_trial(&self) {
        self.interrupted_trial_with_id(Some(&crate::storage::nonce().unwrap()));
    }
    fn interrupted_trial_with_id(&self, attempt_id: Option<&str>) {
        let mut payload = json!({"original_sha256": digest(b"old release")});
        if let Some(id) = attempt_id {
            payload["attempt_id"] = json!(id);
        }
        fs::write(self.dir.join(JOURNAL), payload.to_string()).unwrap();
        fs::write(self.dir.join(BACKUP), b"old release").unwrap();
        fs::write(self.dir.join(TARGET), b"new release").unwrap();
    }
    fn untouched(&self) {
        assert_eq!(fs::read(self.dir.join(TARGET)).unwrap(), b"old release");
        assert!(!self.dir.join(BACKUP).exists());
        assert!(!self.dir.join(JOURNAL).exists());
    }
    fn reject(&self) {
        assert!(
            self.run(|_, _| panic!("unverified binary reached health check"))
                .is_err()
        );
        self.untouched()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        #[cfg(windows)]
        for name in [TARGET, BACKUP] {
            let p = self.dir.join(name);
            if let Ok(meta) = fs::symlink_metadata(&p)
                && meta.is_file()
            {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[allow(
                        clippy::permissions_set_readonly_false,
                        reason = "clears read-only on throwaway fixtures"
                    )]
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(&p, perms);
                }
            }
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn signed_bundle_backs_up_before_swap_commits_and_refuses_replay() {
    let f = Fixture::new();
    let result = f
        .run(|path, version| {
            assert!(f.dir.join(JOURNAL).is_file());
            assert_eq!(fs::read(f.dir.join(BACKUP))?, b"old release");
            assert_eq!(fs::read(path)?, b"new release");
            assert_eq!(version, "1.2.4");
            assert_eq!(
                recover(&f.dir).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(fs::read(result.backup).unwrap(), b"old release");
    assert!(!f.dir.join(JOURNAL).exists());
    assert!(f.run(|_, _| Ok(())).is_err());
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"new release");
}
#[test]
fn rejects_wrong_trust_anchor_including_valid_license_signature() {
    let f = Fixture::new();
    let license = SigningKey::from_bytes(&[19; 32]).verifying_key().to_bytes();
    assert!(
        apply_key(
            &f.dir,
            &f.bundle,
            license,
            |_| PLENTY,
            |_, _| Ok(TrialReport::Prepared)
        )
        .is_err()
    );
    assert!(apply(&f.dir, &f.bundle, |_, _| Ok(())).is_err());
    f.untouched()
}
#[test]
fn rejects_changed_manifest_or_payload_and_noncanonical_signature() {
    let f = Fixture::new();
    let p = f.bundle.join("manifest.json");
    let original: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    let mut altered = original.clone();
    altered["version"] = json!("9.0.0");
    fs::write(&p, altered.to_string()).unwrap();
    f.reject();
    for corrupt_r in [false, true] {
        let mut altered = original.clone();
        let mut sig = hex::decode(original["signature"].as_str().unwrap()).unwrap();
        if corrupt_r {
            sig[..32].fill(0xff)
        } else {
            sig[32..].fill(0xff)
        }
        altered["signature"] = json!(hex::encode(sig));
        fs::write(&p, altered.to_string()).unwrap();
        f.reject()
    }
    fs::write(p, original.to_string()).unwrap();
    fs::write(f.bundle.join("payload"), b"bad release").unwrap();
    f.reject()
}
#[test]
fn rejects_duplicate_fields_and_unknown_manifest_paths() {
    let f = Fixture::new();
    let p = f.bundle.join("manifest.json");
    let text = fs::read_to_string(&p)
        .unwrap()
        .replacen('{', "{\"schema\":1,", 1);
    fs::write(p, text).unwrap();
    f.reject();
    let mut fields = f.fields();
    fields["path"] = json!("../other");
    f.sign(fields);
    f.reject();
}
#[test]
fn rejects_wrong_platform_product_size_base_and_downgrade_even_when_signed() {
    let f = Fixture::new();
    for (name, value) in [
        ("target", json!("unrelated")),
        ("product", json!("license")),
        ("size", json!(0)),
        ("from_sha256", json!(digest(b"other"))),
        ("version", json!("1.2.2")),
        ("schema", json!(2)),
    ] {
        let mut m = f.fields();
        m[name] = value;
        f.sign(m);
        f.reject()
    }
}
#[test]
fn failed_health_and_post_swap_integrity_restore_original_atomically() {
    for damage in [false, true] {
        let f = Fixture::new();
        assert!(
            f.run(|p, _| {
                if damage {
                    fs::write(p, b"bad")
                } else {
                    Err(io::Error::other("health failed"))
                }
            })
            .is_err()
        );
        assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
        assert_eq!(fs::read(f.dir.join(BACKUP)).unwrap(), b"old release");
        assert!(!f.dir.join(JOURNAL).exists());
    }
}
#[cfg(windows)]
#[test]
fn busy_installed_executable_keeps_original_and_settles_transaction() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let f = Fixture::new();
    let _in_use = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(f.dir.join(TARGET))
        .unwrap();
    assert!(
        f.run(|_, _| panic!("busy target should not be replaced"))
            .is_err()
    );
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
    assert!(!f.dir.join(JOURNAL).exists());
}

#[test]
fn interrupted_swap_recovery_is_idempotent_and_rejects_damaged_backup() {
    let f = Fixture::new();
    let pending = f.dir.join(JOURNAL);
    fs::write(
        &pending,
        json!({"original_sha256":digest(b"old release")}).to_string(),
    )
    .unwrap();
    fs::write(f.dir.join(TARGET), b"new release").unwrap();
    fs::write(f.dir.join(BACKUP), b"bad").unwrap();
    assert!(recover(&f.dir).is_err());
    assert!(pending.exists());
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"new release");
    fs::write(f.dir.join(BACKUP), b"old release").unwrap();
    assert!(recover(&f.dir).unwrap());
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
    assert!(!recover(&f.dir).unwrap());
}

#[test]
fn apply_and_recover_reject_redirected_install_and_bundle_dirs() {
    use crate::storage::tests::RedirectGuard;

    let f = Fixture::new();
    let link_root = crate::storage::tests::temp_root("fw-update-reparse");
    let dir_link = RedirectGuard::new(link_root.join("install-link"), &f.dir);
    let bundle_link = RedirectGuard::new(link_root.join("bundle-link"), &f.bundle);

    assert!(
        apply_key(
            &dir_link.0,
            &f.bundle,
            f.key.verifying_key().to_bytes(),
            |_| PLENTY,
            |_, _| panic!("redirected install dir reached health check"),
        )
        .is_err()
    );
    assert!(
        apply_key(
            &f.dir,
            &bundle_link.0,
            f.key.verifying_key().to_bytes(),
            |_| PLENTY,
            |_, _| panic!("redirected bundle dir reached health check"),
        )
        .is_err()
    );
    assert!(recover(&dir_link.0).is_err());
    assert!(recover(&dir_link.0.join("nested")).is_err());
    f.untouched();

    drop(dir_link);
    drop(bundle_link);
    let _ = fs::remove_dir_all(&link_root);
}

#[test]
fn recover_fails_closed_when_pending_journal_is_redirect_or_dir() {
    use crate::storage::tests::RedirectGuard;

    let f = Fixture::new();
    let pending = f.dir.join(JOURNAL);

    // Non-regular directory at pending marker fails closed.
    fs::create_dir(&pending).unwrap();
    assert!(recover(&f.dir).is_err());
    fs::remove_dir(&pending).unwrap();

    // Live and dangling redirect at pending marker fail closed instead of Ok(false).
    let target = f.dir.join("redirect-target");
    fs::create_dir(&target).unwrap();
    let _guard = RedirectGuard::new(pending.clone(), &target);
    assert!(recover(&f.dir).is_err());
    fs::remove_dir(&target).unwrap();
    assert!(recover(&f.dir).is_err());
}

#[test]
fn recover_preserves_backup_permissions_from_opened_handle() {
    let f = Fixture::new();
    let pending = f.dir.join(JOURNAL);
    let backup = f.dir.join(BACKUP);
    let target = f.dir.join(TARGET);

    fs::write(
        &pending,
        json!({"original_sha256": digest(b"old release")}).to_string(),
    )
    .unwrap();
    fs::write(&target, b"new release").unwrap();
    fs::write(&backup, b"old release").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&backup, fs::Permissions::from_mode(0o750)).unwrap();
    }
    #[cfg(windows)]
    {
        let mut perms = fs::metadata(&backup).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&backup, perms).unwrap();
    }

    assert!(recover(&f.dir).unwrap());
    assert_eq!(fs::read(&target).unwrap(), b"old release");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o750
        );
    }
    #[cfg(windows)]
    {
        assert!(fs::metadata(&target).unwrap().permissions().readonly());
        // Clear readonly bits so Fixture::drop can clean up cleanly on Windows.
        for p in [&target, &backup] {
            let mut perms = fs::metadata(p).unwrap().permissions();
            #[allow(
                clippy::permissions_set_readonly_false,
                reason = "clears read-only on throwaway fixtures"
            )]
            perms.set_readonly(false);
            fs::set_permissions(p, perms).unwrap();
        }
    }
}

// ---- Transaction guarantees: disk preflight, snapshot preservation, trial gate, cap ----

fn fail_trial() -> impl FnOnce(&Path, &str) -> io::Result<TrialReport> {
    |_, _| Ok(TrialReport::Failed)
}
fn no_trial() -> impl FnOnce(&Path, &str) -> io::Result<TrialReport> {
    |_, _| panic!("refused update reached the trial")
}
fn set_old_mtime(p: &Path) -> SystemTime {
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(p)
        .unwrap()
        .set_modified(when)
        .unwrap();
    fs::metadata(p).unwrap().modified().unwrap()
}

#[test]
fn disk_check_is_pure_and_fails_closed() {
    assert!(check_disk_space(Some(150), 100, 50).is_ok());
    assert_eq!(
        check_disk_space(Some(149), 100, 50).unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    let unknown = check_disk_space(None, 0, 0).unwrap_err();
    assert!(unknown.to_string().contains("unknown"));
    assert!(check_disk_space(Some(u64::MAX), u64::MAX, 1).is_err());
}

#[test]
fn platform_free_space_reader_reports_temp_volume() {
    assert!(free_bytes(&std::env::temp_dir()).is_some_and(|b| b > 0));
}

#[test]
fn apply_refuses_before_snapshot_when_space_is_unknown_or_short() {
    let f = Fixture::new();
    for free in [
        None,
        Some(0),
        Some(BASE_LEN + PAYLOAD_LEN + DISK_RESERVE_BYTES - 1),
    ] {
        assert!(f.run_trial(free, no_trial()).is_err());
        f.untouched();
        assert_eq!(f.rollbacks(), 0, "a refusal is not a rollback");
    }
    f.run_trial(Some(BASE_LEN + PAYLOAD_LEN + DISK_RESERVE_BYTES), |_, _| {
        Ok(TrialReport::Prepared)
    })
    .unwrap();
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"new release");
}

#[test]
fn preserved_snapshot_is_not_counted_against_disk_space() {
    let f = Fixture::new();
    fs::write(f.dir.join(BACKUP), b"old release").unwrap();
    f.run_trial(Some(PAYLOAD_LEN + DISK_RESERVE_BYTES), |_, _| {
        Ok(TrialReport::Prepared)
    })
    .unwrap();
}

#[test]
fn snapshot_plan_preserves_matching_and_refuses_pending() {
    let base = digest(b"old release");
    let other = digest(b"older release");
    assert_eq!(
        plan_snapshot(Some(&base), &base, false).unwrap(),
        SnapshotPlan::Preserve
    );
    assert_eq!(
        plan_snapshot(Some(&other), &base, false).unwrap(),
        SnapshotPlan::Write
    );
    assert_eq!(
        plan_snapshot(None, &base, false).unwrap(),
        SnapshotPlan::Write
    );
    for existing in [Some(base.as_str()), Some(other.as_str()), None] {
        assert!(plan_snapshot(existing, &base, true).is_err());
    }
}

#[test]
fn retry_after_interrupted_trial_preserves_existing_snapshot() {
    let f = Fixture::new();
    f.interrupted_trial();
    let backup = f.dir.join(BACKUP);
    let stamp = set_old_mtime(&backup);
    let applied = f
        .run_trial(PLENTY, |path, _| {
            // Recovery restored the base and the snapshot was reused, not rewritten.
            assert_eq!(fs::read(path)?, b"new release");
            assert_eq!(fs::metadata(f.dir.join(BACKUP))?.modified()?, stamp);
            assert_eq!(state(&f.dir)?.consecutive_rollbacks, 1);
            Ok(TrialReport::Prepared)
        })
        .unwrap();
    assert_eq!(fs::read(&applied.backup).unwrap(), b"old release");
    assert_eq!(fs::metadata(&backup).unwrap().modified().unwrap(), stamp);
    assert_eq!(f.rollbacks(), 0, "clean commit clears the streak");
}

#[test]
fn damaged_snapshot_of_unsettled_update_is_never_clobbered() {
    let f = Fixture::new();
    f.interrupted_trial();
    fs::write(f.dir.join(BACKUP), b"bad").unwrap();
    assert!(f.run_trial(PLENTY, no_trial()).is_err());
    assert_eq!(fs::read(f.dir.join(BACKUP)).unwrap(), b"bad");
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"new release");
    assert!(f.dir.join(JOURNAL).exists());
    assert_eq!(f.rollbacks(), 0);
}

#[test]
fn trial_must_report_prepared_or_rolls_back_and_counts() {
    let f = Fixture::new();
    let timed_out = f
        .run_trial(PLENTY, |_, _| Ok(TrialReport::TimedOut))
        .unwrap_err();
    assert_eq!(timed_out.kind(), io::ErrorKind::TimedOut);
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
    assert_eq!(f.rollbacks(), 1);

    assert!(f.run_trial(PLENTY, fail_trial()).is_err());
    assert_eq!(f.rollbacks(), 2);
    assert!(
        f.run_trial(PLENTY, |_, _| Err(io::Error::other("crashed")))
            .is_err()
    );
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
    assert_eq!(fs::read(f.dir.join(BACKUP)).unwrap(), b"old release");
    assert!(!f.dir.join(JOURNAL).exists());
    assert_eq!(f.rollbacks(), 3);
}

#[test]
fn prepared_trial_commits_and_resets_streak() {
    let f = Fixture::new();
    assert!(f.run_trial(PLENTY, fail_trial()).is_err());
    assert_eq!(f.rollbacks(), 1);
    let applied = f
        .run_trial(PLENTY, |path, version| {
            assert!(f.dir.join(JOURNAL).is_file(), "prepared precedes commit");
            assert_eq!(fs::read(path)?, b"new release");
            assert_eq!(version, "1.2.4");
            Ok(TrialReport::Prepared)
        })
        .unwrap();
    assert_eq!(applied.version, "1.2.4");
    assert!(!f.dir.join(JOURNAL).exists());
    assert_eq!(f.rollbacks(), 0);
}

#[test]
fn rollback_cap_blocks_automatic_retries_until_reset() {
    let f = Fixture::new();
    for _ in 0..MAX_CONSECUTIVE_ROLLBACKS {
        assert!(f.run_trial(PLENTY, fail_trial()).is_err());
    }
    assert_eq!(f.rollbacks(), MAX_CONSECUTIVE_ROLLBACKS);
    let refused = f.run_trial(PLENTY, no_trial()).unwrap_err();
    assert!(refused.to_string().contains("consecutive rollbacks"));
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
    assert_eq!(
        f.rollbacks(),
        MAX_CONSECUTIVE_ROLLBACKS,
        "refusal not counted"
    );

    reset_rollbacks(&f.dir).unwrap();
    assert_eq!(f.rollbacks(), 0);
    f.run(|_, _| Ok(())).unwrap();
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"new release");
}

#[test]
fn crash_recoveries_count_toward_cap() {
    let f = Fixture::new();
    for n in 1..=MAX_CONSECUTIVE_ROLLBACKS {
        f.interrupted_trial();
        assert!(recover(&f.dir).unwrap());
        assert_eq!(f.rollbacks(), n);
    }
    assert!(check_retry_cap(&state(&f.dir).unwrap()).is_err());
    assert!(f.run_trial(PLENTY, no_trial()).is_err());
    // An interrupted trial at the cap is still rolled back before the refusal.
    f.interrupted_trial();
    assert!(f.run_trial(PLENTY, no_trial()).is_err());
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
    assert!(!f.dir.join(JOURNAL).exists());
    assert_eq!(f.rollbacks(), MAX_CONSECUTIVE_ROLLBACKS + 1);
}

#[test]
fn unreadable_state_fails_closed_until_reset() {
    let f = Fixture::new();
    fs::write(f.dir.join(STATE), b"{not json").unwrap();
    assert!(f.run_trial(PLENTY, no_trial()).is_err());
    f.untouched();
    // Recovery still rolls back, recording an exhausted streak rather than failing.
    f.interrupted_trial();
    assert!(recover(&f.dir).unwrap());
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
    assert!(f.rollbacks() > MAX_CONSECUTIVE_ROLLBACKS);
    reset_rollbacks(&f.dir).unwrap();
    f.run(|_, _| Ok(())).unwrap();
}

#[test]
fn check_retry_cap_boundary() {
    let below = TxnState {
        consecutive_rollbacks: MAX_CONSECUTIVE_ROLLBACKS - 1,
        last_counted_rollback_id: Some("att-2".to_owned()),
    };
    let at = TxnState {
        consecutive_rollbacks: MAX_CONSECUTIVE_ROLLBACKS,
        last_counted_rollback_id: Some("att-3".to_owned()),
    };
    assert!(check_retry_cap(&TxnState::default()).is_ok());
    assert!(check_retry_cap(&below).is_ok());
    assert!(check_retry_cap(&at).is_err());
}

#[test]
fn replayed_crash_after_streak_write_before_journal_removal_counts_once() {
    let f = Fixture::new();
    let attempt_id = "attempt-replay-1";
    f.interrupted_trial_with_id(Some(attempt_id));
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];

    // Replay 3 simulated interruptions right after record_rollback and before settle.
    for replay in 0..3 {
        if replay == 2 {
            // Even if target somehow still held the trial binary on a replay, it is restored.
            fs::write(f.dir.join(TARGET), b"new release").unwrap();
        }
        let err = recover_locked_with_settle(&f.dir, MAX, &mut buf, |_| {
            Err(io::Error::other("simulated crash before journal removal"))
        })
        .unwrap_err();
        assert!(err.to_string().contains("simulated crash"));
        assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
        assert!(f.dir.join(JOURNAL).exists());
        let st = state(&f.dir).unwrap();
        assert_eq!(st.consecutive_rollbacks, 1);
        assert_eq!(st.last_counted_rollback_id.as_deref(), Some(attempt_id));
    }

    // Final recovery completes settlement without incrementing the streak again.
    assert!(recover(&f.dir).unwrap());
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
    assert_eq!(fs::read(f.dir.join(BACKUP)).unwrap(), b"old release");
    assert!(!f.dir.join(JOURNAL).exists());
    let st = state(&f.dir).unwrap();
    assert_eq!(st.consecutive_rollbacks, 1);
    assert_eq!(st.last_counted_rollback_id.as_deref(), Some(attempt_id));
    assert!(!recover(&f.dir).unwrap());

    // Also verify apply()'s pre-update recovery does not double-count an already-recorded attempt.
    f.interrupted_trial_with_id(Some(attempt_id));
    let applied = f
        .run_trial(PLENTY, |path, _| {
            assert_eq!(fs::read(path)?, b"new release");
            assert_eq!(state(&f.dir)?.consecutive_rollbacks, 1);
            Ok(TrialReport::Prepared)
        })
        .unwrap();
    assert_eq!(applied.version, "1.2.4");
    assert_eq!(state(&f.dir).unwrap(), TxnState::default());
}

#[test]
fn three_distinct_failed_attempts_increment_streak_to_three_and_hit_cap() {
    let f = Fixture::new();
    let mut seen_ids = Vec::new();
    for expected in 1..=MAX_CONSECUTIVE_ROLLBACKS {
        let mut captured_id = None;
        assert!(
            f.run_trial(PLENTY, |_, _| {
                let pending: Value =
                    serde_json::from_slice(&fs::read(f.dir.join(JOURNAL)).unwrap()).unwrap();
                let id = pending["attempt_id"].as_str().unwrap().to_owned();
                assert!(!id.is_empty());
                captured_id = Some(id);
                Ok(TrialReport::Failed)
            })
            .is_err()
        );
        let id = captured_id.unwrap();
        assert!(!seen_ids.contains(&id), "attempt_id must be distinct");
        let st = state(&f.dir).unwrap();
        assert_eq!(st.consecutive_rollbacks, expected);
        assert_eq!(st.last_counted_rollback_id.as_deref(), Some(id.as_str()));
        seen_ids.push(id);
        assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
        assert!(!f.dir.join(JOURNAL).exists());
    }
    assert_eq!(seen_ids.len(), MAX_CONSECUTIVE_ROLLBACKS as usize);
    assert!(f.run_trial(PLENTY, no_trial()).is_err());
    assert_eq!(f.rollbacks(), MAX_CONSECUTIVE_ROLLBACKS);
}

#[test]
fn legacy_pending_journal_and_legacy_state_recover_cleanly() {
    let f = Fixture::new();
    // Legacy state file without `last_counted_rollback_id` and legacy pending without `attempt_id`.
    fs::write(f.dir.join(STATE), json!({"consecutive_rollbacks": 1}).to_string()).unwrap();
    f.interrupted_trial_with_id(None);

    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    // Even if interrupted before journal removal, legacy deterministic ID prevents double-counting.
    let err = recover_locked_with_settle(&f.dir, MAX, &mut buf, |_| {
        Err(io::Error::other("interrupted legacy settle"))
    })
    .unwrap_err();
    assert!(err.to_string().contains("interrupted legacy settle"));
    assert_eq!(f.rollbacks(), 2);

    assert!(recover(&f.dir).unwrap());
    assert_eq!(fs::read(f.dir.join(TARGET)).unwrap(), b"old release");
    assert!(!f.dir.join(JOURNAL).exists());
    let st = state(&f.dir).unwrap();
    assert_eq!(st.consecutive_rollbacks, 2);
    assert_eq!(
        st.last_counted_rollback_id.as_deref(),
        Some(format!("legacy:{}", digest(b"old release")).as_str())
    );

    // Blank attempt_id also normalizes to the legacy ID without crashing.
    f.interrupted_trial_with_id(Some("   "));
    assert!(recover(&f.dir).unwrap());
    assert_eq!(f.rollbacks(), 2);

    // Clean commit works below the cap and clears both fields.
    f.run_trial(PLENTY, |_, _| Ok(TrialReport::Prepared)).unwrap();
    assert_eq!(state(&f.dir).unwrap(), TxnState::default());
}

#[test]
fn retry_cap_and_clean_commit_reset_boundaries_with_attempt_ids() {
    let f = Fixture::new();
    for expected in 1..MAX_CONSECUTIVE_ROLLBACKS {
        assert!(f.run_trial(PLENTY, fail_trial()).is_err());
        assert_eq!(f.rollbacks(), expected);
    }
    assert!(check_retry_cap(&state(&f.dir).unwrap()).is_ok());

    // A clean commit at MAX_CONSECUTIVE_ROLLBACKS - 1 resets both streak and last_counted_rollback_id.
    f.run_trial(PLENTY, |_, _| Ok(TrialReport::Prepared)).unwrap();
    assert_eq!(state(&f.dir).unwrap(), TxnState::default());

    // Subsequent failures start counting cleanly from 1 up to MAX_CONSECUTIVE_ROLLBACKS.
    let f2 = Fixture::new();
    for expected in 1..=MAX_CONSECUTIVE_ROLLBACKS {
        assert!(f2.run_trial(PLENTY, fail_trial()).is_err());
        assert_eq!(f2.rollbacks(), expected);
    }
    let at_cap = state(&f2.dir).unwrap();
    assert!(check_retry_cap(&at_cap).is_err());
    assert!(at_cap.last_counted_rollback_id.is_some());
    assert!(f2.run_trial(PLENTY, no_trial()).is_err());
    assert_eq!(state(&f2.dir).unwrap(), at_cap);

    // Operator reset clears both streak and last_counted_rollback_id.
    reset_rollbacks(&f2.dir).unwrap();
    assert_eq!(state(&f2.dir).unwrap(), TxnState::default());
    assert!(f2.run_trial(PLENTY, fail_trial()).is_err());
    assert_eq!(f2.rollbacks(), 1);
}

// ---- Bounded-chunk streaming apply, rollback, corrupt backup, and size cap tests ----

struct PatternReader {
    remaining: u64,
    offset: u64,
    seed: u8,
    bytes_read: u64,
    read_calls: usize,
    max_read_len: usize,
    interrupt_every: Option<usize>,
}

impl PatternReader {
    fn new(len: u64, seed: u8) -> Self {
        Self {
            remaining: len,
            offset: 0,
            seed,
            bytes_read: 0,
            read_calls: 0,
            max_read_len: 0,
            interrupt_every: None,
        }
    }
}

impl Read for PatternReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_calls += 1;
        self.max_read_len = self.max_read_len.max(buf.len());
        if let Some(every) = self.interrupt_every
            && self.read_calls.is_multiple_of(every)
            && self.remaining > 0
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "simulated EINTR",
            ));
        }
        if self.remaining == 0 {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.remaining) as usize;
        for (i, slot) in buf[..n].iter_mut().enumerate() {
            let pos = self.offset + i as u64;
            *slot = self
                .seed
                .wrapping_add((pos.wrapping_mul(31) ^ (pos >> 8)) as u8);
        }
        self.offset += n as u64;
        self.remaining -= n as u64;
        self.bytes_read += n as u64;
        Ok(n)
    }
}

struct CountingSink {
    hasher: Sha256,
    bytes_written: u64,
    max_write_len: usize,
}

impl CountingSink {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
            bytes_written: 0,
            max_write_len: 0,
        }
    }
    fn finish_hex(self) -> String {
        hex::encode(self.hasher.finalize())
    }
}

impl Write for CountingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.max_write_len = self.max_write_len.max(buf.len());
        self.hasher.update(buf);
        self.bytes_written += buf.len() as u64;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_pattern_file(path: &Path, len: u64, seed: u8) -> FileDigest {
    let mut reader = PatternReader::new(len, seed);
    let mut file = fs::File::create(path).unwrap();
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    stream_hash_and_copy(&mut reader, Some(&mut file), usize::MAX, &mut buf).unwrap()
}

fn has_temp_files(dir: &Path) -> bool {
    fs::read_dir(dir).unwrap().any(|entry| {
        let name = entry.unwrap().file_name();
        let name = name.to_string_lossy();
        name.starts_with(".fw-") && name.ends_with(".tmp")
    })
}

#[test]
fn streaming_reader_hashes_and_copies_48_mib_in_bounded_chunks_and_enforces_max_cap() {
    const {
        assert!(STREAM_CHUNK_BYTES <= 256 * 1024);
        assert!(STREAM_CHUNK_BYTES <= 1024 * 1024);
    }

    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];

    // 48 MiB virtual payload streamed in bounded chunks without allocating the whole payload.
    let forty_eight_mib = 48u64 << 20;
    let mut reader = PatternReader::new(forty_eight_mib, 0x42);
    let mut sink = CountingSink::new();
    let streamed = stream_hash_and_copy(&mut reader, Some(&mut sink), MAX, &mut buf).unwrap();
    assert_eq!(streamed.len, forty_eight_mib);
    assert_eq!(sink.bytes_written, forty_eight_mib);
    assert!(reader.max_read_len <= STREAM_CHUNK_BYTES);
    assert!(sink.max_write_len <= STREAM_CHUNK_BYTES);
    assert_eq!(streamed.sha256, sink.finish_hex());
    assert!(reader.read_calls as u64 >= forty_eight_mib / STREAM_CHUNK_BYTES as u64);

    // Interrupted reads are retried transparently without corrupting the digest.
    let mut plain = PatternReader::new(3 * STREAM_CHUNK_BYTES as u64 + 19, 0x7a);
    let expected = hash_reader(&mut plain, MAX, &mut buf).unwrap();
    let mut flaky = PatternReader::new(3 * STREAM_CHUNK_BYTES as u64 + 19, 0x7a);
    flaky.interrupt_every = Some(2);
    let actual = hash_reader(&mut flaky, MAX, &mut buf).unwrap();
    assert_eq!(actual, expected);

    // Exact MAX (64 MiB) passes; MAX + 1 stops immediately without reading the rest of the stream.
    let mut exact = PatternReader::new(MAX as u64, 0x11);
    let exact_digest = hash_reader(&mut exact, MAX, &mut buf).unwrap();
    assert_eq!(exact_digest.len, MAX as u64);
    assert_eq!(exact.bytes_read, MAX as u64);

    let mut oversized_hash = PatternReader::new(MAX as u64 + (10 << 20), 0x11);
    let err = hash_reader(&mut oversized_hash, MAX, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("size limit"));
    assert_eq!(oversized_hash.bytes_read, MAX as u64 + 1);
    assert!(oversized_hash.max_read_len <= STREAM_CHUNK_BYTES);

    let mut oversized_copy = PatternReader::new(MAX as u64 + (10 << 20), 0x11);
    let mut copy_sink = CountingSink::new();
    let err =
        stream_hash_and_copy(&mut oversized_copy, Some(&mut copy_sink), MAX, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(oversized_copy.bytes_read, MAX as u64 + 1);
    assert!(copy_sink.bytes_written <= MAX as u64);
}

#[test]
fn streaming_apply_and_rollback_multi_chunk_binaries_preserve_bytes_and_snapshot() {
    let f = Fixture::new();
    let old_len = 17 * STREAM_CHUNK_BYTES as u64 + 13; // > 1 MiB, non-aligned tail
    let new_len = 19 * STREAM_CHUNK_BYTES as u64 + 23; // > 1.2 MiB, non-aligned tail
    let old_digest = write_pattern_file(&f.dir.join(TARGET), old_len, 0x33);
    let new_digest = write_pattern_file(&f.bundle.join("payload"), new_len, 0x99);
    f.sign(json!({
        "schema": 1,
        "size": new_digest.len,
        "product": "fleet-watch",
        "target": platform(),
        "from_version": "1.2.3",
        "version": "1.2.4",
        "sha256": new_digest.sha256,
        "from_sha256": old_digest.sha256,
    }));

    // Disk preflight uses exact streamed sizes before staging anything.
    assert!(
        f.run_trial(Some(old_len + new_len + DISK_RESERVE_BYTES - 1), no_trial())
            .is_err()
    );
    assert!(!f.dir.join(BACKUP).exists());
    assert!(!f.dir.join(JOURNAL).exists());
    assert!(!has_temp_files(&f.dir));

    // Trial failure rolls back the full multi-chunk binary cleanly.
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    assert!(f.run_trial(PLENTY, fail_trial()).is_err());
    assert_eq!(
        hash_file(&f.dir.join(TARGET), MAX, &mut buf).unwrap(),
        old_digest
    );
    assert_eq!(
        hash_file(&f.dir.join(BACKUP), MAX, &mut buf).unwrap(),
        old_digest
    );
    assert!(!f.dir.join(JOURNAL).exists());
    assert!(!has_temp_files(&f.dir));
    assert_eq!(f.rollbacks(), 1);

    // Retry preserves the multi-chunk snapshot (0 snapshot bytes needed) and commits the new binary.
    let backup_path = f.dir.join(BACKUP);
    let stamp = set_old_mtime(&backup_path);
    let applied = f
        .run_trial(Some(new_len + DISK_RESERVE_BYTES), |path, version| {
            assert_eq!(version, "1.2.4");
            let mut check_buf = vec![0u8; STREAM_CHUNK_BYTES];
            assert_eq!(hash_file(path, MAX, &mut check_buf)?, new_digest);
            Ok(TrialReport::Prepared)
        })
        .unwrap();
    assert_eq!(applied.version, "1.2.4");
    assert_eq!(
        hash_file(&f.dir.join(TARGET), MAX, &mut buf).unwrap(),
        new_digest
    );
    assert_eq!(hash_file(&backup_path, MAX, &mut buf).unwrap(), old_digest);
    assert_eq!(
        fs::metadata(&backup_path).unwrap().modified().unwrap(),
        stamp
    );
    assert!(!f.dir.join(JOURNAL).exists());
    assert!(!has_temp_files(&f.dir));
    assert_eq!(f.rollbacks(), 0);
}

#[test]
fn streaming_corrupt_backup_detected_at_tail_chunk_and_retains_journal() {
    let f = Fixture::new();
    let old_len = 5 * STREAM_CHUNK_BYTES as u64 + 37;
    let new_len = 6 * STREAM_CHUNK_BYTES as u64 + 41;
    let old_digest = write_pattern_file(&f.dir.join(BACKUP), old_len, 0x51);
    let new_digest = write_pattern_file(&f.dir.join(TARGET), new_len, 0x82);
    let pending = f.dir.join(JOURNAL);
    fs::write(
        &pending,
        json!({"original_sha256": old_digest.sha256}).to_string(),
    )
    .unwrap();

    // Flip a single byte in the final chunk of the backup.
    let tail_offset = old_len - 5;
    let original_byte = {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(f.dir.join(BACKUP))
            .unwrap();
        file.seek(SeekFrom::Start(tail_offset)).unwrap();
        let mut b = [0u8; 1];
        file.read_exact(&mut b).unwrap();
        file.seek(SeekFrom::Start(tail_offset)).unwrap();
        file.write_all(&[b[0] ^ 0xff]).unwrap();
        b[0]
    };

    let err = recover(&f.dir).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(
        err.to_string()
            .contains("rollback backup failed verification")
    );
    assert!(pending.exists());
    assert_eq!(f.rollbacks(), 0);
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    assert_eq!(
        hash_file(&f.dir.join(TARGET), MAX, &mut buf).unwrap(),
        new_digest
    );
    assert!(!has_temp_files(&f.dir));

    // Repair that single tail byte and confirm streaming recovery restores target bit-for-bit.
    {
        let mut file = OpenOptions::new()
            .write(true)
            .open(f.dir.join(BACKUP))
            .unwrap();
        file.seek(SeekFrom::Start(tail_offset)).unwrap();
        file.write_all(&[original_byte]).unwrap();
    }
    assert!(recover(&f.dir).unwrap());
    assert_eq!(
        hash_file(&f.dir.join(TARGET), MAX, &mut buf).unwrap(),
        old_digest
    );
    assert!(!pending.exists());
    assert!(!has_temp_files(&f.dir));
    assert_eq!(f.rollbacks(), 1);
}

#[test]
fn streaming_rejects_oversized_payload_target_and_backup_without_staging() {
    let limit = 3 * STREAM_CHUNK_BYTES;
    let oversized = limit as u64 + 1;
    let within_limit = 2 * STREAM_CHUNK_BYTES as u64 + 7;

    // 1. Oversized payload (even with a matching signed manifest) is rejected before staging.
    {
        let f = Fixture::new();
        let old_digest = write_pattern_file(&f.dir.join(TARGET), within_limit, 0x10);
        let big_payload = write_pattern_file(&f.bundle.join("payload"), oversized, 0x20);
        f.sign(json!({
            "schema": 1,
            "size": big_payload.len,
            "product": "fleet-watch",
            "target": platform(),
            "from_version": "1.2.3",
            "version": "1.2.4",
            "sha256": big_payload.sha256,
            "from_sha256": old_digest.sha256,
        }));
        let err = apply_key_with_limit(
            &f.dir,
            &f.bundle,
            f.key.verifying_key().to_bytes(),
            limit,
            |_| PLENTY,
            no_trial(),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("size limit"));
        assert!(!f.dir.join(BACKUP).exists());
        assert!(!f.dir.join(JOURNAL).exists());
        assert!(!has_temp_files(&f.dir));
    }

    // 2. Oversized installed target is rejected before snapshot or staging.
    {
        let f = Fixture::new();
        let big_target = write_pattern_file(&f.dir.join(TARGET), oversized, 0x30);
        let ok_payload = write_pattern_file(&f.bundle.join("payload"), within_limit, 0x40);
        f.sign(json!({
            "schema": 1,
            "size": ok_payload.len,
            "product": "fleet-watch",
            "target": platform(),
            "from_version": "1.2.3",
            "version": "1.2.4",
            "sha256": ok_payload.sha256,
            "from_sha256": big_target.sha256,
        }));
        let err = apply_key_with_limit(
            &f.dir,
            &f.bundle,
            f.key.verifying_key().to_bytes(),
            limit,
            |_| PLENTY,
            no_trial(),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("size limit"));
        assert!(!f.dir.join(BACKUP).exists());
        assert!(!f.dir.join(JOURNAL).exists());
        assert!(!has_temp_files(&f.dir));
    }

    // 3. Oversized pre-existing backup is rejected during apply.
    {
        let f = Fixture::new();
        let old_digest = write_pattern_file(&f.dir.join(TARGET), within_limit, 0x50);
        let ok_payload = write_pattern_file(&f.bundle.join("payload"), within_limit, 0x60);
        let _big_backup = write_pattern_file(&f.dir.join(BACKUP), oversized, 0x70);
        f.sign(json!({
            "schema": 1,
            "size": ok_payload.len,
            "product": "fleet-watch",
            "target": platform(),
            "from_version": "1.2.3",
            "version": "1.2.4",
            "sha256": ok_payload.sha256,
            "from_sha256": old_digest.sha256,
        }));
        let err = apply_key_with_limit(
            &f.dir,
            &f.bundle,
            f.key.verifying_key().to_bytes(),
            limit,
            |_| PLENTY,
            no_trial(),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("size limit"));
        assert!(!f.dir.join(JOURNAL).exists());
        assert!(!has_temp_files(&f.dir));
    }

    // 4. Oversized backup during interrupted-trial rollback is rejected and retains journal.
    {
        let f = Fixture::new();
        let big_backup = write_pattern_file(&f.dir.join(BACKUP), oversized, 0x80);
        let new_target = write_pattern_file(&f.dir.join(TARGET), within_limit, 0x90);
        fs::write(
            f.dir.join(JOURNAL),
            json!({"original_sha256": big_backup.sha256}).to_string(),
        )
        .unwrap();
        let err = recover_with_limit(&f.dir, limit).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("size limit"));
        assert!(f.dir.join(JOURNAL).exists());
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        assert_eq!(
            hash_file(&f.dir.join(TARGET), MAX, &mut buf).unwrap(),
            new_target
        );
        assert!(!has_temp_files(&f.dir));
    }
}

#[test]
fn streaming_staged_digest_mismatch_aborts_without_clobbering_destination() {
    let f = Fixture::new();
    let dst = f.dir.join(TARGET);
    let src_path = f.bundle.join("payload");
    let expected = write_pattern_file(&src_path, 2 * STREAM_CHUNK_BYTES as u64 + 11, 0x2a);
    let (mut src_file, _) = regular(&src_path, OpenOptions::new().read(true)).unwrap();

    // Mutate source after verification to simulate concurrent tampering before staging.
    {
        let mut writer = OpenOptions::new().write(true).open(&src_path).unwrap();
        writer
            .seek(SeekFrom::Start(STREAM_CHUNK_BYTES as u64 + 3))
            .unwrap();
        writer.write_all(&[0xff]).unwrap();
    }

    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let err = atomic_copy_verified(
        &mut src_file,
        &dst,
        None,
        MAX,
        &expected,
        "update payload differs from signed manifest",
        &mut buf,
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("differs from signed manifest"));
    assert_eq!(fs::read(&dst).unwrap(), b"old release");
    assert!(!has_temp_files(&f.dir));
}
