/// Like [`apply`], with a trial callback that reports its outcome explicitly. Only
/// [`TrialReport::Prepared`] commits.
pub fn apply_trial(
    dir: &Path,
    bundle: &Path,
    trial: impl FnOnce(&Path, &str) -> io::Result<TrialReport>,
) -> io::Result<Applied> {
    verify_dir_no_reparse(dir)?;
    verify_dir_no_reparse(bundle)?;
    let mut key = [0; 32];
    hex::decode_to_slice(KEY.trim(), &mut key)
        .map_err(|_| invalid("invalid package updater key"))?;
    apply_key(dir, bundle, key, free_bytes, trial)
}
fn apply_key(
    dir: &Path,
    bundle: &Path,
    key: [u8; 32],
    free_space: impl FnOnce(&Path) -> Option<u64>,
    trial: impl FnOnce(&Path, &str) -> io::Result<TrialReport>,
) -> io::Result<Applied> {
    apply_key_with_limit(dir, bundle, key, MAX, free_space, trial)
}
fn apply_key_with_limit(
    dir: &Path,
    bundle: &Path,
    key: [u8; 32],
    max_bytes: usize,
    free_space: impl FnOnce(&Path) -> Option<u64>,
    trial: impl FnOnce(&Path, &str) -> io::Result<TrialReport>,
) -> io::Result<Applied> {
    verify_dir_no_reparse(dir)?;
    verify_dir_no_reparse(bundle)?;
    let _guard = update_lock(dir)?;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    recover_locked_with(dir, max_bytes, &mut buf)?;
    check_retry_cap(&load_state(dir)?)?;
    let m: Manifest = serde_json::from_slice(&read(&bundle.join("manifest.json"), 16 * 1024)?)?;
    verify_manifest(&m, key)?;
    let (mut payload_file, _) = regular(&bundle.join("payload"), OpenOptions::new().read(true))?;
    let payload = hash_reader(&mut payload_file, max_bytes, &mut buf)?;
    verify_payload(&m, &payload)?;
    if tuf_trust::has_metadata(bundle)? {
        verify_tuf(
            dir,
            bundle,
            fw_core::tuf::EMBEDDED_ROOT,
            chrono::Utc::now(),
            &m.version,
            &payload,
        )?;
    }
    let target = dir.join(TARGET);
    let (mut target_file, target_meta) = regular(&target, OpenOptions::new().read(true))?;
    let target_perms = target_meta.permissions();
    let before = hash_reader(&mut target_file, max_bytes, &mut buf)?;
    if before.sha256 != m.from_sha256 || m.sha256 == m.from_sha256 {
        return Err(invalid("bundle does not upgrade this exact executable"));
    }
    let backup = dir.join(BACKUP);
    let existing = if regular_exists_no_follow(&backup)? {
        Some(hash_file(&backup, max_bytes, &mut buf)?.sha256)
    } else {
        None
    };
    let plan = plan_snapshot(
        existing.as_deref(),
        &m.from_sha256,
        regular_exists_no_follow(&dir.join(JOURNAL))?,
    )?;
    // The swap stages a full payload copy beside the target; a new snapshot adds another.
    let snapshot_bytes = match plan {
        SnapshotPlan::Write => before.len,
        SnapshotPlan::Preserve => 0,
    };
    let required_bytes = snapshot_bytes
        .checked_add(payload.len)
        .ok_or_else(|| invalid("update space requirement overflows"))?;
    check_disk_space(free_space(dir), required_bytes, DISK_RESERVE_BYTES)?;
    if plan == SnapshotPlan::Write {
        atomic_copy_verified(
            &mut target_file,
            &backup,
            Some(target_perms.clone()),
            max_bytes,
            &before,
            "backup failed verification",
            &mut buf,
        )?;
    }
    drop(target_file);
    if hash_file(&backup, max_bytes, &mut buf)?.sha256 != m.from_sha256 {
        return Err(invalid("backup failed verification"));
    }
    let attempt_id = crate::storage::nonce()?;
    atomic(
        &dir.join(JOURNAL),
        &serde_json::to_vec(&Pending {
            original_sha256: before.sha256.clone(),
            attempt_id: Some(attempt_id.clone()),
        })?,
        None,
    )?;
    let swap = (|| {
        atomic_copy_verified(
            &mut payload_file,
            &target,
            Some(target_perms),
            max_bytes,
            &payload,
            "update payload differs from signed manifest",
            &mut buf,
        )?;
        drop(payload_file);
        if hash_file(&target, max_bytes, &mut buf)?.sha256 != m.sha256 {
            return Err(invalid("installed executable failed verification"));
        }
        match trial(&target, &m.version)? {
            TrialReport::Prepared => {}
            TrialReport::TimedOut => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "trial executable timed out before reporting prepared",
                ));
            }
            TrialReport::Failed => {
                return Err(io::Error::other(
                    "trial executable failed before reporting prepared",
                ));
            }
        }
        if hash_file(&target, max_bytes, &mut buf)?.sha256 != m.sha256 {
            return Err(invalid("executable changed during health check"));
        }
        settle(dir)
    })();
    if let Err(e) = swap {
        if !regular_exists_no_follow(&dir.join(JOURNAL))? {
            atomic(
                &dir.join(JOURNAL),
                &serde_json::to_vec(&Pending {
                    original_sha256: before.sha256,
                    attempt_id: Some(attempt_id),
                })?,
                None,
            )?;
        }
        recover_locked_with(dir, max_bytes, &mut buf).map_err(|restore| {
            io::Error::other(format!("update failed ({e}); rollback failed ({restore})"))
        })?;
        return Err(io::Error::new(
            e.kind(),
            format!("update failed; previous executable restored: {e}"),
        ));
    }
    // Committed (journal removed). A clean commit clears the rollback streak.
    if load_state(dir).map_or(true, |s| s != TxnState::default()) {
        store_state(dir, &TxnState::default()).map_err(|e| {
            io::Error::other(format!(
                "update committed but rollback counter reset failed: {e}"
            ))
        })?;
    }
    Ok(Applied {
        version: m.version,
        backup,
    })
}

#[cfg(test)]
mod tuf_tests {
    use super::*;
    use crate::{ports::tuf_trust::tests as repo, storage::tests::TempDir};

    const PAYLOAD: &[u8] = b"new release";

    fn check(dir: &Path, bundle: &Path, version: &str, payload: &[u8]) -> io::Result<()> {
        let payload = FileDigest {
            len: payload.len() as u64,
            sha256: digest(payload),
        };
        verify_tuf(dir, bundle, &repo::root(), repo::now(), version, &payload)
    }

    #[test]
    fn a_tuf_bundle_must_pin_this_platform_version_and_payload() {
        let root = TempDir::new("fw-update-tuf");
        let (dir, bundle) = (root.path(), root.path().join("bundle"));
        let name = format!("{}/1.2.4/{TARGET}", platform());
        repo::write_metadata(&bundle, 1, &[(name, PAYLOAD)]);
        check(dir, &bundle, "1.2.4", PAYLOAD).unwrap();
        assert!(
            check(dir, &bundle, "1.2.5", PAYLOAD).is_err(),
            "version not listed"
        );
        assert!(
            check(dir, &bundle, "1.2.4", b"evil").is_err(),
            "different payload"
        );
    }

    #[test]
    fn apply_refuses_unverifiable_tuf_metadata_before_it_changes_anything() {
        use ed25519_dalek::{Signer, SigningKey};
        let root = TempDir::new("fw-update-tuf-apply");
        let (dir, bundle) = (root.path(), root.path().join("bundle"));
        // The embedded root does not trust the test keys.
        repo::write_metadata(&bundle, 1, &[]);
        fs::write(dir.join(TARGET), b"old release").unwrap();
        fs::write(bundle.join("payload"), PAYLOAD).unwrap();
        let mut manifest = Manifest {
            from_sha256: digest(b"old release"),
            from_version: "1.2.3".into(),
            product: "fleet-watch".into(),
            schema: 1,
            sha256: digest(PAYLOAD),
            signature: String::new(),
            size: PAYLOAD.len() as u64,
            target: platform(),
            version: "1.2.4".into(),
        };
        let key = SigningKey::from_bytes(&[29; 32]);
        manifest.signature = hex::encode(key.sign(&manifest.canonical().unwrap()).to_bytes());
        let mut signed = serde_json::to_value(&manifest).unwrap();
        signed["signature"] = manifest.signature.clone().into();
        fs::write(bundle.join("manifest.json"), signed.to_string()).unwrap();
        let apply = || {
            apply_key(
                dir,
                &bundle,
                key.verifying_key().to_bytes(),
                |_| Some(u64::MAX),
                |_, _| Ok(TrialReport::Prepared),
            )
        };
        assert!(apply().is_err());
        assert_eq!(fs::read(dir.join(TARGET)).unwrap(), b"old release");
        assert!(!dir.join(BACKUP).exists());
        // Without `tuf/` the signed manifest alone decides, as before.
        fs::remove_dir_all(bundle.join("tuf")).unwrap();
        assert_eq!(apply().unwrap().version, "1.2.4");
    }
}
