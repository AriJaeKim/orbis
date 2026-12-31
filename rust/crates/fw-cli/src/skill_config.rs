//! Optional CLI settings. Keep diagnostics off stdout and never print a key,
//! parser message, path or value taken from the file.
use crate::{BINARY_NAME, json_strict, path_safety};
use serde_json::{Map, Value};
use std::path::Path;

pub(crate) fn load(dir: &Path, root: Option<&Path>, max_bytes: usize) -> Map<String, Value> {
    let reason = match path_safety::read_bytes_safe(&dir.join("config.json"), root, max_bytes) {
        Err(path_safety::ReadErrorKind::Missing) => return Map::new(),
        Err(error) => format!("read kind={}", error.as_code()),
        Ok(bytes) => match json_strict::parse_object_strict(&bytes) {
            Ok(config) => return config,
            Err(_) => "parse kind=invalid_json".to_owned(),
        },
    };
    eprintln!("{BINARY_NAME}: warning event=config_fallback file=config.json reason={reason}");
    Map::new()
}
