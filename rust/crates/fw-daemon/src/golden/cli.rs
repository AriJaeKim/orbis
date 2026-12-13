use super::{
    HELD, INVALID, Mode, Result, canonical, provenance, rank, runner, suite::Suite, worker,
};
use crate::{experiment_engine::MAX_PARAMS_BYTES, storage};
use serde_json::json;
use std::{ffi::OsString, io::Write, path::PathBuf, process::ExitCode};

const HELD_EXIT: u8 = 1;
const INVALID_EXIT: u8 = 2;

pub(super) fn execute(mut args: impl Iterator<Item = OsString>) -> Result<Vec<u8>> {
    let command = args.next().ok_or(INVALID)?;
    let replay = command == "replay";
    if !replay && command != "validate" {
        return Err(INVALID);
    }
    let (mut dir, mut baseline, mut candidate, mut mode) = (None, None, None, None);
    let mut local = false;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--bundle") if dir.is_none() => {
                dir = Some(PathBuf::from(args.next().ok_or(INVALID)?))
            }
            Some("--baseline") if replay && baseline.is_none() => {
                baseline = Some(PathBuf::from(args.next().ok_or(INVALID)?))
            }
            Some("--candidate") if replay && candidate.is_none() => {
                candidate = Some(PathBuf::from(args.next().ok_or(INVALID)?))
            }
            Some("--mode") if replay && mode.is_none() => {
                mode = Some(match args.next().ok_or(INVALID)?.to_str() {
                    Some("search") => Mode::Search,
                    Some("evaluate") => Mode::Evaluate,
                    _ => return Err(INVALID),
                })
            }
            Some("--dev-local") if replay && !local => local = true,
            _ => return Err(INVALID),
        }
    }
    let dir = dir.ok_or(INVALID)?;
    #[cfg(windows)]
    for path in [Some(&dir), baseline.as_ref(), candidate.as_ref()]
        .into_iter()
        .flatten()
    {
        use std::path::{Component, Prefix};
        for part in path.components() {
            match part {
                Component::Prefix(p)
                    if !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) =>
                {
                    return Err(INVALID);
                }
                Component::Normal(name) if name.to_string_lossy().contains(':') => {
                    return Err(INVALID);
                }
                _ => (),
            }
        }
    }
    if !replay {
        let suite = Suite::load(&dir, Mode::Evaluate)?;
        return canonical::encode(&json!({"status":"valid","version":suite.manifest.version,
            "suite_sha256":suite.manifest.suite_sha256,"cases":suite.cases.len(),
            "search":suite.manifest.search_ids.len(),"heldout":suite.manifest.heldout_ids.len()}));
    }
    let until = runner::deadline();
    let suite = Suite::load(&dir, mode.ok_or(INVALID)?)?;
    let read = |path: Option<PathBuf>| {
        rank::params(&storage::read(&path.ok_or(INVALID)?, MAX_PARAMS_BYTES).map_err(|_| INVALID)?)
    };
    let (base, candidate) = (read(baseline)?, read(candidate)?);
    let install = provenance::check(local)?;
    worker::probe(&install, until)?;
    runner::compare(
        &suite,
        [&base, &candidate],
        &install.build,
        until,
        |request, stop| worker::run(&install, request, stop),
    )
}

pub fn main() -> ExitCode {
    provenance::retain();
    match execute(std::env::args_os().skip(1)) {
        Ok(mut bytes) => {
            bytes.push(b'\n');
            if std::io::stdout().lock().write_all(&bytes).is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(INVALID_EXIT)
            }
        }
        Err(code) => {
            let _ = writeln!(std::io::stderr().lock(), "{code}");
            ExitCode::from(if code == HELD {
                HELD_EXIT
            } else {
                INVALID_EXIT
            })
        }
    }
}
