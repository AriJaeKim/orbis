fn sanitize_machines(status: &Value) -> Value {
    let fleet = status.get("fleet").and_then(Value::as_object);
    let ok = fleet
        .and_then(|f| f.get("ok"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let nodes = fleet
        .and_then(|f| f.get("nodes"))
        .and_then(Value::as_array)
        .map(|arr| {
            let kept: Vec<Value> = arr
                .iter()
                .filter_map(Value::as_object)
                .map(|node| {
                    let mut out = Map::new();
                    for key in ["host", "os", "online", "last_seen", "is_self"] {
                        out.insert(key.into(), node.get(key).cloned().unwrap_or(Value::Null));
                    }
                    Value::Object(out)
                })
                .collect();
            Value::Array(kept)
        })
        .unwrap_or(Value::Null);
    json!({
        "ok": ok,
        "nodes": nodes,
    })
}

fn list_skills_in_dir(dir: Option<&Path>, cfg: &ExportImportConfig) -> Vec<(String, PathBuf)> {
    let Some(dir) = dir else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let skill_md = path.join("SKILL.md");
        if !skill_md.is_file() || is_path_denied(&skill_md, &cfg.deny_dirs) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        found.push((name, skill_md));
    }
    found.sort_by_key(|a| a.0.to_ascii_lowercase());
    found
}

fn scan_other_glob(
    pattern: &str,
    cfg: &ExportImportConfig,
    ctr: &mut ExportCounter,
) -> Result<Vec<Value>, Response> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() || trimmed.len() > EXPORT_OTHER_GLOB_MAX {
        return Err(error(400, "invalid_other_glob"));
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.split('/').any(|seg| seg == "..") {
        return Err(error(400, "invalid_other_glob"));
    }

    let mut files: Vec<Value> = Vec::new();
    let mut total = 0usize;

    for root in &cfg.other_roots {
        let Ok(canon_root) = std::fs::canonicalize(root) else {
            continue;
        };
        let root_posix = path_posix(&canon_root);
        let rel = if Path::new(&normalized).is_absolute() {
            let prefix = format!("{}/", root_posix.trim_end_matches('/'));
            let Some((base, relative)) = normalized.split_at_checked(prefix.len()) else {
                continue;
            };
            if !base.eq_ignore_ascii_case(&prefix) {
                continue;
            }
            relative
        } else {
            normalized.as_str()
        };
        if rel.is_empty() {
            continue;
        }

        let mut candidates = Vec::new();
        collect_matching_files(&canon_root, &canon_root, rel, &mut candidates, 0);
        candidates.sort();

        for path in candidates {
            if files.len() >= EXPORT_OTHER_MAX_FILES || total >= EXPORT_OTHER_MAX_TOTAL_BYTES {
                ctr.skip("other: file/size cap reached");
                return Ok(files);
            }
            let Ok(rp) = std::fs::canonicalize(&path) else {
                continue;
            };
            let inside = rp.starts_with(&canon_root);
            let allowed_ext = rp
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .is_some_and(|ext| EXPORT_OTHER_SUFFIXES.contains(&ext.as_str()));
            if !inside || !rp.is_file() || !allowed_ext || is_path_denied(&rp, &cfg.deny_dirs) {
                let fname = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                ctr.skip(format!("other: {fname} (not allowed)"));
                continue;
            }
            let Some(text) = read_text_bounded(&rp, EXPORT_FILE_MAX_BYTES, false, cfg, ctr) else {
                continue;
            };
            total = total.saturating_add(text.len());
            files.push(json!({
                "path": path_posix(&rp),
                "content": text,
            }));
        }
    }

    if files.is_empty() && ctr.skipped.is_empty() {
        ctr.skip("other: no matching files under the allowed folders");
    }
    Ok(files)
}

fn collect_matching_files(
    root: &Path,
    dir: &Path,
    rel_pattern: &str,
    out: &mut Vec<PathBuf>,
    depth: usize,
) {
    if depth > 6 || out.len() >= EXPORT_OTHER_MAX_FILES * 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_matching_files(root, &path, rel_pattern, out, depth + 1);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_str = path_posix(rel);
            if glob_match(rel_pattern, &rel_str) {
                out.push(path);
            }
        }
    }
}

/// Simple deterministic glob matcher supporting `*`, `?`, and `**` without regex dependencies.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn is_path_denied(path: &Path, deny_dirs: &[PathBuf]) -> bool {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return true;
    }
    let Ok(rp) = std::fs::canonicalize(path) else {
        return true;
    };
    if let Some(name) = rp.file_name().and_then(|n| n.to_str())
        && is_denied_filename(name)
    {
        return true;
    }
    for dir in deny_dirs {
        if let Ok(canon_dir) = std::fs::canonicalize(dir)
            && (rp == canon_dir || rp.starts_with(&canon_dir))
        {
            return true;
        }
    }
    false
}

fn is_denied_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const DENIED: &[&str] = &[
        "secret",
        "token",
        "credential",
        "password",
        "api_key",
        "api-key",
        "apikey",
        ".env",
        "cookie",
        "oauth",
        "auth",
    ];
    DENIED.iter().any(|needle| lower.contains(needle))
}

fn read_text_bounded(
    path: &Path,
    max_bytes: usize,
    tail: bool,
    cfg: &ExportImportConfig,
    ctr: &mut ExportCounter,
) -> Option<String> {
    if is_path_denied(path, &cfg.deny_dirs) || !path.is_file() {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let size = meta.len() as usize;
    let mut fh = File::open(path).ok()?;
    if tail && size > max_bytes {
        fh.seek(SeekFrom::Start((size - max_bytes) as u64)).ok()?;
    }
    let mut buf = Vec::with_capacity(size.min(max_bytes));
    fh.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    // Keep lossy decoding for invalid file contents, but omit a partial
    // character at the edge of the requested byte window.
    let mut window = buf.as_slice();
    if size > max_bytes {
        if tail {
            while let Some((0x80..=0xbf, rest)) = window.split_first() {
                window = rest;
            }
        } else if let Err(err) = std::str::from_utf8(window)
            && err.error_len().is_none()
        {
            window = &window[..err.valid_up_to()];
        }
    }
    let mut text = String::from_utf8_lossy(window).into_owned();
    if size > max_bytes {
        if tail {
            text = format!("[... head truncated ...]\n{text}");
        } else {
            text.push_str("\n[... truncated ...]");
        }
    }
    Some(redact_text(&text, ctr))
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    const SUFFIXES: &[&str] = &[
        "secret",
        "password",
        "passwd",
        "api_key",
        "api-key",
        "apikey",
        "token",
        "credential",
        "credentials",
        "cookie",
        "pairing_code",
        "pairing-code",
        "pair_code",
        "pair-code",
        "authorization",
        "private_key",
        "private-key",
        "privatekey",
    ];
    SUFFIXES.iter().any(|s| lower.ends_with(s))
}

fn scrub_value(value: Value, ctr: &mut ExportCounter, depth: usize) -> Value {
    if depth > SCRUB_MAX_DEPTH {
        return Value::String("[truncated]".into());
    }
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if is_secret_key(&k)
                    && !matches!(v, Value::Bool(_) | Value::Number(_) | Value::Null)
                {
                    out.insert(k, Value::String("[redacted]".into()));
                    ctr.redactions += 1;
                } else {
                    out.insert(k, scrub_value(v, ctr, depth + 1));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(|v| scrub_value(v, ctr, depth + 1))
                .collect(),
        ),
        Value::String(s) => Value::String(redact_text(&s, ctr)),
        other => other,
    }
}

/// Deterministic redaction of API keys, JWTs, bearer/KV secrets, and Tailscale
/// IPv4/IPv6/MagicDNS addresses.
fn redact_text(input: &str, ctr: &mut ExportCounter) -> String {
    let scrubbed = fw_core::redact::scrub_for_export_cow(input, None);
    if scrubbed.as_ref() != input {
        ctr.redactions += 1;
    }
    let pass1 = redact_key_value_secrets(&scrubbed, ctr);
    redact_tokens_and_tailnet(&pass1, ctr)
}

fn redact_key_value_secrets(input: &str, ctr: &mut ExportCounter) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    const KEYS: &[&str] = &[
        "authorization",
        "api_key",
        "api-key",
        "apikey",
        "cookie",
        "pairing_code",
        "pairing-code",
        "pair_code",
        "pair-code",
        "password",
        "passwd",
        "secret",
        "token",
    ];

    while i < bytes.len() {
        let word_start = i == 0 || !is_word_byte(bytes[i - 1]);
        let mut matched_end: Option<(usize, usize)> = None;
        if word_start {
            for &kw in KEYS {
                if lower_bytes[i..].starts_with(kw.as_bytes()) {
                    let after_kw = i + kw.len();
                    if after_kw < bytes.len() && is_word_byte(bytes[after_kw]) {
                        continue;
                    }
                    let mut j = after_kw;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && (bytes[j] == b':' || bytes[j] == b'=') {
                        j += 1;
                        while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                            j += 1;
                        }
                        let val_start = j;
                        if val_start < bytes.len()
                            && !input[val_start..].starts_with("[redacted]")
                            && !input[val_start..].starts_with("<redacted>")
                        {
                            // Consume optional opening quote and non-delimiter value chars.
                            let mut k = val_start;
                            if k < bytes.len() && (bytes[k] == b'"' || bytes[k] == b'\'') {
                                k += 1;
                            }
                            let content_start = k;
                            while k < bytes.len()
                                && !bytes[k].is_ascii_whitespace()
                                && !matches!(bytes[k], b'"' | b'\'' | b',' | b';')
                            {
                                k += 1;
                            }
                            if k.saturating_sub(content_start) >= 6 {
                                matched_end = Some((val_start, k));
                                break;
                            }
                        }
                    }
                }
            }
        }

        if let Some((prefix_end, val_end)) = matched_end {
            out.push_str(&input[i..prefix_end]);
            out.push_str("[redacted]");
            ctr.redactions += 1;
            i = val_end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn redact_tokens_and_tailnet(input: &str, ctr: &mut ExportCounter) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let bytes = input.as_bytes();

    while i < bytes.len() {
        let start = i;
        if is_token_char(bytes[i]) {
            while i < bytes.len() && is_token_char(bytes[i]) {
                i += 1;
            }
            let tok = &input[start..i];
            if looks_like_secret_token(tok) || looks_like_tailnet_addr(tok) {
                out.push_str("[redacted]");
                ctr.redactions += 1;
            } else {
                out.push_str(tok);
            }
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/')
}

fn looks_like_secret_token(tok: &str) -> bool {
    if tok.starts_with(fw_contract::capabilities::SCOPED_TOKEN_PREFIX)
        && tok.len() >= fw_contract::capabilities::SCOPED_TOKEN_PREFIX.len() + 8
    {
        return true;
    }
    if tok.starts_with("sk-") && tok.len() >= 16 {
        return true;
    }
    if tok.starts_with("GOCSPX-") && tok.len() >= 16 {
        return true;
    }
    if (tok.starts_with("AKIA") || tok.starts_with("ASIA"))
        && tok.len() >= 20
        && tok[4..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return true;
    }
    if (tok.starts_with("ghp_")
        || tok.starts_with("gho_")
        || tok.starts_with("ghu_")
        || tok.starts_with("ghs_")
        || tok.starts_with("github_pat_"))
        && tok.len() >= 16
    {
        return true;
    }
    if tok.starts_with("AIza") && tok.len() >= 24 {
        return true;
    }
    if tok.len() >= 14
        && tok.starts_with("xox")
        && matches!(
            tok.as_bytes().get(3),
            Some(b'a' | b'b' | b'p' | b'r' | b's')
        )
        && tok.as_bytes().get(4) == Some(&b'-')
    {
        return true;
    }
    if tok.starts_with("eyJ") {
        let parts: Vec<&str> = tok.split('.').collect();
        if parts.len() == 3 && parts[0].len() >= 11 && parts[1].len() >= 8 && parts[2].len() >= 6 {
            return true;
        }
    }
    false
}
