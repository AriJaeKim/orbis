//! Opt-in cleanup of linked checkouts and Cargo output under explicit parent directories.
mod config;
mod rust_targets;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod hygiene_tests;
mod worktrees;

pub use config::Config;
use config::{check_entry, checked};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

pub const GIB: u64 = 1 << 30;
pub const DEFAULT_SWEEP_MAX_ENTRIES: usize = 150_000;
pub const DEFAULT_SWEEP_MAX_SECS: u64 = 30;
pub const WORKTREE_REMOVE_RESERVE_SECS: u64 = 15;
pub const WORKTREE_REMOVE_LIMIT_SECS: u64 = 30;

#[derive(Clone, Copy, Debug)]
pub struct SweepLimits {
    pub max_entries: usize,
    pub max_duration: Duration,
    pub worktree_remove_reserve: Duration,
    pub worktree_remove_limit: Duration,
}

impl Default for SweepLimits {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_SWEEP_MAX_ENTRIES,
            max_duration: Duration::from_secs(DEFAULT_SWEEP_MAX_SECS),
            worktree_remove_reserve: Duration::from_secs(WORKTREE_REMOVE_RESERVE_SECS),
            worktree_remove_limit: Duration::from_secs(WORKTREE_REMOVE_LIMIT_SECS),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    All,
    Worktrees,
    Targets,
}

#[derive(Default, Debug, Serialize)]
pub struct BuildHygieneReport {
    pub dry_run: bool,
    pub budget_exhausted: bool,
    pub before_free_bytes: Option<u64>,
    pub after_free_bytes: Option<u64>,
    pub reclaimed_bytes: u64,
    pub removed_worktrees: Vec<PathBuf>,
    pub removed_targets: Vec<PathBuf>,
    pub candidates: Vec<PathBuf>,
    pub skipped: Vec<Skipped>,
    pub partially_removed: Vec<Skipped>,
    pub child_cursors: BTreeMap<String, String>,
    #[serde(skip)]
    pub completed_roots: Vec<PathBuf>,
}

const RESUME_AT_PREFIX: &str = "/";

fn resume_at_cursor(name: &str) -> String {
    format!("{RESUME_AT_PREFIX}{name}")
}

fn should_skip_child(name: &str, cursor: &str) -> bool {
    if let Some(target) = cursor.strip_prefix(RESUME_AT_PREFIX) {
        name < target
    } else {
        name <= cursor
    }
}

#[derive(Debug, Serialize)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

fn reject(message: &'static str) -> io::Error {
    io::Error::other(message)
}

#[derive(Default)]
struct Inventory {
    bytes: u64,
    locks: Vec<fs::File>,
    cargo_marker: Option<PathBuf>,
    entries: Vec<(PathBuf, bool)>,
}

fn old_enough(meta: &fs::Metadata, minutes: u64) -> io::Result<()> {
    if SystemTime::now()
        .duration_since(meta.modified()?)
        .is_ok_and(|elapsed| elapsed >= Duration::from_secs(minutes * 60))
    {
        Ok(())
    } else {
        Err(reject("recent modification"))
    }
}

fn sibling(path: &Path, purpose: &str) -> io::Result<PathBuf> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    Ok(path.with_file_name(format!(
        ".orbis-{purpose}-{:032x}",
        u128::from_le_bytes(nonce)
    )))
}

// Charge entries when discovered, before growing the stack. One budget
// covers every root, both safety passes, Git commands and retirement.
struct Budget<'a> {
    left: Cell<usize>,
    deadline: Instant,
    worktree_remove_reserve: Duration,
    worktree_remove_limit: Duration,
    stopped: &'a dyn Fn() -> bool,
}

impl Budget<'_> {
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    fn exhausted(&self) -> bool {
        self.left.get() == 0 || Instant::now() >= self.deadline
    }

    fn check(&self) -> io::Result<()> {
        if self.exhausted() {
            return Err(reject("sweep budget exhausted"));
        }
        if (self.stopped)() {
            return Err(reject("stopped"));
        }
        Ok(())
    }

    fn charge(&self, n: usize) -> io::Result<()> {
        let left = self.left.get();
        self.left.set(left.saturating_sub(n));
        if self.exhausted() || left / 128 != self.left.get() / 128 {
            self.check()?;
        }
        Ok(())
    }
}

fn inspect(
    path: &Path,
    minutes: u64,
    target: bool,
    excluded_dirs: &[String],
    budget: &Budget<'_>,
) -> io::Result<Inventory> {
    let mut inventory = Inventory::default();
    let mut pending = vec![(path.to_owned(), 0)];
    checked(path, excluded_dirs)?;
    while let Some((item, depth)) = pending.pop() {
        if depth > 64 {
            return Err(reject("inventory depth exceeded"));
        }
        if budget.exhausted() {
            return Err(reject("sweep budget exhausted"));
        }
        let meta = fs::symlink_metadata(&item)?;
        check_entry(&item, &meta, excluded_dirs)?;
        old_enough(&meta, minutes)?;
        let name = item.file_name().ok_or_else(|| reject("missing name"))?;
        if item != path
            && name.eq_ignore_ascii_case(".git")
            && (target || item != path.join(".git"))
        {
            return Err(reject("nested repository"));
        }
        if meta.is_dir() {
            let _pin = crate::storage::VerifiedDir::strict(&item)?;
            for entry in fs::read_dir(&item)? {
                budget.charge(1)?;
                pending.push((entry?.path(), depth + 1));
            }
        } else {
            #[cfg(windows)]
            rust_targets::probe_image(&item)?;
            inventory.bytes = inventory.bytes.saturating_add(meta.len());
            if name.eq_ignore_ascii_case(".cargo-lock")
                || name.eq_ignore_ascii_case(".cargo-build-lock")
                || name.eq_ignore_ascii_case(".cargo-artifact-lock")
            {
                if inventory.locks.len() >= 128 {
                    return Err(reject("too many Cargo locks"));
                }
                inventory.locks.push(rust_targets::claim(&item)?);
                inventory.cargo_marker = Some(item.clone());
            } else if name == ".rustc_info.json" && item.parent() == Some(path) {
                inventory.cargo_marker = Some(item.clone());
            }
        }
        if target {
            inventory.entries.push((item, meta.is_dir()));
        }
    }
    Ok(inventory)
}

impl BuildHygieneReport {
    fn skip(&mut self, path: &Path, error: io::Error) {
        self.skipped.push(Skipped {
            path: path.into(),
            reason: error.to_string(),
        });
    }
    fn partial(&mut self, path: &Path, error: io::Error) {
        self.partially_removed.push(Skipped {
            path: path.into(),
            reason: error.to_string(),
        });
    }
    fn record(&mut self, path: &Path, bytes: u64, target: bool) {
        if self.dry_run {
            self.candidates.push(path.into());
            return;
        }
        self.reclaimed_bytes = self.reclaimed_bytes.saturating_add(bytes);
        if target {
            self.removed_targets.push(path.into());
        } else {
            self.removed_worktrees.push(path.into());
        }
    }
}

/// The disk probe is per volume. The headline reading is the lowest available
/// space across roots. An unknown reading never enables the shorter age limit.
pub fn sweep<P>(
    config: &Config,
    scope: Scope,
    dry_run: bool,
    free: impl Fn(&Path) -> Option<u64>,
    stopped: impl Fn() -> bool,
    reserve: impl Fn(&Path) -> Option<P>,
) -> io::Result<BuildHygieneReport> {
    sweep_with_options(
        config,
        scope,
        dry_run,
        &BTreeMap::new(),
        SweepLimits::default(),
        free,
        stopped,
        reserve,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "public entry point also called by fw-daemon; each argument is an independent input"
)]
pub fn sweep_with_options<P>(
    config: &Config,
    scope: Scope,
    dry_run: bool,
    cursors: &BTreeMap<String, String>,
    limits: SweepLimits,
    free: impl Fn(&Path) -> Option<u64>,
    stopped: impl Fn() -> bool,
    reserve: impl Fn(&Path) -> Option<P>,
) -> io::Result<BuildHygieneReport> {
    let budget = Budget {
        left: Cell::new(limits.max_entries),
        deadline: Instant::now() + limits.max_duration,
        worktree_remove_reserve: limits.worktree_remove_reserve,
        worktree_remove_limit: limits.worktree_remove_limit,
        stopped: &stopped,
    };
    #[cfg(not(test))]
    config.validate()?;
    #[cfg(test)]
    config.validate_with_floor(0)?;
    if !dry_run && !config.enabled {
        return Err(reject("disabled"));
    }
    let minimum = || config.roots.iter().filter_map(|p| free(p)).min();
    let mut report = BuildHygieneReport {
        dry_run,
        before_free_bytes: minimum(),
        ..Default::default()
    };
    let mut next_cursors = cursors.clone();
    let mut processed_any_child = false;
    'roots: for root in &config.roots {
        if let Err(e) = budget.check() {
            report.skip(root, e);
            break;
        }
        let root_key = root.to_string_lossy().into_owned();
        let age = if config.under_pressure(free(root)) {
            config.low_disk_target_min_age_minutes
        } else {
            config.target_min_age_minutes
        };
        let entries = match fs::read_dir(root) {
            Ok(items) => items,
            Err(error) => {
                report.skip(root, error);
                report.completed_roots.push(root.clone());
                continue;
            }
        };
        let mut children = Vec::new();
        for entry in entries {
            if let Err(e) = budget.charge(1).and_then(|_| budget.check()) {
                report.skip(root, e);
                break 'roots;
            }
            match entry {
                Ok(entry) => {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    children.push((name, entry.path()));
                }
                Err(error) => report.skip(root, error),
            }
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));
        let resume_cursor = next_cursors.get(&root_key).cloned();
        let mut last_started: Option<String> = None;
        let mut first_reserve_skipped: Option<String> = None;
        let mut resume_at_exhausted: Option<String> = None;
        let mut completed_root = true;
        for (name, path) in children {
            if resume_cursor
                .as_deref()
                .is_some_and(|cursor| should_skip_child(name.as_str(), cursor))
            {
                continue;
            }
            if let Err(e) = budget.check() {
                report.skip(root, e);
                completed_root = false;
                break;
            }
            match checked(&path, &config.excluded_dirs) {
                Ok(meta) if !meta.is_dir() => continue,
                Err(error) => {
                    report.skip(&path, error);
                    continue;
                }
                _ => (),
            }
            if !dry_run
                && scope == Scope::Worktrees
                && budget.remaining() < budget.worktree_remove_reserve
            {
                report.budget_exhausted = true;
                report.skip(&path, reject(worktrees::INSUFFICIENT_WORKTREE_RESERVE));
                first_reserve_skipped.get_or_insert_with(|| resume_at_cursor(&name));
                completed_root = false;
                break;
            }
            // The permit covers target cleanup too, including the final Git
            // inspection and unregister operation for an all-scope sweep.
            let Some(_permit) = reserve(&path) else {
                report.skip(&path, reject("worktree reserved"));
                continue;
            };
            last_started = Some(name.clone());
            if scope != Scope::Worktrees {
                rust_targets::clean_old_rust_targets(
                    &path,
                    age,
                    &config.excluded_dirs,
                    &budget,
                    &mut report,
                );
            }
            if scope != Scope::Targets && !budget.exhausted() && first_reserve_skipped.is_none() {
                match worktrees::clean_old_worktrees(
                    &path,
                    config.worktree_min_age_minutes,
                    &config.excluded_dirs,
                    &budget,
                    &mut report,
                ) {
                    Ok(worktrees::WorktreeClean::Done) => (),
                    Ok(worktrees::WorktreeClean::DeferredForReserve) => {
                        first_reserve_skipped = Some(if processed_any_child {
                            resume_at_cursor(&name)
                        } else {
                            // A fresh sweep already tried this child. Give the next one a turn.
                            name.clone()
                        });
                        completed_root = false;
                    }
                    Err(error) => report.skip(&path, error),
                }
            }
            if budget.exhausted() || (budget.stopped)() {
                if processed_any_child || (budget.stopped)() {
                    resume_at_exhausted = Some(resume_at_cursor(&name));
                }
                completed_root = false;
                break;
            }
            processed_any_child = true;
        }
        if completed_root {
            next_cursors.remove(&root_key);
            report.completed_roots.push(root.clone());
        } else {
            if let Some(cursor) = first_reserve_skipped.or(resume_at_exhausted).or(last_started) {
                next_cursors.insert(root_key, cursor);
            }
            break 'roots;
        }
    }
    report.budget_exhausted |= budget.exhausted();
    report.child_cursors = next_cursors;
    report.after_free_bytes = minimum();
    Ok(report)
}
