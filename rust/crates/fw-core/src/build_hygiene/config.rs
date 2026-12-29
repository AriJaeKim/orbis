use super::*;
use std::path::Component;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub enabled: bool,
    pub roots: Vec<PathBuf>,
    pub interval_minutes: u64,
    pub worktree_min_age_minutes: u64,
    pub target_min_age_minutes: u64,
    pub low_disk_target_min_age_minutes: u64,
    pub min_free_gb: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            roots: Vec::new(),
            interval_minutes: 60,
            worktree_min_age_minutes: 60,
            target_min_age_minutes: 30,
            low_disk_target_min_age_minutes: 10,
            min_free_gb: 30,
        }
    }
}

fn allowed(part: &std::ffi::OsStr) -> bool {
    let Some(name) = part.to_str() else {
        return false;
    };
    !matches!(
        name.trim_end_matches(['.', ' ']).to_lowercase().as_str(),
        "documents" | "ariex" | "heavyplaytoys" | "asdf" | "other"
    )
}

pub(super) fn plain(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return false;
        }
    }
    meta.is_file() || meta.is_dir()
}

// Validate from the volume root down. Canonicalizing first would traverse a redirect.
pub(super) fn checked(path: &Path) -> io::Result<fs::Metadata> {
    if !path.is_absolute() {
        return Err(reject("absolute local path required"));
    }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(p) => {
                if !matches!(p.kind(), std::path::Prefix::Disk(_)) {
                    return Err(reject("non-local path"));
                }
                prefix.push(p.as_os_str());
                continue;
            }
            Component::RootDir => (),
            Component::Normal(name) if allowed(name) => (),
            _ => return Err(reject("prohibited path")),
        }
        prefix.push(component);
        if !plain(&fs::symlink_metadata(&prefix)?) {
            return Err(reject("redirect or special file"));
        }
    }
    fs::symlink_metadata(path)
}

pub(super) fn check_entry(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    if !plain(meta) || !path.file_name().is_some_and(allowed) {
        return Err(reject("redirect, prohibited path or special file"));
    }
    Ok(())
}

// An operator can redirect Documents to a differently named folder. Resolve
// the shell setting without walking through the directory it points to.
#[cfg(windows)]
fn documents() -> io::Result<PathBuf> {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    let mut buf = vec![0u16; 32768];
    let mut size = std::mem::size_of_val(buf.as_slice()) as u32;
    // SAFETY: the buffer holds size bytes, both keys are static wide strings
    // and RegGetValueW retains no pointers.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows_sys::core::w!(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders"
            ),
            windows_sys::core::w!("Personal"),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if result != 0 {
        return Err(reject("cannot resolve Documents"));
    }
    let end = buf
        .iter()
        .position(|&v| v == 0)
        .ok_or_else(|| reject("invalid Documents path"))?;
    let value = String::from_utf16(&buf[..end]).map_err(|_| reject("invalid Documents path"))?;
    let path = PathBuf::from(value.to_lowercase());
    if !path.is_absolute() {
        return Err(reject("invalid Documents path"));
    }
    Ok(path)
}

impl Config {
    pub fn validate(&self) -> io::Result<()> {
        if self.roots.len() > 64
            || self.interval_minutes == 0
            || [
                self.interval_minutes,
                self.target_min_age_minutes,
                self.worktree_min_age_minutes,
                self.low_disk_target_min_age_minutes,
            ]
            .iter()
            .any(|&n| n > 525600)
            || self.low_disk_target_min_age_minutes > self.target_min_age_minutes
            || self.min_free_gb > u64::MAX / GIB
        {
            return Err(reject("invalid sweep limits"));
        }
        let mut seen: Vec<PathBuf> = Vec::new();
        for path in &self.roots {
            if path.parent().is_none() || !checked(path)?.is_dir() {
                return Err(reject("expected a directory below the volume root"));
            }
            let canonical = path.canonicalize()?;
            #[cfg(windows)]
            {
                let docs = documents()?;
                let root = PathBuf::from(path.to_string_lossy().to_lowercase());
                if root.starts_with(&docs) || docs.starts_with(&root) {
                    return Err(reject("root overlaps Documents"));
                }
                // Long-name canonicalization also exposes 8.3 aliases.
                for part in canonical.components() {
                    if let Component::Normal(name) = part
                        && !allowed(name)
                    {
                        return Err(reject("prohibited path alias"));
                    }
                }
            }
            let key = PathBuf::from(canonical.to_string_lossy().to_lowercase());
            if seen
                .iter()
                .any(|p| key.starts_with(p) || p.starts_with(&key))
            {
                return Err(reject("roots overlap"));
            }
            seen.push(key);
        }
        Ok(())
    }
    pub fn under_pressure(&self, available: Option<u64>) -> bool {
        available.is_some_and(|n| n < self.min_free_gb * GIB)
    }
}
