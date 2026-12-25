//! Shared shim argument validation for execution and registration discovery.
use crate::guards::{BRANCHES, COMMANDS, GuardCli, PATHS};
use crate::{
    child_checkpoint, handoff_snapshot, lesson_prompt_inject, prompt_cache_guard, rag_inject, surgical_read_guard,
    write_security_scan,
};
use std::path::PathBuf;

pub enum Mode {
    Guard(GuardCli),
    UsageHook {
        skill_dir: PathBuf,
        compact: bool,
    },
    UsageStatusline {
        skill_dir: PathBuf,
        quiet: bool,
        wrap: bool,
        compact: bool,
    },
    DispatchGateHook {
        skill_dir: PathBuf,
    },
    AutoRefill {
        skill_dir: PathBuf,
    },
    RagInject {
        config: Option<PathBuf>,
        skill_dir: Option<PathBuf>,
    },
    LessonPromptInject {
        config: Option<PathBuf>,
        skill_dir: Option<PathBuf>,
    },
    HandoffSnapshot {
        config: Option<PathBuf>,
        skill_dir: Option<PathBuf>,
    },
    ChildCheckpoint {
        config: Option<PathBuf>,
        skill_dir: Option<PathBuf>,
    },
}

pub fn parse_cli(args: impl IntoIterator<Item = std::ffi::OsString>) -> Option<(String, Mode)> {
    let mut config: Option<PathBuf> = None;
    let mut module: Option<String> = None;
    let mut skill_dir: Option<PathBuf> = None;
    let mut quiet = false;
    let mut wrap = false;
    let mut compact = false;

    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        match flag.to_str()? {
            "--config" if config.is_none() => {
                let value = iter.next().filter(|v| !v.is_empty())?;
                config = Some(value.into());
            }
            "--module" if module.is_none() => {
                let value = iter.next().filter(|v| !v.is_empty())?;
                module = Some(value.into_string().ok()?);
            }
            "--skill-dir" if skill_dir.is_none() => {
                let value = iter.next().filter(|v| !v.is_empty())?;
                skill_dir = Some(value.into());
            }
            "--quiet" => quiet = true,
            "--wrap" => wrap = true,
            "--compact" => compact = true,
            _ => return None,
        }
    }

    let module = module?;
    let mode = match module.as_str() {
        PATHS
        | BRANCHES
        | COMMANDS
        | prompt_cache_guard::MODULE_NAME
        | surgical_read_guard::MODULE_NAME
        | write_security_scan::MODULE_NAME => {
            if skill_dir.is_some() || quiet || wrap || compact {
                return None;
            }
            Some(Mode::Guard(GuardCli {
                config: config?,
                module: module.clone(),
            }))
        }
        "usage_hook" => {
            if config.is_some() || quiet || wrap {
                return None;
            }
            Some(Mode::UsageHook {
                skill_dir: skill_dir?,
                compact,
            })
        }
        "usage_statusline" => {
            if config.is_some() {
                return None;
            }
            Some(Mode::UsageStatusline {
                skill_dir: skill_dir?,
                quiet,
                wrap,
                compact,
            })
        }
        "dispatch_gate_hook" => {
            if config.is_some() || quiet || wrap || compact {
                return None;
            }
            Some(Mode::DispatchGateHook {
                skill_dir: skill_dir?,
            })
        }
        "auto_refill" => {
            if config.is_some() || quiet || wrap || compact {
                return None;
            }
            Some(Mode::AutoRefill {
                skill_dir: skill_dir?,
            })
        }
        rag_inject::MODULE_NAME => {
            if quiet || wrap || compact {
                return None;
            }
            if config.is_none() && skill_dir.is_none() {
                return None;
            }
            Some(Mode::RagInject { config, skill_dir })
        }
        lesson_prompt_inject::MODULE_NAME => {
            if quiet || wrap || compact {
                return None;
            }
            if config.is_none() && skill_dir.is_none() {
                return None;
            }
            Some(Mode::LessonPromptInject { config, skill_dir })
        }
        handoff_snapshot::MODULE_NAME => {
            if quiet || wrap || compact {
                return None;
            }
            if config.is_none() && skill_dir.is_none() {
                return None;
            }
            Some(Mode::HandoffSnapshot { config, skill_dir })
        }
        child_checkpoint::MODULE_NAME => {
            if quiet || wrap || compact {
                return None;
            }
            if config.is_none() && skill_dir.is_none() {
                return None;
            }
            Some(Mode::ChildCheckpoint { config, skill_dir })
        }
        _ => None,
    }?;
    Some((module, mode))
}
