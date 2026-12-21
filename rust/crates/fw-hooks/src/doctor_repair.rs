//! Plan managed hook rewrites and apply them per file with reversible backups.
#![forbid(unsafe_code)]

use crate::core_compat::storage::open_verified_dir_nofollow;
use crate::doctor::{self, classify, HookFile, Issue};
pub use fw_contract::hook_health::{RepairChange, RepairError, RepairReport, Unrepairable};
use std::io;
use std::path::Path;

const MAX_STAMP_LEN: usize = 32;

/// Plan, and with `apply` perform, the repair of every file in `files`.
///
/// `stamp` names the backups (`<file>.bak-<stamp>`) and must be 1–32 ASCII
/// alphanumerics or `-`. Files that fail to parse are skipped (they show as
/// `broken` with an `error` in the health report).
pub fn repair_hooks(
    files: &[HookFile],
    skill_dir: &Path,
    home: Option<&Path>,
    apply: bool,
    stamp: &str,
) -> io::Result<RepairReport> {
    if stamp.is_empty() || stamp.len() > MAX_STAMP_LEN || !stamp.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid backup stamp"));
    }
    let (mut changes, mut unrepairable, mut backups, mut errors) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut files_changed = 0;
    for file in files {
        let shown = file.path.display().to_string();
        let (mut doc, original) = match doctor::snapshot(file) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => continue,
            Err(error) => {
                errors.push(RepairError { file: shown, error });
                continue;
            }
        };
        let start = changes.len();
        doctor::for_each_command(&mut doc, file.client, &mut |loc, command| {
            // Work backwards so earlier spans remain valid after a longer replacement.
            for token in doctor::paths::tokens(command, home).into_iter().rev() {
                let mut issues = classify(&token.path, skill_dir);
                issues.retain(|i| *i != Issue::OutsideCanonical);
                if issues.is_empty() {
                    continue;
                }
                match token.replacement(command, skill_dir) {
                    Err(reason) => unrepairable.push(Unrepairable {
                        client: file.client.name(),
                        file: shown.clone(),
                        loc: loc.clone(),
                        path: token.path.display().to_string(),
                        issues,
                        reason,
                    }),
                    Ok(to) => {
                        let from = command[token.span.clone()].to_owned();
                        command.replace_range(token.span, &to);
                        changes.push(RepairChange {
                            client: file.client.name(),
                            file: shown.clone(),
                            loc: loc.clone(),
                            from,
                            to,
                        });
                    }
                }
            }
        });
        if start == changes.len() {
            continue;
        }
        let result = serialize(&original, &doc).and_then(|bytes| {
            if apply {
                backups.push(commit(&file.path, &original, &bytes, stamp)?);
            }
            Ok(())
        });
        if let Err(e) = result {
            changes.truncate(start);
            errors.push(RepairError {
                file: shown,
                error: e.to_string(),
            });
            continue;
        }
        files_changed += 1;
    }
    Ok(RepairReport {
        applied: apply,
        changes,
        unrepairable,
        backups,
        errors,
        files_changed,
        health: doctor::inspect(files, skill_dir, home),
    })
}

fn current(path: &Path) -> io::Result<Vec<u8>> {
    doctor::read_bytes(path)
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("configuration disappeared"))
}

fn serialize(original: &[u8], doc: &serde_json::Value) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if original.starts_with(b"\xef\xbb\xbf") {
        bytes.extend_from_slice(b"\xef\xbb\xbf");
    }
    serde_json::to_writer_pretty(&mut bytes, doc)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > doctor::MAX_HOOK_FILE_BYTES {
        return Err(io::Error::other("repaired file too large"));
    }
    Ok(bytes)
}

fn commit(path: &Path, original: &[u8], bytes: &[u8], stamp: &str) -> io::Result<String> {
    if current(path)? != original {
        return Err(io::Error::other("configuration changed since inspection"));
    }
    let parent = path.parent().ok_or_else(|| io::Error::other("missing parent"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("invalid name"))?;
    if !doctor::safe_path(parent) {
        return Err(io::Error::other("unsafe configuration directory"));
    }
    let dir = open_verified_dir_nofollow(parent)?;
    for n in 0..100 {
        let suffix = if n == 0 { String::new() } else { format!("-{n}") };
        let backup = format!("{name}.bak-{stamp}{suffix}");
        match dir.backup_and_replace(path, &backup, original, bytes, || current(path)) {
            Ok(()) => return Ok(parent.join(backup).display().to_string()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("backup names exhausted"))
}
