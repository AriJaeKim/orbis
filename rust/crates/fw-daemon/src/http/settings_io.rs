//! Read/write settings paths, pacing input, and bounded JSON persistence.

use super::*;

#[derive(Clone)]
pub(super) struct RwOptions {
    pub(super) daemon_dir: PathBuf,
    pub(super) skill_dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PacingModeBody {
    pub(super) provider_id: String,
    pub(super) mode: String,
}

pub(super) fn read_existing_json_object(path: &std::path::Path) -> io::Result<Map<String, Value>> {
    use std::io::Read;
    let (file, _) = crate::storage::regular(path, std::fs::OpenOptions::new().read(true))?;
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(crate::storage::invalid("file too large"));
    }
    let value = fw_core::json::parse_strict(&bytes, fw_core::json::Limits::default())
        .map_err(|_| crate::storage::invalid("invalid JSON"))?;
    value
        .as_object()
        .cloned()
        .ok_or_else(|| crate::storage::invalid("expected object"))
}

pub(super) fn write_json_object(path: &std::path::Path, object: &Map<String, Value>) -> io::Result<()> {
    if crate::storage::regular_exists_no_follow(path)? {
        crate::storage::verify_file_no_reparse(path)?;
    }
    let bytes = serde_json::to_vec_pretty(object)?;
    crate::storage::atomic(path, &bytes, None)
}
