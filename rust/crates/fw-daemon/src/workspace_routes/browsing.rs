pub(crate) fn respond_tree(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    policy_dir: Option<&Path>,
) -> Response {
    let Some(roots) = roots else {
        return error(503, "workspace_unavailable");
    };
    let (raw_root, raw_rel) = match parse_query_params(head.query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let Ok(policy) = crate::file_policy::load(policy_dir) else {
        return error(403, "file_policy_blocked");
    };
    let visible_roots = || {
        let mut names = roots.names();
        if crate::file_policy::active(&policy) {
            names.retain(|name| roots.permits_project(name, &policy));
        }
        names
    };
    let (rname, target, clean_rel) = match resolve_safe_path(roots, &raw_root, &raw_rel) {
        Ok(v) => v,
        Err((status, code)) => {
            return json_response(
                status,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": false,
                    "error": code,
                    "roots": visible_roots(),
                }),
            );
        }
    };
    if !crate::file_policy::visible_path(&target, &policy) {
        return error(403, "file_policy_blocked");
    }
    if !target.is_dir() {
        return json_response(
            404,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "error": "not_a_directory",
                "roots": visible_roots(),
            }),
        );
    }
    if verify_dir_no_reparse(&target).is_err() {
        return json_response(
            403,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "error": "symlink_blocked",
                "roots": visible_roots(),
            }),
        );
    }

    let read_dir = match fs::read_dir(&target) {
        Ok(it) => it,
        Err(_) => {
            return json_response(
                403,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": false,
                    "error": "unreadable_directory",
                    "roots": visible_roots(),
                }),
            );
        }
    };

    let mut entries: Vec<TreeEntry> = Vec::new();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if is_windows_device_name(&name) || roots.is_blocked_segment(&name) {
            continue;
        }
        if !crate::file_policy::visible_path(&item.path(), &policy) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(item.path()) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let is_dir = meta.is_dir();
        if !is_dir && is_blocked_file(&name) {
            continue;
        }
        let rel = if clean_rel.is_empty() {
            name.clone()
        } else {
            format!("{clean_rel}/{name}")
        };
        entries.push(TreeEntry {
            name,
            path: rel,
            kind: if is_dir { "dir" } else { "file" },
            size: if is_dir { None } else { Some(meta.len()) },
        });
    }

    entries.sort_by(|a, b| {
        let ord_a = if a.kind == "dir" { 0u8 } else { 1u8 };
        let ord_b = if b.kind == "dir" { 0u8 } else { 1u8 };
        ord_a
            .cmp(&ord_b)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    let truncated = entries.len() > MAX_WORKSPACE_TREE_ENTRIES;
    if truncated {
        entries.truncate(MAX_WORKSPACE_TREE_ENTRIES);
    }

    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "root": rname,
            "roots": visible_roots(),
            "path": clean_rel,
            "entries": entries,
            "truncated": truncated,
        }),
    )
}

// Resolve chat links before using the normal workspace reader and redaction.
fn chat_document(roots: &WorkspaceRoots, raw: &str) -> Option<(WorkspaceRoots, String, String)> {
    let path = Path::new(raw);
    crate::storage::verify_local_path(path, false).ok()?;
    let mut scoped = roots.clone();
    if let Some(dir) = std::env::home_dir().map(|h| h.join(".fleet-watch"))
        && path == dir.join("ARCHITECTURE_MAP.md")
    {
        scoped.insert("orbis-map", dir);
        return Some((scoped, "orbis-map".into(), "ARCHITECTURE_MAP.md".into()));
    }
    let (name, rel) = roots.roots.iter().find_map(|(name, base)| {
        base.parent()?;
        Some((name.clone(), path.strip_prefix(base).ok()?))
    })?;
    if rel.iter().any(|part| part.to_str().is_none_or(|s| s.starts_with('.') || s.contains(':'))) {
        return None;
    }
    Some((scoped, name, rel.to_str()?.to_owned()))
}

pub(crate) fn respond_file(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    policy_dir: Option<&Path>,
) -> Response {
    let Some(roots) = roots.filter(|registry| !registry.is_empty()) else {
        return error(503, "workspace_unavailable");
    };
    let (raw_root, raw_rel) = match parse_query_params(head.query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let scoped;
    let (roots, raw_root, raw_rel) = if raw_root.is_empty() && Path::new(&raw_rel).is_absolute() {
        let Some((registry, name, rel)) = chat_document(roots, &raw_rel) else {
            return error(403, "blocked_path");
        };
        scoped = registry;
        (&scoped, name, rel)
    } else {
        (roots, raw_root, raw_rel)
    };
    let (rname, target, clean_rel) = match resolve_safe_path(roots, &raw_root, &raw_rel) {
        Ok(v) => v,
        Err((status, code)) => return error(status, code),
    };
    let Ok(policy) = crate::file_policy::load(policy_dir) else {
        return error(403, "file_policy_blocked");
    };
    if !crate::file_policy::visible_path(&target, &policy) {
        return error(403, "file_policy_blocked");
    }
    if clean_rel.is_empty() {
        return error(400, "missing_file_path");
    }
    let Some(fname) = target.file_name().and_then(|n| n.to_str()) else {
        return error(403, "blocked_file");
    };
    if is_blocked_file(fname) || roots.is_blocked_segment(fname) {
        return error(403, "blocked_file");
    }
    let Ok(pre_meta) = fs::symlink_metadata(&target) else {
        return error(404, "not_a_file");
    };
    if is_reparse_or_symlink(&pre_meta) {
        return error(403, "symlink_blocked");
    }
    if !pre_meta.is_file() {
        return error(404, "not_a_file");
    }
    if verify_file_no_reparse(&target).is_err() {
        return error(403, "symlink_blocked");
    }
    let Ok(file) = open_local_file(&target) else {
        return error(403, "unreadable_file");
    };
    let Ok(meta) = file.metadata() else {
        return error(403, "unreadable_file");
    };
    let mut raw = Vec::new();
    if file
        .take((MAX_WORKSPACE_FILE_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .is_err()
    {
        return error(403, "unreadable_file");
    }
    let truncated = raw.len() > MAX_WORKSPACE_FILE_BYTES;
    let slice = &raw[..raw.len().min(MAX_WORKSPACE_FILE_BYTES)];
    let size = meta.len();
    let mime = file_header_mime_type(slice);
    let binary = slice.contains(&0)
        || mime.is_some_and(|m| {
            matches!(m, MIME_PDF | MIME_SQLITE | MIME_ZIP)
                || (m.starts_with("image/") && m != MIME_SVG)
        });
    if binary {
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "root": rname,
                "path": clean_rel,
                "size": size,
                "size_bytes": size,
                "binary": true,
                "mime": mime,
                "truncated": false,
                "content": "",
            }),
        );
    }
    let text = redact_text(&String::from_utf8_lossy(slice));
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "root": rname,
            "path": clean_rel,
            "size": size,
            "size_bytes": size,
            "binary": false,
            "mime": mime,
            "truncated": truncated,
            "content": text,
        }),
    )
}

fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut truncated = false;
    let mut buf = Vec::new();
    let mut chunk = [0u8; GIT_READ_CHUNK_BYTES];
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            return Ok((buf, truncated));
        }
        let take = n.min(max_bytes - buf.len());
        buf.extend_from_slice(&chunk[..take]);
        // Drain through EOF, even if the cap lands exactly between records.
        truncated |= take < n;
    }
}

#[cfg(test)]
pub(crate) fn run_git_bounded(root_dir: &Path, args: &[&str]) -> Option<(String, bool)> {
    capture_git(build_readonly_git_command(root_dir, args))
}

fn run_repo_git_bounded(
    git_dir: &Path,
    root_dir: &Path,
    drivers: &std::collections::BTreeSet<String>,
    args: &[&str],
) -> Option<(String, bool)> {
    let mut cmd = crate::worktrees::readonly_git_command(git_dir, root_dir);
    crate::worktrees::neutralize_filter_drivers(&mut cmd, drivers);
    cmd.stderr(Stdio::null())
        .arg("--no-replace-objects")
        .args(args);
    capture_git(cmd)
}

pub(super) fn capture_git(mut cmd: Command) -> Option<(String, bool)> {
    #[cfg(test)]
    super::CONTEXT_GIT_SPAWNS.with(|n| n.set(n.get() + 1));
    let mut child = fw_meters::ChildGuard::spawn_in_tree(&mut cmd).ok()?;
    let stdout_pipe = child.child_mut().stdout.take()?;
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let out = read_bounded(stdout_pipe, MAX_GIT_OUTPUT_BYTES);
        let _ = tx.send(out);
    });

    let deadline = Instant::now() + GIT_COMMAND_TIMEOUT;
    let status = loop {
        match child.try_wait_exited() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    child.terminate_tree();
                    return None;
                }
                thread::sleep(GIT_POLL_INTERVAL);
            }
            Err(_) => {
                child.terminate_tree();
                return None;
            }
        }
    };
    // Descendants may still own the output pipe after Git exits.
    child.terminate_tree();
    if !status.success() {
        return None;
    }
    let (bytes, truncated) = rx.recv_timeout(GIT_PIPE_JOIN_GRACE).ok()?.ok()?;
    Some((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

fn try_workspace_git_gix(
    git_dir: &Path,
    canonical_root: &Path,
    roots: &WorkspaceRoots,
    rname: &str,
) -> Option<Value> {
    let repo = fw_core::git_read::Repository::from_git_dir_with_worktree_all_untracked(
        git_dir,
        canonical_root,
    )?;
    let snap = repo.workspace_snapshot(
        MAX_GIT_OUTPUT_BYTES,
        MAX_GIT_LOG_ENTRIES,
        MAX_GIT_OUTPUT_BYTES,
        Instant::now() + GIT_COMMAND_TIMEOUT,
    )?;
    let branch = git_metadata::visible_path(roots, &snap.branch)
        .then(|| snap.branch.chars().take(MAX_BRANCH_LEN).collect::<String>());
    let status_body = std::str::from_utf8(&snap.status_z).ok()?;
    let (dirty, status_lines) = git_metadata::status(roots, status_body);
    let log_raw = std::str::from_utf8(&snap.log_z).ok()?;
    let log_lines = git_metadata::log_with_truncation(roots, log_raw, snap.log_truncated);
    Some(json!({
        "schema_version": SCHEMA_VERSION,
        "ok": true,
        "root": rname,
        "branch": branch,
        "dirty": (!snap.status_truncated).then_some(dirty),
        "ahead": snap.ahead,
        "behind": snap.behind,
        "status": status_lines,
        "log": log_lines,
    }))
}

fn workspace_git_fallback(
    git_dir: &Path,
    canonical_root: &Path,
    roots: &WorkspaceRoots,
    rname: &str,
    unavailable: &impl Fn() -> Response,
) -> Response {
    let mut drivers = std::collections::BTreeSet::new();
    match crate::worktrees::collect_filter_drivers(
        crate::worktrees::readonly_git_command(git_dir, canonical_root),
        &mut drivers,
        GIT_COMMAND_TIMEOUT,
    ) {
        Ok(()) => {}
        // Filters that cannot all be listed and disabled block the read.
        Err(
            crate::worktrees::WorktreeError::ForbiddenPath(_)
            | crate::worktrees::WorktreeError::LimitExceeded(_),
        ) => return error(403, "git_filter_blocked"),
        Err(_) => return unavailable(),
    }

    let Some((status_stdout, truncated)) = run_repo_git_bounded(
        git_dir,
        canonical_root,
        &drivers,
        // The flag overrides `.gitmodules` `ignore = none`: a submodule's own filters must not run.
        &["status", "--porcelain=v1", "-z", "--branch", "--untracked-files=all",
            "--ignore-submodules=all"],
    ) else {
        return unavailable();
    };

    let header = status_stdout.split_once('\0');
    let mut branch: Option<String> = None;
    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;
    let mut dirty: u32 = 0;
    let mut status_lines: Vec<String> = Vec::new();

    if let Some((first, body)) = header
        && let Some(hdr) = first.strip_prefix("## ")
    {
        let raw_branch = hdr.split("...").next().unwrap_or(hdr).trim();
        let cleaned = raw_branch
            .strip_prefix("No commits yet on ")
            .unwrap_or(raw_branch);
        if git_metadata::visible_path(roots, cleaned) {
            branch = Some(cleaned.chars().take(MAX_BRANCH_LEN).collect());
        }
        ahead = parse_bracket_count(hdr, "ahead ");
        behind = parse_bracket_count(hdr, "behind ");
        (dirty, status_lines) = git_metadata::status(roots, body);
    }

    let log_limit = MAX_GIT_LOG_ENTRIES.to_string();
    let log_lines = run_repo_git_bounded(git_dir, canonical_root, &drivers, &[
        "log", "--root", "-n", &log_limit, "-z", "--format=%x00%h %s", "--name-only",
        "--no-renames", "--no-notes", "--no-show-signature", "--no-ext-diff", "--no-textconv",
        "--diff-merges=first-parent",
    ])
    .map(|(out, _)| git_metadata::log(roots, &out))
    .unwrap_or_default();

    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "root": rname,
            "branch": branch,
            "dirty": (!truncated).then_some(dirty),
            "ahead": ahead,
            "behind": behind,
            "status": status_lines,
            "log": log_lines,
        }),
    )
}

pub(crate) fn respond_git(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    policy_dir: Option<&Path>,
) -> Response {
    let Some(roots) = roots else {
        return error(503, "workspace_unavailable");
    };
    let (raw_root, raw_rel) = match parse_query_params(head.query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    if !raw_rel.is_empty() {
        return error(400, "unexpected_path_param");
    }
    let Some((rname, root_dir)) = roots.resolve_root(&raw_root) else {
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "root": raw_root,
                "branch": null,
                "dirty": null,
                "ahead": null,
                "behind": null,
                "status": [],
                "log": [],
            }),
        );
    };
    // Git scans the full tree and can disclose denied names in status output.
    let Ok(policy) = crate::file_policy::load(policy_dir) else {
        return error(403, "file_policy_blocked");
    };
    if crate::file_policy::active(&policy) {
        return error(403, "file_policy_blocked");
    }
    if verify_dir_no_reparse(root_dir).is_err() {
        return error(403, "symlink_blocked");
    }
    let Ok(canonical_root) = fs::canonicalize(root_dir) else {
        return error(403, "symlink_blocked");
    };
    let unavailable = || {
        json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "root": rname,
                "branch": null,
                "dirty": null,
                "ahead": null,
                "behind": null,
                "status": [],
                "log": [],
            }),
        )
    };
    let git_dir = match crate::worktrees::validate_workspace_git_dir(
        &canonical_root,
        GIT_COMMAND_TIMEOUT,
    ) {
        Ok(Some(dir)) => dir,
        Ok(None) => return unavailable(),
        Err(crate::worktrees::WorktreeError::ForbiddenPath(_)) => {
            return error(403, "symlink_blocked");
        }
        Err(_) => return unavailable(),
    };
    if let Some(payload) = try_workspace_git_gix(&git_dir, &canonical_root, roots, rname) {
        return json_response(200, &payload);
    }
    workspace_git_fallback(&git_dir, &canonical_root, roots, rname, &unavailable)
}

fn parse_bracket_count(hdr: &str, needle: &str) -> u32 {
    let Some(idx) = hdr.find(needle) else {
        return 0;
    };
    let rest = &hdr[idx + needle.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().unwrap_or(0)
}
