//! Live workspace projections: git worktrees, redacted collab tail, and installed skills.
use super::helpers::{
    KIB_BYTES, default_home_dir, has_parent_dir, system_time_to_rfc3339, truncate_chars,
};
use crate::storage::{
    is_reparse_or_symlink, read as storage_read, regular_exists_no_follow, verify_dir_no_reparse,
    verify_parent_no_reparse,
};
use fw_core::secrets::redact_string;
use fw_core::skills_guard::{SkillGuardVerdict, SkillTrustTier, scan_skill};
use fw_core::skills_validator::{SkillValidationIssue, validate_skill};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAX_LIVE_WORKTREES: usize = 25;
const MAX_WORKTREE_SCAN_ENTRIES: usize = 256;
const MAX_WORKTREE_GITDIR_BYTES: usize = 4 * KIB_BYTES;
const MAX_LIVE_COLLAB_ENTRIES: usize = 20;
const MAX_COLLAB_TAIL_BYTES: usize = 128 * KIB_BYTES;
/// Maximum size in bytes read for each installed `<dir>/*/SKILL.md` (16 KiB).
pub const MAX_SKILL_MD_BYTES: usize = 16 * KIB_BYTES;
/// Maximum number of deduplicated installed skills returned in `/v1/live`.
pub const MAX_INSTALLED_SKILLS: usize = 100;
pub(crate) const MAX_SKILL_DIR_SCAN_ENTRIES: usize = 512;

fn extract_gitdir_repo_name(git_file: &Path) -> Option<String> {
    if !regular_exists_no_follow(git_file).ok()? {
        return None;
    }
    let bytes = storage_read(git_file, MAX_WORKTREE_GITDIR_BYTES).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let line = text.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))?;
    let gitdir = Path::new(line.trim());
    let comps: Vec<String> = gitdir
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    for (idx, part) in comps.iter().enumerate() {
        if part == ".git" && idx > 0 {
            return Some(redact_string(&comps[idx - 1]));
        }
    }
    None
}

pub(super) fn default_worktree_roots(fw_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = default_home_dir() {
        roots.push(home.join("neon-wt"));
    }
    if let Some(fdir) = fw_dir {
        roots.push(fdir.join("worktrees"));
    }
    // Either conventional location may be absent. Keep inaccessible roots to report errors.
    roots.retain(|root| !matches!(root.try_exists(), Ok(false)));
    roots
}

pub(super) fn build_live_worktrees(roots: &[PathBuf]) -> Value {
    struct WtEntry {
        name: String,
        path: String,
        repo: Option<String>,
        modified_at: Option<String>,
        modified_secs: u64,
    }
    let mut collected = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();

    let mut ok = !roots.is_empty();
    for root in roots {
        if root.as_os_str().is_empty() || has_parent_dir(root) {
            ok = false;
            continue;
        }
        if verify_dir_no_reparse(root).is_err() {
            ok = false;
            continue;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            ok = false;
            continue;
        };
        for (index, entry) in entries.enumerate() {
            if index == MAX_WORKTREE_SCAN_ENTRIES {
                ok = false;
                break;
            }
            let Ok(entry) = entry else {
                ok = false;
                continue;
            };
            let path = entry.path();
            let Some(name_str) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if name_str.is_empty() || name_str.starts_with('.') {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                ok = false;
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            if verify_dir_no_reparse(&path).is_err() {
                ok = false;
                continue;
            }
            let git_marker = path.join(".git");
            if let Err(err) = std::fs::symlink_metadata(&git_marker) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    ok = false;
                }
                continue;
            }
            let norm_key = path.to_string_lossy().into_owned();
            if !seen_paths.insert(norm_key.clone()) {
                continue;
            }
            let repo = extract_gitdir_repo_name(&git_marker);
            let mtime = meta.modified().ok();
            let modified_secs = mtime
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            collected.push(WtEntry {
                name: truncate_chars(&redact_string(name_str), 96),
                path: redact_string(&norm_key),
                repo,
                modified_at: mtime.and_then(system_time_to_rfc3339),
                modified_secs,
            });
        }
    }

    collected.sort_by(|a, b| {
        b.modified_secs
            .cmp(&a.modified_secs)
            .then_with(|| a.name.cmp(&b.name))
    });
    let total_count = collected.len();
    let items: Vec<Value> = collected
        .into_iter()
        .take(MAX_LIVE_WORKTREES)
        .map(|wt| {
            json!({
                "name": wt.name,
                "path": wt.path,
                "repo": wt.repo,
                "modified_at": wt.modified_at,
            })
        })
        .collect();

    json!({
        "ok": ok,
        "total_count": total_count,
        "shown_count": items.len(),
        "items": items,
    })
}

fn resolve_collab_md_path(
    explicit: Option<&Path>,
    skill_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit {
        candidates.push(p.to_path_buf());
    } else {
        if let Some(sdir) = skill_dir {
            candidates.push(sdir.join("collab.md"));
            if let Some(p1) = sdir.parent() {
                candidates.push(p1.join("collab.md"));
                if let Some(p2) = p1.parent() {
                    candidates.push(p2.join("collab.md"));
                }
            }
        }
        if let Some(home) = default_home_dir() {
            candidates.push(home.join("Documents").join("collab.md"));
        }
    }
    for cand in candidates {
        if cand.as_os_str().is_empty() || has_parent_dir(&cand) {
            continue;
        }
        if verify_parent_no_reparse(&cand).is_err() {
            continue;
        }
        if regular_exists_no_follow(&cand).unwrap_or(false) {
            return Some(cand);
        }
    }
    None
}

fn parse_collab_header(line: &str) -> Option<(String, String, String, String)> {
    let rest = line.strip_prefix("### [")?;
    let close_idx = rest.find(']')?;
    let agent = rest[..close_idx].trim();
    if agent.is_empty() {
        return None;
    }
    let after_agent = rest[close_idx + 1..].trim();
    let (timestamp, meta_part) = if let Some((ts, r)) = after_agent.split_once(" \u{00b7} ") {
        (ts.trim(), r.trim())
    } else if let Some((ts, r)) = after_agent.split_once(" \u{00c2}\u{00b7} ") {
        (ts.trim(), r.trim())
    } else {
        (after_agent, "")
    };
    let (entry_type, summary) = if let Some((t, s)) = meta_part.split_once(" \u{2014} ") {
        (t.trim(), s.trim())
    } else if let Some((t, s)) = meta_part.split_once(" \u{00e2}\u{20ac}\u{201d} ") {
        (t.trim(), s.trim())
    } else if let Some((t, s)) = meta_part.split_once(" -- ") {
        (t.trim(), s.trim())
    } else if let Some((t, s)) = meta_part.split_once(" - ") {
        (t.trim(), s.trim())
    } else {
        (meta_part, "")
    };
    Some((
        truncate_chars(&redact_string(timestamp), 48),
        truncate_chars(&redact_string(agent), 32),
        truncate_chars(&redact_string(entry_type), 32),
        truncate_chars(&redact_string(summary), 240),
    ))
}

pub(super) fn read_live_collab(
    explicit: Option<&Path>,
    skill_dir: Option<&Path>,
) -> Value {
    let Some(path) = resolve_collab_md_path(explicit, skill_dir) else {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    };
    let Ok(mut file) = std::fs::File::open(&path) else {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    };
    let Ok(meta) = file.metadata() else {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    };
    let len = meta.len();
    let seeked = len > MAX_COLLAB_TAIL_BYTES as u64;
    if seeked && file.seek(SeekFrom::End(-(MAX_COLLAB_TAIL_BYTES as i64))).is_err() {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    }
    let mut buf = Vec::new();
    if (&mut file)
        .take((MAX_COLLAB_TAIL_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return json!({
            "available": false,
            "count": 0,
            "items": [],
        });
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if seeked {
        let _ = lines.next();
    }

    struct Entry {
        timestamp: String,
        agent: String,
        entry_type: String,
        summary: String,
    }
    let mut entries: Vec<Entry> = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if let Some((timestamp, agent, entry_type, summary)) = parse_collab_header(trimmed) {
            entries.push(Entry {
                timestamp,
                agent,
                entry_type,
                summary,
            });
        } else if !trimmed.is_empty()
            && !trimmed.starts_with("<!--")
            && let Some(last) = entries.last_mut()
            && last.summary.is_empty()
        {
            last.summary = truncate_chars(&redact_string(trimmed), 240);
        }
    }

    if entries.len() > MAX_LIVE_COLLAB_ENTRIES {
        let start = entries.len() - MAX_LIVE_COLLAB_ENTRIES;
        entries.drain(..start);
    }
    let items: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            json!({
                "timestamp": e.timestamp,
                "agent": e.agent,
                "type": e.entry_type,
                "summary": e.summary,
            })
        })
        .collect();

    json!({
        "available": true,
        "count": items.len(),
        "items": items,
    })
}

/// Extract `(name, description, is_legacy_heading)` using the canonical frontmatter
/// validator so discovery and pre-save folder indexing agree on valid skills.
pub(crate) fn validated_skill_metadata(
    bytes: &[u8],
    folder: &OsStr,
) -> Option<(String, String, bool)> {
    let validation = validate_skill(bytes, None);
    if let Some(metadata) = validation.metadata {
        return Some((metadata.name, metadata.description, false));
    }
    if validation.issues == [SkillValidationIssue::MissingFrontmatter] {
        // Preserve heading-only legacy entries, never reinterpret broken YAML as a title.
        let text = std::str::from_utf8(bytes)
            .ok()?
            .trim_start_matches('\u{feff}');
        let title = text.trim_start().lines().next()?.strip_prefix('#')?;
        return Some((
            folder.to_str()?.to_owned(),
            title.trim_start_matches('#').trim().to_owned(),
            true,
        ));
    }
    None
}

fn installed_skill(bytes: &[u8], folder: &OsStr) -> Option<(String, Value)> {
    // Installed directories may be aliases. Use the validated name for deduplication.
    let (name, desc, legacy) = validated_skill_metadata(bytes, folder)?;
    let report = scan_skill(bytes, SkillTrustTier::TrustedLocal);
    if !report.is_complete() || report.verdict == SkillGuardVerdict::Block {
        return None;
    }
    let strip_hidden = |s: &str| -> String {
        s.chars()
            .filter(|&ch| fw_core::threat_patterns::hidden_unicode_rule(ch).is_none())
            .collect()
    };
    let name = truncate_chars(&redact_string(strip_hidden(name.trim()).trim()), 120);
    if name.is_empty() {
        return None;
    }
    let desc = truncate_chars(&redact_string(strip_hidden(desc.trim()).trim()), 500);
    let mut item = json!({ "name": name, "desc": desc });
    if legacy {
        item["validation"] = json!("missing_frontmatter");
    }
    if report.verdict == SkillGuardVerdict::Warn {
        item["guard"] = json!("warn");
    }
    Some((name, item))
}

/// Fail-closed scanner for installed `<dir>/*/SKILL.md` entries across `dirs`:
/// rejects symlinks/reparse points, caps each `SKILL.md` read at 16 KiB, caps total
/// results at 100 deduplicated entries sorted by skill `name`, and returns `{ name, desc }`
/// with optional validation and guard warnings. Invalid or blocked files are omitted.
#[must_use]
pub fn scan_installed_skills(dirs: &[PathBuf]) -> Vec<Value> {
    discover(dirs).into_iter().take(MAX_INSTALLED_SKILLS).map(|s| s.item).collect()
}

pub(crate) struct InstalledSkill {
    pub item: Value,
    pub folder: PathBuf,
}

pub(crate) fn discover(dirs: &[PathBuf]) -> Vec<InstalledSkill> {
    let mut skills = BTreeMap::new();
    for dir in dirs {
        if dir.as_os_str().is_empty() || has_parent_dir(dir) {
            continue;
        }
        let Ok(dir) = std::path::absolute(dir) else { continue };
        if crate::storage::verify_local_path(&dir, false).is_err()
            || verify_dir_no_reparse(&dir).is_err()
        {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = Vec::new();
        // Never let read_dir order select a random subset or duplicate winner.
        let Ok(entries) = entries
            .take(MAX_SKILL_DIR_SCAN_ENTRIES + 1)
            .collect::<std::io::Result<Vec<_>>>()
        else {
            continue;
        };
        if entries.len() > MAX_SKILL_DIR_SCAN_ENTRIES {
            continue;
        }
        for entry in entries {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            subdirs.push(entry.path());
        }
        subdirs.sort();
        for sub_dir in subdirs {
            if let Ok(meta) = std::fs::symlink_metadata(&sub_dir)
                && (is_reparse_or_symlink(&meta) || !meta.is_dir())
            {
                continue;
            }
            if verify_dir_no_reparse(&sub_dir).is_err() {
                continue;
            }
            let skill_md = sub_dir.join("SKILL.md");
            if !matches!(regular_exists_no_follow(&skill_md), Ok(true)) {
                continue;
            }
            let Ok(bytes) = crate::t3_provider::open_source(&skill_md)
                .and_then(|file| crate::storage::read_bounded(file, MAX_SKILL_MD_BYTES))
            else {
                continue;
            };
            if let Some(folder) = sub_dir.file_name()
                && let Some((name, item)) = installed_skill(&bytes, folder)
            {
                skills
                    .entry(name.to_ascii_lowercase())
                    .or_insert(InstalledSkill {
                        item,
                        folder: sub_dir,
                    });
            }
        }
    }
    skills.into_values().collect()
}
