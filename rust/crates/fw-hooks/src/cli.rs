//! Shared shim argument validation for execution and registration discovery.
use crate::guards::{BRANCHES, COMMANDS, GuardCli, PATHS};
use crate::{
    post_build_hygiene, child_checkpoint, handoff_snapshot, lesson_prompt_inject, polymath_research, prompt_cache_guard, rag_inject, surgical_read_guard,
    write_security_scan,
};
use std::path::PathBuf;

pub enum Mode {
    PostBuildHygiene { config: Option<PathBuf>, skill_dir: Option<PathBuf> },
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
    PolymathResearch {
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
    let fw_core::context_precedence::hook_command::ShimArgs {
        config, module, skill_dir, quiet, wrap, compact,
    } = fw_core::context_precedence::hook_command::parse_flags(args)?;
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
        post_build_hygiene::MODULE_NAME => {
            if quiet || wrap || compact || (config.is_none() && skill_dir.is_none()) {
                return None;
            }
            Some(Mode::PostBuildHygiene { config, skill_dir })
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
        polymath_research::MODULE_NAME => {
            if quiet || wrap || compact {
                return None;
            }
            if config.is_none() && skill_dir.is_none() {
                return None;
            }
            Some(Mode::PolymathResearch { config, skill_dir })
        }
        handoff_snapshot::MODULE_NAME => {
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
