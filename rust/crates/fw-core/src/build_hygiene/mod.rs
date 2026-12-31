//! Opt-in cleanup of linked checkouts and Cargo output under explicit parent directories.
mod config;
mod rust_targets;
#[cfg(test)]
mod tests;
mod worktrees;

pub use config::Config;
use config::{check_entry, checked};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

pub const GIB: u64 = 1 << 30;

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
    stopped: &'a dyn Fn() -> bool,
}

impl Budget<'_> {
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
    let budget = Budget {
        left: Cell::new(150_000),
        deadline: Instant::now() + Duration::from_secs(30),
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
    'roots: for root in &config.roots {
        if let Err(e) = budget.check() {
            report.skip(root, e);
            break;
        }
        let age = if config.under_pressure(free(root)) {
            config.low_disk_target_min_age_minutes
        } else {
            config.target_min_age_minutes
        };
        let entries = match fs::read_dir(root) {
            Ok(items) => items,
            Err(error) => {
                report.skip(root, error);
                continue;
            }
        };
        for entry in entries {
            if let Err(e) = budget.charge(1).and_then(|_| budget.check()) {
                report.skip(root, e);
                break 'roots;
            }
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(error) => {
                    report.skip(root, error);
                    continue;
                }
            };
            match checked(&path, &config.excluded_dirs) {
                Ok(meta) if !meta.is_dir() => continue,
                Err(error) => {
                    report.skip(&path, error);
                    continue;
                }
                _ => (),
            }
            // The permit covers target cleanup too, including the final Git
            // inspection and unregister operation for an all-scope sweep.
            let Some(_permit) = reserve(&path) else {
                report.skip(&path, reject("worktree reserved"));
                continue;
            };
            if scope != Scope::Worktrees {
                rust_targets::clean_old_rust_targets(
                    &path,
                    age,
                    &config.excluded_dirs,
                    &budget,
                    &mut report,
                );
            }
            if scope != Scope::Targets
                && let Err(error) = worktrees::clean_old_worktrees(
                    &path,
                    config.worktree_min_age_minutes,
                    &config.excluded_dirs,
                    &budget,
                    &mut report,
                )
            {
                report.skip(&path, error);
            }
        }
    }
    report.budget_exhausted = budget.exhausted();
    report.after_free_bytes = minimum();
    Ok(report)
}
