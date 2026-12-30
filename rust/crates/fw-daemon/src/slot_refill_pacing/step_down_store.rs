//! Saves the ladder's bands in the daemon state directory across restarts.
//!
//! Daemons can share that directory. Each reads, changes and writes the file under one
//! file lock, so the file, not a daemon's memory, is the current ladder.
use super::{Band, Bands, Ladder};
use crate::dispatch_eval::ProviderKind;
use chrono::{DateTime, Utc};
use fw_core::daemon_fs;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

pub(super) const FILE_NAME: &str = "step_down_ladder.json";
const FORMAT_VERSION: u32 = 1;
/// Far above one record per provider, so a larger file is not ours.
pub(super) const MAX_FILE_BYTES: usize = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    /// Latest transitions, including releases to Normal, by canonical name.
    providers: BTreeMap<String, Bands>,
}

/// The ladder and the file it came from. `path` is `None` outside a running daemon.
#[derive(Debug, Default)]
pub(super) struct Slot {
    pub(super) path: Option<PathBuf>,
    ladder: Ladder,
    /// Providers whose bands here are not in the file yet.
    unsaved: BTreeSet<&'static str>,
    /// The last logged problem, so a lasting one is not logged at every reading.
    warned: Option<String>,
    // Only disabled queries may reuse an unchanged snapshot.
    snapshot: Option<(std::time::SystemTime, u64)>,
    #[cfg(test)]
    pub(super) fail_read: bool,
}

impl Slot {
    #[cfg(not(test))]
    const fn new() -> Self {
        Self {
            path: None,
            ladder: Ladder(BTreeMap::new()),
            unsaved: BTreeSet::new(),
            warned: None,
            snapshot: None,
        }
    }

    pub(super) fn forget_disabled(
        &mut self,
        path: Option<PathBuf>,
        now: DateTime<Utc>,
        providers: impl IntoIterator<Item = ProviderKind> + Clone,
    ) {
        let current = self.path == path;
        let needs_release = |kind: ProviderKind| {
            current
                && (self.unsaved.contains(kind.as_str())
                    || self
                        .ladder
                        .0
                        .get(kind.as_str())
                        .is_some_and(|b| b.active() != Band::Normal))
        };
        if !providers.clone().into_iter().any(needs_release) {
            match path.as_deref().map(snapshot) {
                None => return,
                Some(Err(e)) if e.kind() == io::ErrorKind::NotFound => return,
                Some(Ok(stamp)) if current && self.snapshot == Some(stamp) => return,
                _ => {}
            }
        }
        self.update(path, now, |ladder| {
            for kind in providers {
                ladder.forget(kind);
            }
        });
    }

    /// Run `f` on the shared ladder, then save if it moved a provider to another band. A
    /// failed save keeps the bands in memory, and the next successful reload retries them.
    pub(super) fn update<T>(
        &mut self,
        path: Option<PathBuf>,
        now: DateTime<Utc>,
        f: impl FnOnce(&mut Ladder) -> T,
    ) -> T {
        if self.path != path {
            *self = Self {
                path: path.clone(),
                ..Self::default()
            };
        }
        // Held until the save, so another daemon's change is never overwritten unseen.
        let lock = path
            .as_deref()
            .map(|path| daemon_fs::store_lock(&path.with_extension("lock")));
        self.snapshot = None;
        let unknown = path.as_deref().and_then(|path| {
            #[cfg(test)]
            if self.fail_read {
                return self.refresh(Err(io::ErrorKind::PermissionDenied.into()));
            }
            let file = load(path);
            if file.is_ok() && matches!(lock, Some(Ok(_))) {
                self.snapshot = snapshot(path).ok();
            }
            self.refresh(file)
        });
        let before = self.ladder.clone();
        let out = f(&mut self.ladder);
        let changed = stamp(&before, &mut self.ladder, now.timestamp_millis());
        if let Some((path, lock)) = path.zip(lock)
            && (!changed.is_empty() || !self.unsaved.is_empty())
        {
            self.unsaved.extend(changed);
            let Some(unknown) = unknown else { return out };
            match lock.and_then(|_lock| {
                save(&path, &self.ladder, unknown)?;
                self.snapshot = snapshot(&path).ok();
                Ok(())
            }) {
                Ok(()) => self.unsaved.clear(),
                Err(err) => self.warn(format!("cannot save the ladder: {err}")),
            }
        }
        out
    }

    /// Take every provider's bands from the file, except unsaved ones that are at least as
    /// new. Without a usable file the bands in memory stay. Returns the file's records for
    /// providers this version does not know, which the next save keeps.
    fn refresh(&mut self, file: io::Result<Saved>) -> Option<BTreeMap<String, Bands>> {
        let mut saved = match file {
            Ok(saved) => saved,
            Err(err) => {
                if err.kind() != io::ErrorKind::NotFound {
                    self.warn(format!("ignoring the saved ladder: {err}"));
                }
                // Missing or malformed files can be rebuilt. I/O failures may hide
                // another daemon's transitions, so never replace a file we couldn't read.
                return matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                )
                .then(BTreeMap::new);
            }
        };
        for name in ProviderKind::ALL.map(ProviderKind::as_str) {
            let theirs = saved.providers.remove(name);
            let ours = self
                .ladder
                .0
                .get(name)
                .map(|bands| bands.last_transition_ms);
            if self.unsaved.contains(name) && ours >= theirs.map(|bands| bands.last_transition_ms) {
                continue;
            }
            self.unsaved.remove(name);
            match theirs {
                Some(bands) => self.ladder.0.insert(name, bands),
                None => self.ladder.0.remove(name),
            };
        }
        if !saved.providers.is_empty() {
            let names: Vec<_> = saved.providers.keys().map(String::as_str).collect();
            self.warn(format!("unknown providers in {FILE_NAME}: {names:?}"));
        }
        Some(saved.providers)
    }

    fn warn(&mut self, problem: String) {
        if self.warned.as_ref() != Some(&problem) {
            eprintln!("[step_down] {problem}");
            self.warned = Some(problem);
        }
    }

    #[cfg(test)]
    pub(super) fn warned(&self) -> Option<&str> {
        self.warned.as_deref()
    }
}

/// Record when bands changed. Returns the providers whose bands did.
fn stamp(before: &Ladder, after: &mut Ladder, now_ms: i64) -> BTreeSet<&'static str> {
    let old = |name: &str| before.0.get(name).copied().unwrap_or_default();
    let mut changed = BTreeSet::new();
    for (name, bands) in &mut after.0 {
        let old = old(name);
        if (old.used, old.gap) == (bands.used, bands.gap) {
            continue;
        }
        changed.insert(*name);
        bands.last_transition_ms = now_ms;
        if old.active() != bands.active() {
            bands.entered_at_ms = now_ms;
        }
    }
    changed
}

fn snapshot(path: &Path) -> io::Result<(std::time::SystemTime, u64)> {
    let meta = std::fs::symlink_metadata(path)?;
    Ok((meta.modified()?, meta.len()))
}

fn load(path: &Path) -> io::Result<Saved> {
    let bytes = daemon_fs::read(path, MAX_FILE_BYTES)?;
    let saved: Saved =
        serde_json::from_slice(&bytes).map_err(|e| daemon_fs::invalid(e.to_string()))?;
    if saved.version != FORMAT_VERSION {
        return Err(daemon_fs::invalid("unsupported version"));
    }
    Ok(saved)
}

/// `providers` starts as the records to keep for providers this version does not know.
fn save(path: &Path, ladder: &Ladder, mut providers: BTreeMap<String, Bands>) -> io::Result<()> {
    providers.extend(
        ladder
            .0
            .iter()
            .map(|(name, bands)| ((*name).to_owned(), *bands)),
    );
    let saved = Saved {
        version: FORMAT_VERSION,
        providers,
    };
    let bytes = serde_json::to_vec(&saved)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(daemon_fs::invalid("ladder exceeds size limit"));
    }
    daemon_fs::atomic_private(path, &bytes)
}

pub(super) fn with_ladder<T>(now: DateTime<Utc>, f: impl FnOnce(&mut Ladder) -> T) -> T {
    with_slot(|slot, path| slot.update(path, now, f))
}

/// The running daemon binds its state directory at startup. Demo mode binds none.
#[cfg(not(test))]
pub(super) fn with_slot<T>(f: impl FnOnce(&mut Slot, Option<PathBuf>) -> T) -> T {
    static SLOT: std::sync::Mutex<Slot> = std::sync::Mutex::new(Slot::new());
    let path = std::env::home_dir()
        .and_then(|home| crate::shared_skills::state_dir(&home))
        .map(|dir| dir.join(FILE_NAME));
    let mut slot = SLOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut slot, path)
}

/// Tests run in parallel in one process, so each thread keeps its own unsaved bands.
#[cfg(test)]
pub(super) fn with_slot<T>(f: impl FnOnce(&mut Slot, Option<PathBuf>) -> T) -> T {
    thread_local!(static SLOT: std::cell::RefCell<Slot> = std::cell::RefCell::default());
    SLOT.with_borrow_mut(|slot| f(slot, slot.path.clone()))
}
