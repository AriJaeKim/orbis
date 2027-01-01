/// Handle `POST /v1/diagnostics/export`.
///
/// Collects a bounded, read-only, redacted diagnostics `.zip` archive from the daemon's
/// `skill_dir` in memory (no arbitrary output paths, zero symlink/reparse traversal, all
/// secrets/tokens/PEM keys/personal paths redacted) and returns its metadata, SHA-256,
/// entry summary, and base64-encoded ZIP payload.
pub(crate) fn respond_diagnostics_export(
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    skill_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_DIAGNOSTICS_EXPORT_BODY_BYTES {
        return error(413, "body_too_large");
    }
    if !head.body.is_empty()
        && serde_json::from_slice::<DiagnosticsExportRequest>(head.body).is_err()
    {
        return error(400, "invalid_payload");
    }
    let Some(skill_root) = skill_dir else {
        return error(503, "diagnostics_unavailable");
    };
    if verify_dir_no_reparse(skill_root).is_err() {
        return error(503, "diagnostics_unavailable");
    }

    let skill_native = skill_root.to_string_lossy().into_owned();
    let skill_posix = path_posix(skill_root);
    let mut ctr = ExportCounter::default();
    let mut members: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut entries: Vec<Value> = Vec::new();
    let mut parsed_status: Option<Value> = None;
    let mut version_text: Option<String> = None;

    for &(rel_path, arcname) in DIAGNOSTICS_JSON_SOURCES {
        match read_diag_file_bounded(skill_root, rel_path, DIAGNOSTICS_MAX_FILE_BYTES) {
            DiagRead::Ok(raw) => {
                let original_bytes = raw.len();
                let (scrubbed_bytes, format_note) = match serde_json::from_slice::<Value>(&raw) {
                    Ok(parsed) => {
                        if rel_path == "daemon/status.json" && parsed.is_object() {
                            parsed_status = Some(parsed.clone());
                        }
                        let scrubbed = scrub_diagnostics_value(
                            parsed,
                            &skill_native,
                            &skill_posix,
                            &mut ctr,
                            0,
                        );
                        let mut text = fw_core::redact::serialize_diagnostics_json_fail_closed(
                            &scrubbed, true,
                        );
                        text.push('\n');
                        (text.into_bytes(), "json")
                    }
                    Err(_) => {
                        let raw_text = String::from_utf8_lossy(&raw);
                        let scrubbed = scrub_diagnostics_text(
                            &raw_text,
                            &skill_native,
                            &skill_posix,
                            &mut ctr,
                        );
                        (scrubbed.into_bytes(), "raw_text_fallback")
                    }
                };
                let included_bytes = scrubbed_bytes.len();
                members.insert(arcname.to_owned(), scrubbed_bytes);
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": "included",
                    "format": format_note,
                    "original_bytes": original_bytes,
                    "included_bytes": included_bytes,
                    "redacted": true,
                    "truncated": false,
                }));
            }
            DiagRead::Status(status) => {
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": status,
                }));
            }
        }
    }

    for &(rel_path, arcname) in DIAGNOSTICS_TAIL_SOURCES {
        match read_diag_tail_bounded(skill_root, rel_path, DIAGNOSTICS_MAX_TAIL_BYTES) {
            DiagTailRead::Ok {
                bytes,
                total_bytes,
                truncated_head,
            } => {
                let (scrubbed_bytes, line_count, truncated) = scrub_diagnostics_jsonl_tail(
                    &bytes,
                    truncated_head,
                    DIAGNOSTICS_MAX_TAIL_LINES,
                    &skill_native,
                    &skill_posix,
                    &mut ctr,
                );
                let included_bytes = scrubbed_bytes.len();
                members.insert(arcname.to_owned(), scrubbed_bytes);
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": "included",
                    "format": "jsonl_tail",
                    "original_bytes": total_bytes,
                    "included_bytes": included_bytes,
                    "included_lines": line_count,
                    "truncated": truncated,
                    "redacted": true,
                }));
            }
            DiagTailRead::Status(status) => {
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": status,
                }));
            }
        }
    }

    for &(rel_path, arcname) in DIAGNOSTICS_TEXT_SOURCES {
        match read_diag_file_bounded(skill_root, rel_path, DIAGNOSTICS_MAX_VERSION_BYTES) {
            DiagRead::Ok(raw) => {
                let original_bytes = raw.len();
                let raw_text = String::from_utf8_lossy(&raw);
                let cleaned =
                    scrub_diagnostics_text(raw_text.trim(), &skill_native, &skill_posix, &mut ctr);
                if rel_path == "VERSION" && !cleaned.is_empty() {
                    version_text = Some(cleaned.clone());
                }
                let scrubbed_bytes = if cleaned.is_empty() {
                    Vec::new()
                } else {
                    format!("{cleaned}\n").into_bytes()
                };
                let included_bytes = scrubbed_bytes.len();
                members.insert(arcname.to_owned(), scrubbed_bytes);
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": "included",
                    "format": "text",
                    "original_bytes": original_bytes,
                    "included_bytes": included_bytes,
                    "redacted": true,
                    "truncated": false,
                }));
            }
            DiagRead::Status(status) => {
                entries.push(json!({
                    "source": rel_path,
                    "archive_path": arcname,
                    "status": status,
                }));
            }
        }
    }

    if version_text.is_none()
        && let Some(raw_ver) = parsed_status
            .as_ref()
            .and_then(|s| s.get("version"))
            .or_else(|| snap.status.get("version"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        version_text = Some(scrub_diagnostics_text(
            raw_ver,
            &skill_native,
            &skill_posix,
            &mut ctr,
        ));
    }

    let watcher_state = if parsed_status.is_some() || snap.status.is_object() {
        "running"
    } else {
        "unknown"
    };
    let stamp = now.to_rfc3339();

    let metadata = scrub_diagnostics_value(
        json!({
            "schema": DIAGNOSTICS_METADATA_SCHEMA_VERSION,
            "exported_at": stamp,
            "telemetry": "disabled",
            "fleet_watch_version": version_text,
            "daemon_version": env!("CARGO_PKG_VERSION"),
            "watcher_state": watcher_state,
            "os": {
                "family": std::env::consts::FAMILY,
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "architecture": fw_core::windows_host::architecture(),
            },
        }),
        &skill_native,
        &skill_posix,
        &mut ctr,
        0,
    );
    let mut metadata_text =
        fw_core::redact::serialize_diagnostics_json_fail_closed(&metadata, true);
    metadata_text.push('\n');
    members.insert("metadata.json".to_owned(), metadata_text.into_bytes());

    let manifest = json!({
        "schema": DIAGNOSTICS_SCHEMA_VERSION,
        "exported_at": stamp,
        "telemetry": "disabled",
        "read_only": true,
        "limits": {
            "max_file_bytes": DIAGNOSTICS_MAX_FILE_BYTES,
            "max_tail_bytes": DIAGNOSTICS_MAX_TAIL_BYTES,
            "max_tail_lines": DIAGNOSTICS_MAX_TAIL_LINES,
        },
        "entries": entries,
    });
    let mut manifest_text =
        fw_core::redact::serialize_diagnostics_json_fail_closed(&manifest, true);
    manifest_text.push('\n');
    members.insert("manifest.json".to_owned(), manifest_text.into_bytes());

    // Same archive format as the CLI. A bundle too large to store uncompressed is deflated.
    let mut zip_bytes = Vec::new();
    if fw_core::diagnostics::write_stored_zip(&mut zip_bytes, &members).is_err()
        || zip_bytes.len() > DIAGNOSTICS_MAX_ZIP_BYTES
    {
        let Ok(deflated) = build_deterministic_zip(&members, DIAGNOSTICS_MAX_ZIP_BYTES) else {
            return error(413, "export_too_large");
        };
        zip_bytes = deflated;
    }
    let sha256_hex = hex::encode(Sha256::digest(&zip_bytes));
    let zip_base64 = base64_encode(&zip_bytes);

    let included_count = entries
        .iter()
        .filter(|e| e.get("status").and_then(Value::as_str) == Some("included"))
        .count();
    let missing_count = entries
        .iter()
        .filter(|e| e.get("status").and_then(Value::as_str) == Some("missing"))
        .count();
    let skipped_count = entries
        .iter()
        .filter(|e| {
            e.get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("skipped_"))
        })
        .count();

    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "schema": DIAGNOSTICS_SCHEMA_VERSION,
            "zip_bytes": zip_bytes.len(),
            "sha256": sha256_hex,
            "zip_base64": zip_base64,
            "included_count": included_count,
            "missing_count": missing_count,
            "skipped_count": skipped_count,
            "entries": entries,
            "redactions": ctr.redactions,
            "generated_at": stamp,
        }),
    )
}

enum DiagRead {
    Ok(Vec<u8>),
    Status(&'static str),
}

enum DiagTailRead {
    Ok {
        bytes: Vec<u8>,
        total_bytes: u64,
        truncated_head: bool,
    },
    Status(&'static str),
}

fn check_diag_parent_dirs(skill_root: &Path, rel_path: &str) -> Result<PathBuf, &'static str> {
    let mut current = skill_root.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for &part in &parts[..parts.len().saturating_sub(1)] {
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err("missing"),
            Err(_) => return Err("skipped_unsafe_path"),
            Ok(_) => {
                if verify_dir_no_reparse(&current).is_err() {
                    return Err("skipped_unsafe_path");
                }
            }
        }
    }
    if let Some(&leaf) = parts.last() {
        current.push(leaf);
    }
    Ok(current)
}

fn map_diag_open_error(err: &io::Error) -> &'static str {
    match err.kind() {
        io::ErrorKind::NotFound => "missing",
        io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied => "skipped_unsafe_path",
        _ => "skipped_unreadable",
    }
}

fn read_diag_file_bounded(skill_root: &Path, rel_path: &str, max_bytes: usize) -> DiagRead {
    let path = match check_diag_parent_dirs(skill_root, rel_path) {
        Ok(p) => p,
        Err(status) => return DiagRead::Status(status),
    };
    let (file, meta) = match regular(&path, OpenOptions::new().read(true)) {
        Ok(ok) => ok,
        Err(err) => return DiagRead::Status(map_diag_open_error(&err)),
    };
    if meta.len() > max_bytes as u64 {
        return DiagRead::Status("skipped_too_large");
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    if file
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .is_err()
    {
        return DiagRead::Status("skipped_unreadable");
    }
    if buf.len() > max_bytes {
        return DiagRead::Status("skipped_too_large");
    }
    DiagRead::Ok(buf)
}

fn read_diag_tail_bounded(
    skill_root: &Path,
    rel_path: &str,
    max_tail_bytes: usize,
) -> DiagTailRead {
    let path = match check_diag_parent_dirs(skill_root, rel_path) {
        Ok(p) => p,
        Err(status) => return DiagTailRead::Status(status),
    };
    let (mut file, meta) = match regular(&path, OpenOptions::new().read(true)) {
        Ok(ok) => ok,
        Err(err) => return DiagTailRead::Status(map_diag_open_error(&err)),
    };
    let total_bytes = meta.len();
    let start = total_bytes.saturating_sub(max_tail_bytes as u64);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return DiagTailRead::Status("skipped_unreadable");
    }
    let mut bytes = Vec::with_capacity((total_bytes - start).min(max_tail_bytes as u64) as usize);
    if file
        .take(max_tail_bytes as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return DiagTailRead::Status("skipped_unreadable");
    }
    DiagTailRead::Ok {
        bytes,
        total_bytes,
        truncated_head: start > 0,
    }
}

fn scrub_diagnostics_jsonl_tail(
    raw: &[u8],
    truncated_head: bool,
    max_lines: usize,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
) -> (Vec<u8>, usize, bool) {
    let decoded = String::from_utf8_lossy(raw);
    let mut lines: Vec<&str> = decoded.lines().collect();
    if truncated_head && !lines.is_empty() {
        lines.remove(0);
    }
    let truncated_lines = lines.len() > max_lines;
    if truncated_lines {
        let drop_count = lines.len() - max_lines;
        lines.drain(0..drop_count);
    }
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    // Plain-text private-key blocks span lines, so per-line redaction alone would leak body/END lines.
    let mut in_pem = false;
    // Output index just past the last structured JSON line: an orphan END marker (when the tail
    // started mid-key) retroactively wipes plain-text body lines back to here.
    let mut plain_start = 0usize;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let mut rest = line;
        if in_pem {
            let Some((_, end)) = find_pem_end_marker(line, 0) else {
                ctr.redactions += 1;
                continue;
            };
            rest = &line[end..];
        } else if let Ok(parsed) = serde_json::from_str::<Value>(line) {
            let is_structured = parsed.is_object() || parsed.is_array();
            let scrubbed = scrub_diagnostics_value(parsed, skill_native, skill_posix, ctr, 0);
            out_lines.push(fw_core::redact::serialize_diagnostics_json_fail_closed(
                &scrubbed, false,
            ));
            if is_structured {
                plain_start = out_lines.len();
            }
            continue;
        } else if let Some(end) = orphan_pem_end_offset(line) {
            out_lines.truncate(plain_start);
            out_lines.push("[redacted]".to_owned());
            ctr.redactions += 1;
            rest = &line[end..];
        }
        in_pem = opens_pem_block_line(rest);
        if rest.trim().is_empty() {
            continue;
        }
        out_lines.push(scrub_diagnostics_text(rest, skill_native, skill_posix, ctr));
    }
    let line_count = out_lines.len();
    let mut text = out_lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    (
        text.into_bytes(),
        line_count,
        truncated_head || truncated_lines,
    )
}

fn scrub_diagnostics_value(
    value: Value,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
    depth: usize,
) -> Value {
    let mut local_redactions = ctr.redactions;
    let out = fw_core::redact::scrub_diagnostics_value_fail_closed(|| {
        let mut local_ctr = ExportCounter {
            redactions: local_redactions,
            skipped: Vec::new(),
        };
        let scrubbed =
            scrub_diagnostics_value_inner(value, skill_native, skill_posix, &mut local_ctr, depth);
        local_redactions = local_ctr.redactions;
        Ok::<Value, std::convert::Infallible>(scrubbed)
    });
    if out.as_str() == Some(fw_core::redact::REDACTED_UNAVAILABLE) {
        ctr.redactions += 1;
    } else {
        ctr.redactions = local_redactions;
    }
    out
}
