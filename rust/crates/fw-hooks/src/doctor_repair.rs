//! Safe, reversible repair of dead or ephemeral hook targets.
//!
//! [`repair_hooks`] rewrites only the path text of commands whose target is `missing`
//! or inside an ephemeral worktree, and only when a durable copy exists under
//! `<skill>/hooks/` (or `<skill>/bin/fw-hook-shim[.exe]` for the shim). Every other
//! key, hook and command in the file is kept. Before an apply it copies each file it
//! changes to `<file>.bak-<stamp>` and then replaces the file atomically. A dry run
//! reports the same plan and writes nothing.
#![forbid(unsafe_code)]

use crate::core_compat::storage::atomic_write_bytes;
use crate::doctor::{self, canonical_target, classify, command_paths, CommandLoc, HealthReport, HookFile, Issue};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// Atomic replace attempts on transient Windows sharing conflicts.
const REPLACE_RETRIES: usize = 5;
/// Base back-off between replace attempts, in milliseconds.
const REPLACE_RETRY_BASE_MS: u64 = 20;
/// Longest accepted backup stamp.
const MAX_STAMP_LEN: usize = 32;
/// Characters that would break a rewritten path out of its command token.
const UNSAFE_TARGET_CHARS: &str = "\"'`$%!";

/// One planned or applied path rewrite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepairChange {
    pub client: &'static str,
    pub file: String,
    #[serde(flatten)]
    pub loc: CommandLoc,
    pub from: String,
    pub to: String,
}

/// A finding repair cannot fix, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unrepairable {
    pub client: &'static str,
    pub file: String,
    #[serde(flatten)]
    pub loc: CommandLoc,
    pub path: String,
    pub issues: Vec<Issue>,
    pub reason: &'static str,
}

/// Result of a dry run or apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepairReport {
    pub applied: bool,
    pub changes: Vec<RepairChange>,
    pub unrepairable: Vec<Unrepairable>,
    /// Backup copies written before each changed file was replaced.
    pub backups: Vec<String>,
    pub files_changed: usize,
    /// Health after the repair (dry run: unchanged current health).
    pub health: HealthReport,
}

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
    if stamp.is_empty() || stamp.len() > MAX_STAMP_LEN || !stamp.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid backup stamp"));
    }
    let hooks_dir = crate::registry::canonical_hooks_dir(skill_dir);
    let (mut changes, mut unrepairable, mut backups, mut files_changed) = (Vec::new(), Vec::new(), Vec::new(), 0);
    for file in files {
        let Ok(Some(mut doc)) = doctor::read_hook_file(&file.path) else { continue };
        let shown = file.path.display().to_string();
        let mut changed = false;
        doctor::for_each_command(&mut doc, file.client, &mut |loc, command| {
            // Plan per distinct path text: one rewrite fixes every issue it carries.
            let mut plan: BTreeMap<String, (PathBuf, Vec<Issue>)> = BTreeMap::new();
            for (raw, path) in command_paths(command, home) {
                let issues: Vec<Issue> = classify(&path, &hooks_dir)
                    .into_iter()
                    .filter(|i| *i != Issue::OutsideCanonical)
                    .collect();
                if !issues.is_empty() {
                    plan.insert(raw, (path, issues));
                }
            }
            for (raw, (path, issues)) in plan {
                let skip = |reason| Unrepairable {
                    client: file.client.name(),
                    file: shown.clone(),
                    loc: loc.clone(),
                    path: path.display().to_string(),
                    issues: issues.clone(),
                    reason,
                };
                let Some(target) = canonical_target(&path, skill_dir) else {
                    unrepairable.push(skip("no_canonical_copy"));
                    continue;
                };
                let Some(text) = target_text(&raw, &target, command) else {
                    unrepairable.push(skip("unsafe_canonical_path"));
                    continue;
                };
                *command = command.replace(&raw, &text);
                changed = true;
                changes.push(RepairChange {
                    client: file.client.name(),
                    file: shown.clone(),
                    loc: loc.clone(),
                    from: raw,
                    to: text,
                });
            }
        });
        if !changed {
            continue;
        }
        files_changed += 1;
        if apply {
            let mut bytes = serde_json::to_vec_pretty(&doc).map_err(io::Error::other)?;
            bytes.push(b'\n');
            backups.push(backup(&file.path, stamp)?.display().to_string());
            atomic_write_bytes(&file.path, &bytes, true, REPLACE_RETRIES, REPLACE_RETRY_BASE_MS)?;
        }
    }
    Ok(RepairReport {
        applied: apply,
        changes,
        unrepairable,
        backups,
        files_changed,
        health: doctor::inspect(files, skill_dir, home),
    })
}

/// Replacement text in the original path's separator style; `None` when the target
/// would not stay one token in `command`.
fn target_text(raw: &str, target: &Path, command: &str) -> Option<String> {
    let mut text = target.to_str()?.to_owned();
    if raw.contains('/') && !raw.contains('\\') {
        text = text.replace('\\', "/");
    }
    let quoted = command.contains(&format!("\"{raw}\"")) || command.contains(&format!("'{raw}'"));
    let unsafe_char = text.chars().any(|c| c.is_control() || UNSAFE_TARGET_CHARS.contains(c));
    (command.contains(raw) && !unsafe_char && (quoted || !text.chars().any(char::is_whitespace))).then_some(text)
}

/// Copy `path` to a new `<path>.bak-<stamp>[-n]` without overwriting an older backup.
fn backup(path: &Path, stamp: &str) -> io::Result<PathBuf> {
    let bytes = std::fs::read(path)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing file name"))?;
    for n in 0..100 {
        let suffix = if n == 0 { String::new() } else { format!("-{n}") };
        let target = path.with_file_name(format!("{name}.bak-{stamp}{suffix}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(mut out) => {
                io::Write::write_all(&mut out, &bytes)?;
                out.sync_all()?;
                return Ok(target);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "backup names exhausted"))
}
