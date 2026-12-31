use super::{read, verify_dir_no_reparse};
use fw_core::json::{Limits, parse_config};
use serde_json::Value;
use std::{io, path::Path};

/// Only absence is a normal first run. Keep error details independent of file
/// contents and local paths since they can reach the daemon log.
pub(crate) fn read_skill_config(dir: &Path, limits: Limits) -> Result<Option<Value>, String> {
    let bytes = match verify_dir_no_reparse(dir)
        .and_then(|()| read(&dir.join("config.json"), limits.max_bytes))
    {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read kind={:?}", e.kind())),
    };
    match parse_config(&bytes, limits) {
        Ok(value @ Value::Object(_)) => Ok(Some(value)),
        Ok(_) => Err("parse kind=NotObject".into()),
        Err(e) => Err(format!("parse kind={e:?}")),
    }
}

/// Optional settings default to off. Writers must propagate errors instead.
pub(crate) fn load_skill_config(dir: &Path) -> Value {
    match read_skill_config(dir, Limits::default()) {
        Ok(config) => config.unwrap_or_default(),
        Err(reason) => {
            eprintln!("fw-daemon: warning event=config_fallback file=config.json reason={reason}");
            Value::Null
        }
    }
}
