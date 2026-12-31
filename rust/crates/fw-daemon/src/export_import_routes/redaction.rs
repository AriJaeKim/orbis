fn scrub_diagnostics_value_inner(
    value: Value,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
    depth: usize,
) -> Value {
    if depth > SCRUB_MAX_DEPTH {
        return Value::String("[truncated]".into());
    }
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let clean_key = scrub_diagnostics_text(&k, skill_native, skill_posix, ctr);
                if (is_secret_key(&k) || fw_core::secrets::is_forbidden_secret_field(&k))
                    && !matches!(v, Value::Bool(_) | Value::Number(_) | Value::Null)
                {
                    out.insert(clean_key, Value::String("[redacted]".into()));
                    ctr.redactions += 1;
                } else {
                    out.insert(
                        clean_key,
                        scrub_diagnostics_value_inner(v, skill_native, skill_posix, ctr, depth + 1),
                    );
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(|v| {
                    scrub_diagnostics_value_inner(v, skill_native, skill_posix, ctr, depth + 1)
                })
                .collect(),
        ),
        Value::String(s) => {
            Value::String(scrub_diagnostics_text(&s, skill_native, skill_posix, ctr))
        }
        other => other,
    }
}

fn scrub_diagnostics_text(
    input: &str,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
) -> String {
    scrub_diagnostics_text_with(input, ctr, |text, local_ctr| {
        let pem = redact_pem_private_keys(text, local_ctr);
        let s0 = fw_core::redact::redact_labelled_fields(&pem);
        local_ctr.redactions += usize::from(s0 != pem);
        let s1 = redact_bearer_tokens(&s0, local_ctr);
        let s2 = redact_personal_paths(&s1, skill_native, skill_posix, local_ctr);
        Ok::<String, std::convert::Infallible>(redact_text(&s2, local_ctr))
    })
}

fn scrub_diagnostics_text_with<E, F>(input: &str, ctr: &mut ExportCounter, pass: F) -> String
where
    F: FnOnce(&str, &mut ExportCounter) -> Result<String, E>,
{
    let mut local_redactions = ctr.redactions;
    let out = fw_core::redact::redact_or_unavailable(|| {
        let mut local_ctr = ExportCounter {
            redactions: local_redactions,
            skipped: Vec::new(),
        };
        let result = pass(input, &mut local_ctr)?;
        local_redactions = local_ctr.redactions;
        Ok::<String, E>(result)
    });
    if out == fw_core::redact::REDACTED_UNAVAILABLE {
        ctr.redactions += 1;
    } else {
        ctr.redactions = local_redactions;
    }
    out
}

fn find_pem_marker(text: &str, prefix: &str, mut from: usize) -> Option<(usize, usize)> {
    while let Some(rel) = text[from..].find(prefix) {
        let start = from + rel;
        from = start + prefix.len();
        // A label ends at the first invalid byte, including a newline or the next
        // marker. Each attempt scans only its own label, even for long custom labels.
        let tail = &text[from..];
        let len = tail
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b' ')
            .count();
        if tail[len..].starts_with("-----")
            && (tail[..len].ends_with("PRIVATE KEY") || tail[..len].ends_with("PRIVATE KEY BLOCK"))
        {
            return Some((start, from + len + 5));
        }
    }
    None
}

fn find_pem_begin_marker(text: &str, from: usize) -> Option<(usize, usize)> {
    find_pem_marker(text, "-----BEGIN ", from)
}

fn find_pem_end_marker(text: &str, from: usize) -> Option<(usize, usize)> {
    find_pem_marker(text, "-----END ", from)
}

/// Byte offset just past a PEM END marker that appears before any BEGIN marker on the line.
fn orphan_pem_end_offset(line: &str) -> Option<usize> {
    let (end_start, end_end) = find_pem_end_marker(line, 0)?;
    match find_pem_begin_marker(line, 0) {
        Some((begin_start, _)) if begin_start < end_start => None,
        _ => Some(end_end),
    }
}

/// True when the line's last PEM BEGIN marker has no matching END marker after it.
fn opens_pem_block_line(line: &str) -> bool {
    let mut last_begin = None;
    let mut pos = 0usize;
    while let Some((start, end)) = find_pem_begin_marker(line, pos) {
        last_begin = Some(start);
        pos = end;
    }
    let Some(begin_start) = last_begin else {
        return false;
    };
    let mut last_end = None;
    let mut end_pos = 0usize;
    while let Some((start, end)) = find_pem_end_marker(line, end_pos) {
        last_end = Some(start);
        end_pos = end;
    }
    last_end.is_none_or(|e| e < begin_start)
}

fn redact_pem_private_keys(input: &str, ctr: &mut ExportCounter) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some((begin_pos, header_end)) = find_pem_begin_marker(rest, 0) {
        out.push_str(&rest[..begin_pos]);
        out.push_str("[redacted]");
        ctr.redactions += 1;
        let tail = &rest[header_end..];
        if let Some((_, close_end)) = find_pem_end_marker(tail, 0) {
            rest = &tail[close_end..];
            continue;
        }
        rest = "";
        break;
    }
    out.push_str(rest);
    out
}

fn redact_bearer_tokens(input: &str, ctr: &mut ExportCounter) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let word_start = i == 0 || !is_word_byte(bytes[i - 1]);
        if word_start && (lower[i..].starts_with("bearer ") || lower[i..].starts_with("bearer\t")) {
            let mut j = i + "bearer ".len();
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            let tok_start = j;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'"' | b'\'' | b',' | b';')
            {
                j += 1;
            }
            if j > tok_start && !input[tok_start..j].starts_with("[redacted]") {
                out.push_str(&input[i..tok_start]);
                out.push_str("[redacted]");
                ctr.redactions += 1;
                i = j;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_personal_paths(
    input: &str,
    skill_native: &str,
    skill_posix: &str,
    ctr: &mut ExportCounter,
) -> String {
    let mut text = input.to_owned();
    for prefix in [skill_native, skill_posix] {
        if !prefix.is_empty() && text.contains(prefix) {
            let matches = text.matches(prefix).count();
            text = text.replace(prefix, "<skill_dir>");
            ctr.redactions += matches;
        }
    }
    let scrubbed_homes = fw_core::redact::scrub_home_paths_cow(&text, None);
    if scrubbed_homes.as_ref() != text {
        ctr.redactions += 1;
        text = scrubbed_homes.into_owned();
    }
    // Redact Windows (`C:\Users\<user>...`, `C:/Users/<user>...`) and Unix (`/Users/<user>...`, `/home/<user>...`) paths.
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let is_win_user_path = i + 9 < bytes.len()
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (lower[i + 2..].starts_with("\\users\\") || lower[i + 2..].starts_with("/users/"));
        let is_unix_user_path = (i == 0 || !is_word_byte(bytes[i - 1]))
            && (lower[i..].starts_with("/users/") || lower[i..].starts_with("/home/"));
        let path_start = (is_win_user_path || is_unix_user_path).then_some(i);

        if let Some(start) = path_start {
            let mut end = start;
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !matches!(bytes[end], b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}')
            {
                end += 1;
            }
            out.push_str("[path]");
            ctr.redactions += 1;
            i = end;
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Build a deterministic deflated ZIP archive in memory (sorted entries, fixed DOS timestamp).
fn build_deterministic_zip(
    members: &BTreeMap<String, Vec<u8>>,
    max_zip_bytes: usize,
) -> Result<Vec<u8>, ()> {
    struct CentralEntry {
        name: Vec<u8>,
        crc32: u32,
        compressed_len: u32,
        uncompressed_len: u32,
        local_offset: u32,
    }

    let mut archive: Vec<u8> = Vec::new();
    let mut central_entries: Vec<CentralEntry> = Vec::with_capacity(members.len());

    for (name, data) in members {
        let name_bytes = name.as_bytes();
        let mut crc = Crc::new();
        crc.update(data);
        let crc32 = crc.sum();

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).map_err(|_| ())?;
        let compressed = encoder.finish().map_err(|_| ())?;

        let local_offset = u32::try_from(archive.len()).map_err(|_| ())?;
        let compressed_len = u32::try_from(compressed.len()).map_err(|_| ())?;
        let uncompressed_len = u32::try_from(data.len()).map_err(|_| ())?;
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| ())?;

        // Local file header (30 bytes + name + compressed data)
        archive.extend_from_slice(&ZIP_LOCAL_FILE_HEADER_SIG.to_le_bytes());
        archive.extend_from_slice(&ZIP_VERSION_NEEDED_DEFLATE.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // flags
        archive.extend_from_slice(&ZIP_METHOD_DEFLATE.to_le_bytes());
        archive.extend_from_slice(&ZIP_FIXED_DOS_TIME.to_le_bytes());
        archive.extend_from_slice(&ZIP_FIXED_DOS_DATE.to_le_bytes());
        archive.extend_from_slice(&crc32.to_le_bytes());
        archive.extend_from_slice(&compressed_len.to_le_bytes());
        archive.extend_from_slice(&uncompressed_len.to_le_bytes());
        archive.extend_from_slice(&name_len.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // extra len
        archive.extend_from_slice(name_bytes);
        archive.extend_from_slice(&compressed);

        if archive.len() > max_zip_bytes {
            return Err(());
        }

        central_entries.push(CentralEntry {
            name: name_bytes.to_vec(),
            crc32,
            compressed_len,
            uncompressed_len,
            local_offset,
        });
    }

    let central_start = u32::try_from(archive.len()).map_err(|_| ())?;
    for entry in &central_entries {
        let name_len = u16::try_from(entry.name.len()).map_err(|_| ())?;
        archive.extend_from_slice(&ZIP_CENTRAL_DIR_HEADER_SIG.to_le_bytes());
        archive.extend_from_slice(&ZIP_VERSION_MADE_BY_UNIX.to_le_bytes());
        archive.extend_from_slice(&ZIP_VERSION_NEEDED_DEFLATE.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // flags
        archive.extend_from_slice(&ZIP_METHOD_DEFLATE.to_le_bytes());
        archive.extend_from_slice(&ZIP_FIXED_DOS_TIME.to_le_bytes());
        archive.extend_from_slice(&ZIP_FIXED_DOS_DATE.to_le_bytes());
        archive.extend_from_slice(&entry.crc32.to_le_bytes());
        archive.extend_from_slice(&entry.compressed_len.to_le_bytes());
        archive.extend_from_slice(&entry.uncompressed_len.to_le_bytes());
        archive.extend_from_slice(&name_len.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // extra len
        archive.extend_from_slice(&0u16.to_le_bytes()); // comment len
        archive.extend_from_slice(&0u16.to_le_bytes()); // disk start
        archive.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        archive.extend_from_slice(&ZIP_EXTERNAL_ATTR_FILE_0644.to_le_bytes());
        archive.extend_from_slice(&entry.local_offset.to_le_bytes());
        archive.extend_from_slice(&entry.name);
        if archive.len() > max_zip_bytes {
            return Err(());
        }
    }
    let central_size = u32::try_from(archive.len()).map_err(|_| ())? - central_start;
    let entry_count = u16::try_from(central_entries.len()).map_err(|_| ())?;

    // End of central directory record (22 bytes)
    archive.extend_from_slice(&ZIP_END_OF_CENTRAL_DIR_SIG.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes()); // disk number
    archive.extend_from_slice(&0u16.to_le_bytes()); // central dir disk
    archive.extend_from_slice(&entry_count.to_le_bytes());
    archive.extend_from_slice(&entry_count.to_le_bytes());
    archive.extend_from_slice(&central_size.to_le_bytes());
    archive.extend_from_slice(&central_start.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes()); // comment len

    if archive.len() > max_zip_bytes {
        return Err(());
    }
    Ok(archive)
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn select_sections<'a>(
    requested: &[String],
    allowed: &'a [&'a str],
) -> Result<Vec<&'a str>, Response> {
    select_sections_with_code(requested, allowed, "invalid_sections")
}

fn select_sections_with_code<'a>(
    requested: &[String],
    allowed: &'a [&'a str],
    err_code: &'static str,
) -> Result<Vec<&'a str>, Response> {
    if requested.is_empty() || requested.iter().any(|s| !allowed.contains(&s.as_str())) {
        return Err(error(400, err_code));
    }
    Ok(allowed
        .iter()
        .copied()
        .filter(|a| requested.iter().any(|r| r == a))
        .collect())
}

fn export_result_response(
    filename: &str,
    mime: &str,
    content: String,
    sections: &[&str],
    ctr: &ExportCounter,
    now: DateTime<Utc>,
) -> Response {
    let bytes = content.len();
    if bytes > EXPORT_MAX_BYTES {
        return error(413, "export_too_large");
    }
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "filename": filename,
            "mime": mime,
            "content": content,
            "bytes": bytes,
            "sections": sections,
            "redactions": ctr.redactions,
            "skipped": ctr.skipped,
            "generated_at": now.to_rfc3339(),
        }),
    )
}

fn build_board_settings(
    board: Option<&Value>,
    toggles: Option<&ToggleStore>,
    ctr: &mut ExportCounter,
) -> Result<Value, Response> {
    let browser_in = match board {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => match map.get("browser") {
            None | Some(Value::Null) => None,
            Some(Value::Object(b)) => Some(b),
            Some(_) => return Err(error(400, "invalid_board")),
        },
        Some(_) => return Err(error(400, "invalid_board")),
    };

    let mut browser_kept: BTreeMap<String, String> = BTreeMap::new();
    let mut total = 0usize;
    if let Some(map) = browser_in {
        for (key, val) in map {
            let Some(raw) = val.as_str() else {
                return Err(error(400, "invalid_board"));
            };
            if !BOARD_SETTINGS_KEYS.contains(&key.as_str()) {
                let short: String = key.chars().take(64).collect();
                ctr.skip(format!("board:{short} (not a board setting)"));
                continue;
            }
            let size = raw.len();
            if size > BOARD_VALUE_MAX_BYTES || total.saturating_add(size) > BOARD_TOTAL_MAX_BYTES {
                ctr.skip(format!("board:{key} (over size limit)"));
                continue;
            }
            let sanitized = match serde_json::from_str::<Value>(raw) {
                Ok(parsed) => {
                    let scrubbed = scrub_value(parsed, ctr, 0);
                    serde_json::to_string(&scrubbed).unwrap_or_else(|_| redact_text(raw, ctr))
                }
                Err(_) => redact_text(raw, ctr),
            };
            browser_kept.insert(key.clone(), sanitized);
            total = total.saturating_add(size);
        }
    }

    let mut ordered_browser = Map::new();
    for &key in BOARD_SETTINGS_KEYS {
        if let Some(val) = browser_kept.remove(key) {
            ordered_browser.insert(key.into(), Value::String(val));
        }
    }

    let grid_layout = toggles
        .and_then(|store| store.load().ok())
        .and_then(|state| serde_json::to_value(state).ok())
        .and_then(|v| v.get("grid_layout").cloned())
        .filter(Value::is_array)
        .unwrap_or_else(|| Value::Array(Vec::new()));

    Ok(json!({
        "format": BOARD_SETTINGS_FORMAT,
        "browser": Value::Object(ordered_browser),
        "server": {
            "grid_layout": grid_layout,
        },
    }))
}
