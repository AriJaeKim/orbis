//! Saves the ladder's bands in the daemon state directory across restarts.
use super::{Band, Bands, Ladder};
use crate::dispatch_eval::ProviderKind;
use chrono::{DateTime, Utc};
use fw_core::daemon_fs;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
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
    /// Providers above [`Band::Normal`], by canonical name.
    providers: BTreeMap<String, Bands>,
}

/// The ladder and the file it came from. `path` is `None` outside a running daemon.
#[derive(Debug, Default)]
pub(super) struct Slot {
    path: Option<PathBuf>,
    ladder: Ladder,
}

impl Slot {
    #[cfg(not(test))]
    const fn new() -> Self {
        Self {
            path: None,
            ladder: Ladder(BTreeMap::new()),
        }
    }

    /// Run `f`, then save if it moved a provider to another band. A failed save keeps the
    /// bands in memory, and the next transition writes the whole ladder again.
    pub(super) fn update<T>(
        &mut self,
        path: Option<PathBuf>,
        now: DateTime<Utc>,
        f: impl FnOnce(&mut Ladder) -> T,
    ) -> T {
        if self.path != path {
            self.ladder = path.as_deref().map(load).unwrap_or_default();
            self.path = path;
        }
        let before = self.ladder.clone();
        let out = f(&mut self.ladder);
        if stamp(&before, &mut self.ladder, now.timestamp_millis())
            && let Some(path) = &self.path
            && let Err(err) = save(path, &self.ladder)
        {
            eprintln!("[step_down] cannot save the ladder: {err}");
        }
        out
    }
}

/// Record when bands changed. Returns whether any did.
fn stamp(before: &Ladder, after: &mut Ladder, now_ms: i64) -> bool {
    let old = |name: &str| before.0.get(name).copied().unwrap_or_default();
    let mut changed = before
        .0
        .iter()
        .any(|(name, bands)| bands.active() != Band::Normal && !after.0.contains_key(name));
    for (name, bands) in &mut after.0 {
        let old = old(name);
        if (old.used, old.gap) == (bands.used, bands.gap) {
            continue;
        }
        changed = true;
        bands.last_transition_ms = now_ms;
        if old.active() != bands.active() {
            bands.entered_at_ms = now_ms;
        }
    }
    changed
}

fn load(path: &Path) -> Ladder {
    let saved = daemon_fs::read(path, MAX_FILE_BYTES).and_then(|bytes| {
        let saved: Saved = serde_json::from_slice(&bytes)?;
        if saved.version == FORMAT_VERSION {
            Ok(saved)
        } else {
            Err(daemon_fs::invalid("unsupported version"))
        }
    });
    match saved {
        Ok(mut saved) => Ladder(
            ProviderKind::ALL
                .into_iter()
                .filter_map(|kind| Some((kind.as_str(), saved.providers.remove(kind.as_str())?)))
                .collect(),
        ),
        Err(err) => {
            if err.kind() != io::ErrorKind::NotFound {
                eprintln!("[step_down] ignoring the saved ladder: {err}");
            }
            Ladder::default()
        }
    }
}

fn save(path: &Path, ladder: &Ladder) -> io::Result<()> {
    let saved = Saved {
        version: FORMAT_VERSION,
        providers: ladder
            .0
            .iter()
            .filter(|(_, bands)| bands.active() != Band::Normal)
            .map(|(name, bands)| ((*name).to_owned(), *bands))
            .collect(),
    };
    daemon_fs::atomic_private(path, &serde_json::to_vec(&saved)?)
}

/// The running daemon binds its state directory at startup. Demo mode binds none.
#[cfg(not(test))]
pub(super) fn with_ladder<T>(now: DateTime<Utc>, f: impl FnOnce(&mut Ladder) -> T) -> T {
    static SLOT: std::sync::Mutex<Slot> = std::sync::Mutex::new(Slot::new());
    let path = std::env::home_dir()
        .and_then(|home| crate::shared_skills::state_dir(&home))
        .map(|dir| dir.join(FILE_NAME));
    SLOT.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .update(path, now, f)
}

/// Tests run in parallel in one process, so each thread keeps its own unsaved bands.
#[cfg(test)]
pub(super) fn with_ladder<T>(now: DateTime<Utc>, f: impl FnOnce(&mut Ladder) -> T) -> T {
    thread_local!(static SLOT: std::cell::RefCell<Slot> = std::cell::RefCell::default());
    SLOT.with_borrow_mut(|slot| slot.update(None, now, f))
}
