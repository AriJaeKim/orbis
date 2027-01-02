//! Limits the file probes that the heartbeat asks for: once per [`CADENCE`], or sooner when a
//! watched input directory changes. An on-demand request does not pass through here.
#![forbid(unsafe_code)]

use std::{
    path::Path,
    time::{Duration, Instant},
};

#[cfg(windows)]
use fw_core::windows_host::DirChangeWatch;
#[cfg(windows)]
use std::path::PathBuf;

pub(super) const CADENCE: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
pub(super) struct ProbeGate {
    last: Option<Instant>,
    /// Parent directories of the input files, each with its watch once one is armed.
    #[cfg(windows)]
    watches: Vec<(PathBuf, Option<DirChangeWatch>)>,
}

impl ProbeGate {
    #[cfg_attr(not(windows), allow(unused_variables, reason = "only Windows has a directory watch"))]
    pub(super) fn new<'a>(files: impl IntoIterator<Item = &'a Path>) -> Self {
        #[cfg(windows)]
        let watches = {
            let mut dirs: Vec<PathBuf> = files
                .into_iter()
                .filter_map(Path::parent)
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .collect();
            dirs.dedup();
            dirs.into_iter().map(|dir| (dir, None)).collect()
        };
        Self {
            last: None,
            #[cfg(windows)]
            watches,
        }
    }

    /// True when the heartbeat should probe now. `noisy` names a directory that changes on every
    /// beat (the daemon state directory, which holds `status.json`), so it is never watched.
    pub(super) fn due(&mut self, now: Instant, noisy: Option<&Path>) -> bool {
        let dirty = self.take_dirty(noisy);
        let due = dirty
            || self
                .last
                .is_none_or(|last| now.saturating_duration_since(last) >= CADENCE);
        if due {
            self.last = Some(now);
            // Armed before the probe runs, so a write during the probe is seen by the next beat.
            self.arm(noisy);
        }
        due
    }

    #[cfg(windows)]
    fn take_dirty(&mut self, noisy: Option<&Path>) -> bool {
        let mut dirty = false;
        for (dir, slot) in &mut self.watches {
            if noisy == Some(dir.as_path()) {
                *slot = None;
                continue;
            }
            match slot.as_mut().map(DirChangeWatch::poll_changed) {
                Some(Ok(changed)) => dirty |= changed,
                // A failed watch may have missed a change. Probe now and arm a new one.
                Some(Err(_)) => {
                    *slot = None;
                    dirty = true;
                }
                None => {}
            }
        }
        dirty
    }

    #[cfg(windows)]
    fn arm(&mut self, noisy: Option<&Path>) {
        for (dir, slot) in &mut self.watches {
            if slot.is_none() && noisy != Some(dir.as_path()) {
                // A directory that does not exist yet is tried again at the next due probe.
                *slot = DirChangeWatch::new_shallow(dir).ok();
            }
        }
    }

    #[cfg(not(windows))]
    #[allow(clippy::unused_self, reason = "matches the Windows signature")]
    fn take_dirty(&mut self, _noisy: Option<&Path>) -> bool {
        false
    }

    #[cfg(not(windows))]
    #[allow(clippy::unused_self, reason = "matches the Windows signature")]
    fn arm(&mut self, _noisy: Option<&Path>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_gate_opens_once_per_cadence() {
        let mut gate = ProbeGate::new([]);
        let start = Instant::now();
        assert!(gate.due(start, None));
        assert!(!gate.due(start, None));
        assert!(!gate.due(start + CADENCE - Duration::from_millis(1), None));
        assert!(gate.due(start + CADENCE, None));
        assert!(!gate.due(start + CADENCE + Duration::from_secs(1), None));
    }

    #[cfg(windows)]
    #[test]
    fn a_change_beside_an_input_opens_the_gate_early_but_a_noisy_directory_does_not() {
        let root = crate::storage::tests::temp_root("probe-gate");
        let input = root.join("summary.json");
        let start = Instant::now();
        let second = Duration::from_secs(1);

        let mut gate = ProbeGate::new([input.as_path()]);
        assert!(gate.due(start, None));
        assert!(!gate.due(start + second, None));
        std::fs::write(&input, b"{}").unwrap();
        assert!(gate.due(start + 2 * second, None));

        let mut noisy = ProbeGate::new([input.as_path()]);
        assert!(noisy.due(start, Some(&root)));
        std::fs::write(root.join("status.json"), b"{}").unwrap();
        assert!(!noisy.due(start + second, Some(&root)));

        drop((gate, noisy));
        std::fs::remove_dir_all(root).unwrap();
    }
}
