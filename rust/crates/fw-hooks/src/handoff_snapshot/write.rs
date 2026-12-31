//! Resolve, protect, write and verify one snapshot file for any lifecycle event.

use super::*;

/// Resolve the handoff file and T3 thread an event is bound to; `None` when it is not allowed.
pub(super) fn resolve_target(
    event: &Map<String, Value>,
    config: &HandoffSnapshotConfig,
    env_hint: Option<&str>,
) -> Option<(PathBuf, Option<String>)> {
    let thread = match config.auto_clear {
        Some(ref ac) => {
            if !auto_clear_source_allowed_with_env(event, ac, env_hint) {
                return None;
            }
            if ac.t3_thread_id == T3_AUTO_THREAD {
                let resolved = resolve_auto_thread_with_env(event, env_hint)?;
                let source = ac.t3_source_conversation_id.as_str();
                let session = event.get("session_id").and_then(Value::as_str);
                if !source.is_empty() && session != Some(source) {
                    return None;
                }
                Some(resolved)
            } else if !ac.t3_thread_id.is_empty() {
                Some(ac.t3_thread_id.clone())
            } else {
                config.thread_id.clone()
            }
        }
        None => config.thread_id.clone(),
    };
    let path = resolve_handoff_path(&config.options.handoff_path, event, thread.as_deref())?;
    Some((path, thread))
}

/// A snapshot whose bytes on disk match `sha256`.
pub(super) struct WrittenSnapshot {
    pub path: PathBuf,
    pub sha256: String,
}

/// Write and verify a snapshot; `None` when unbound or a manual handoff is kept.
pub(super) fn write_snapshot(
    event: &Map<String, Value>,
    config: &HandoffSnapshotConfig,
    env_hint: Option<&str>,
    now_f64: f64,
) -> io::Result<Option<WrittenSnapshot>> {
    let Some((handoff_path, thread)) = resolve_target(event, config, env_hint) else {
        return Ok(None);
    };
    let Some(root) = most_specific_root(&handoff_path, &config.reference_roots) else {
        return Ok(None);
    };
    verify_relative_chain_no_reparse(&handoff_path, root)?;

    let turn_started = if config.options.manual_handoff == ManualHandoffPolicy::ReplaceStale {
        validate_state_root(&config.options.state_root)
            .ok()
            .filter(|root_dir| {
                fs::symlink_metadata(root_dir)
                    .map(|m| !is_reparse_or_symlink(&m) && m.is_dir())
                    .unwrap_or(false)
            })
            .and_then(|safe_state_root| {
                let sp = session_state_path(&safe_state_root, event)?;
                let (bytes, state) =
                    read_bytes_bounded(&sp, Some(&safe_state_root), config.limits.state_bytes);
                if state != ReadState::Ok {
                    return None;
                }
                let val = parse_strict(
                    &bytes?,
                    JsonLimits::strict(config.limits.state_bytes, MAX_JSON_DEPTH),
                )
                .ok()?;
                val.get("turn_started_at").and_then(Value::as_f64)
            })
    } else {
        None
    };

    if manual_kept(
        &handoff_path,
        config.options.manual_handoff,
        turn_started,
        &config.reference_roots,
    )? {
        return Ok(None);
    }

    let data = build_snapshot(
        event,
        &config.options,
        config.limits,
        &config.reference_roots,
        thread.as_deref(),
        now_f64 as i64,
    );

    if !manual_kept(
        &handoff_path,
        config.options.manual_handoff,
        turn_started,
        &config.reference_roots,
    )? {
        atomic_write_bytes(
            &handoff_path,
            &data,
            true,
            ATOMIC_WRITE_RETRIES,
            ATOMIC_WRITE_RETRY_BASE_MS,
        )?;
        let sha256 = sha256_hex(&data);
        let stored = read_under_roots(&handoff_path, &config.reference_roots, data.len());
        if stored.map(|bytes| sha256_hex(&bytes)).as_ref() != Some(&sha256) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "snapshot verification failed",
            ));
        }
        return Ok(Some(WrittenSnapshot {
            path: handoff_path,
            sha256,
        }));
    }
    Ok(None)
}
