//! One window per user on Windows. The first process keeps `instance.lock` open with no sharing, so the lock ends
//! with the process. A later process leaves `instance.request` (optionally naming a view) and exits; the first one
//! picks it up and comes to the front. Other platforms do not guard: macOS already reopens a running app bundle,
//! and Linux can still start a second copy.

use std::path::Path;

#[cfg(windows)]
const LOCK_FILE: &str = "instance.lock";
#[cfg(windows)]
const REQUEST_FILE: &str = "instance.request";
/// Windows error raised when another process holds the file without sharing it.
#[cfg(windows)]
const ERROR_SHARING_VIOLATION: i32 = 32;

/// Held by the first process for as long as it runs.
#[derive(Default)]
pub struct Instance {
    #[cfg(windows)]
    held: Option<(std::fs::File, std::path::PathBuf)>,
}

/// A later launch asking the window to come forward.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub view: Option<&'static str>,
}

/// `None` when a running window took the request and this process should exit. Any unexpected error lets this
/// process start: a broken guard must never keep the app from opening.
#[cfg(windows)]
pub fn claim(dir: Option<&Path>, view: Option<&str>) -> Option<Instance> {
    use std::os::windows::fs::OpenOptionsExt;
    let Some(dir) = dir.filter(|dir| std::fs::create_dir_all(dir).is_ok() && crate::is_dir_non_reparse(dir)) else {
        return Some(Instance::default());
    };
    let opened =
        std::fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(dir.join(LOCK_FILE));
    match opened {
        Ok(file) => {
            // A request left by an earlier run is stale.
            let _ = std::fs::remove_file(dir.join(REQUEST_FILE));
            Some(Instance { held: Some((file, dir.to_path_buf())) })
        }
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
            match write_request(dir, view.unwrap_or_default()) {
                Ok(()) => None,
                Err(_) => Some(Instance::default()),
            }
        }
        Err(_) => Some(Instance::default()),
    }
}

/// The first process polls for the request, so it appears whole: a sibling temp file renamed into place.
#[cfg(windows)]
fn write_request(dir: &Path, view: &str) -> std::io::Result<()> {
    use std::io::Write;
    let temp = dir.join(format!("{REQUEST_FILE}.{}.tmp", std::process::id()));
    // A leftover or planted file at the temp name is removed, never written through.
    let _ = std::fs::remove_file(&temp);
    let written = std::fs::File::create_new(&temp)
        .and_then(|mut file| file.write_all(view.as_bytes()))
        .and_then(|()| std::fs::rename(&temp, dir.join(REQUEST_FILE)));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

#[cfg(not(windows))]
pub fn claim(_dir: Option<&Path>, _view: Option<&str>) -> Option<Instance> {
    Some(Instance::default())
}

impl Instance {
    /// Whether later launches will be forwarded here.
    pub fn guards(&self) -> bool {
        #[cfg(windows)]
        {
            self.held.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Consume a pending request. The view is checked again because any local process can write the file.
    pub fn take_request(&self) -> Option<Request> {
        #[cfg(windows)]
        {
            use std::io::Read;
            let path = self.held.as_ref()?.1.join(REQUEST_FILE);
            let meta = std::fs::symlink_metadata(&path).ok()?;
            let mut text = String::new();
            if crate::is_regular_non_reparse(&meta) {
                let limit = crate::deep_link::MAX_LINK_BYTES as u64;
                let _ = std::fs::File::open(&path).ok()?.take(limit).read_to_string(&mut text);
            }
            std::fs::remove_file(&path).ok()?;
            Some(Request { view: crate::deep_link::view_named(&text) })
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_second_launch_is_forwarded_and_the_lock_ends_with_the_first() {
        let dir = std::env::temp_dir().join(format!("fw-single-instance-{}", std::process::id()));
        let first = claim(Some(&dir), None).expect("the first launch runs");
        assert!(first.guards());
        assert_eq!(first.take_request(), None);
        assert!(claim(Some(&dir), Some("graph")).is_none());
        assert_eq!(first.take_request(), Some(Request { view: Some("graph") }));
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, [LOCK_FILE], "the request and its temp file are gone");
        assert!(claim(Some(&dir), None).is_none());
        assert_eq!(first.take_request(), Some(Request { view: None }));
        std::fs::write(dir.join(REQUEST_FILE), "not-a-view").unwrap();
        assert_eq!(first.take_request(), Some(Request { view: None }));
        drop(first);
        assert!(claim(Some(&dir), None).expect("the lock was released").guards());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
