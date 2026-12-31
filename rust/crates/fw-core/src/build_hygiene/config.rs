use super::*;
use std::path::Component;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub enabled: bool,
    pub roots: Vec<PathBuf>,
    pub excluded_dirs: Vec<String>,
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
            excluded_dirs: Vec::new(),
            interval_minutes: 60,
            worktree_min_age_minutes: 60,
            target_min_age_minutes: 30,
            low_disk_target_min_age_minutes: 10,
            min_free_gb: 30,
        }
    }
}

fn normalize_dir_name(raw: &str) -> String {
    raw.trim().trim_end_matches(['.', ' ']).to_lowercase()
}

fn allowed_with_extra(part: &std::ffi::OsStr, extra: &[String]) -> bool {
    let Some(name) = part.to_str() else {
        return false;
    };
    let normalized = normalize_dir_name(name);
    if normalized == "documents" {
        return false;
    }
    if extra.iter().any(|entry| {
        let entry = normalize_dir_name(entry);
        !entry.is_empty() && entry == normalized
    }) {
        return false;
    }
    if let Ok(env_raw) = std::env::var("ORBIS_HYGIENE_EXCLUDED_DIRS") {
        for item in env_raw.split([',', ';']) {
            let item = normalize_dir_name(item);
            if !item.is_empty() && item == normalized {
                return false;
            }
        }
    }
    true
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
pub(super) fn checked(path: &Path, excluded_dirs: &[String]) -> io::Result<fs::Metadata> {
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
            Component::Normal(name) if allowed_with_extra(name, excluded_dirs) => (),
            _ => return Err(reject("prohibited path")),
        }
        prefix.push(component);
        if !plain(&fs::symlink_metadata(&prefix)?) {
            return Err(reject("redirect or special file"));
        }
    }
    fs::symlink_metadata(path)
}

pub(super) fn check_entry(
    path: &Path,
    meta: &fs::Metadata,
    excluded_dirs: &[String],
) -> io::Result<()> {
    if !plain(meta)
        || !path
            .file_name()
            .is_some_and(|name| allowed_with_extra(name, excluded_dirs))
    {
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

#[cfg(windows)]
fn normalized(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text).to_lowercase())
}

impl Config {
    pub fn validate(&self) -> io::Result<()> {
        self.validate_with_floor(10)
    }

    pub(super) fn validate_with_floor(&self, floor: u64) -> io::Result<()> {
        self.validate_limits(floor)?;
        if let Some(issue) = self.root_errors().into_iter().next() {
            return Err(io::Error::other(issue.reason));
        }
        Ok(())
    }

    fn validate_limits(&self, floor: u64) -> io::Result<()> {
        if self.roots.len() > 64
            || self.excluded_dirs.len() > 64
            || self.worktree_min_age_minutes < floor
            || self.low_disk_target_min_age_minutes < floor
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
        Ok(())
    }

    pub fn root_errors(&self) -> Vec<Skipped> {
        let mut seen = Vec::new();
        self.roots
            .iter()
            .filter_map(|path| {
                validate_root(path, &self.excluded_dirs, &mut seen)
                    .err()
                    .map(|e| Skipped {
                        path: path.clone(),
                        reason: e.to_string(),
                    })
            })
            .collect()
    }

    pub fn under_pressure(&self, available: Option<u64>) -> bool {
        available.is_some_and(|n| n < self.min_free_gb * GIB)
    }
}

fn validate_root(path: &Path, excluded_dirs: &[String], seen: &mut Vec<PathBuf>) -> io::Result<()> {
    if path.parent().is_none() || !checked(path, excluded_dirs)?.is_dir() {
        return Err(reject("expected a directory below the volume root"));
    }
    for part in path.components() {
        if let Component::Normal(name) = part
            && !allowed_with_extra(name, excluded_dirs)
        {
            return Err(reject("prohibited path"));
        }
    }
    let canonical = path.canonicalize()?;
    for part in canonical.components() {
        if let Component::Normal(name) = part
            && !allowed_with_extra(name, excluded_dirs)
        {
            return Err(reject("prohibited path alias"));
        }
    }
    #[cfg(windows)]
    {
        let docs = documents()?;
        let overlaps =
            |root: PathBuf, docs: PathBuf| root.starts_with(&docs) || docs.starts_with(root);
        if overlaps(normalized(path), normalized(&docs))
            || overlaps(normalized(&canonical), normalized(&docs.canonicalize()?))
        {
            return Err(reject("root overlaps Documents"));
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
    Ok(())
}
