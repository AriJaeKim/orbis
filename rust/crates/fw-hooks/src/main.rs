use fw_hooks::guards::{self, GuardCli, BRANCHES, COMMANDS, PATHS};
use fw_hooks::handoff_snapshot;
use fw_hooks::lesson_prompt_inject;
use fw_hooks::rag_inject;
use fw_hooks::usage_hook;
use fw_hooks::usage_statusline;
use fw_hooks::{auto_refill, dispatch_gate_hook, prompt_cache_guard, surgical_read_guard};
use std::env;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::PathBuf;

enum Mode {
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
}

fn parse_cli(args: impl IntoIterator<Item = std::ffi::OsString>) -> Option<Mode> {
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
    match module.as_str() {
        PATHS
        | BRANCHES
        | COMMANDS
        | prompt_cache_guard::MODULE_NAME
        | surgical_read_guard::MODULE_NAME => {
            if skill_dir.is_some() || quiet || wrap || compact {
                return None;
            }
            Some(Mode::Guard(GuardCli {
                config: config?,
                module,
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
        _ => None,
    }
}

fn write_stdout_safe(mut out: impl Write, bytes: &[u8]) {
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == OsStr::new("--version") {
        let line = format!("fw-hook-shim {}\n", env!("CARGO_PKG_VERSION"));
        write_stdout_safe(io::stdout().lock(), line.as_bytes());
        return;
    }
    match parse_cli(args) {
        Some(Mode::Guard(cli)) => {
            let output = guards::run(&cli);
            write_stdout_safe(io::stdout().lock(), output.as_bytes());
        }
        Some(Mode::UsageHook { skill_dir, compact }) => {
            usage_hook::run_with(&skill_dir, compact);
        }
        Some(Mode::UsageStatusline {
            skill_dir,
            quiet,
            wrap,
            compact,
        }) => {
            usage_statusline::run_with(&skill_dir, quiet, wrap, compact);
        }
        Some(Mode::DispatchGateHook { skill_dir }) => {
            dispatch_gate_hook::run(&skill_dir);
        }
        Some(Mode::AutoRefill { skill_dir }) => {
            if let Some(output) = auto_refill::advisory(&skill_dir) {
                write_stdout_safe(io::stdout().lock(), output.to_string().as_bytes());
            }
        }
        Some(Mode::RagInject { config, skill_dir }) => {
            rag_inject::run(config.as_deref(), skill_dir.as_deref());
        }
        Some(Mode::LessonPromptInject { config, skill_dir }) => {
            lesson_prompt_inject::run(config.as_deref(), skill_dir.as_deref());
        }
        Some(Mode::HandoffSnapshot { config, skill_dir }) => {
            handoff_snapshot::run(config.as_deref(), skill_dir.as_deref());
        }
        None => {
            let _ = writeln!(
                io::stderr().lock(),
                "usage:\n  \
                 fw-hook-shim --config PATH --module guard_paths|guard_protected_branches|guard_commands|prompt_cache_guard|surgical_read_guard\n  \
                 fw-hook-shim --module usage_hook --skill-dir DIR [--compact]\n  \
                 fw-hook-shim --module usage_statusline --skill-dir DIR [--quiet] [--wrap] [--compact]\n  \
                 fw-hook-shim --module dispatch_gate_hook --skill-dir DIR\n  \
                 fw-hook-shim --module auto_refill --skill-dir DIR\n  \
                 fw-hook-shim --module rag_inject [--config PATH] [--skill-dir DIR]\n  \
                 fw-hook-shim --module lesson_prompt_inject [--config PATH] [--skill-dir DIR]\n  \
                 fw-hook-shim --module handoff_snapshot [--config PATH] [--skill-dir DIR]"
            );
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BrokenPipeWriter;

    impl Write for BrokenPipeWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
    }

    #[test]
    fn write_stdout_safe_ignores_broken_pipe() {
        write_stdout_safe(BrokenPipeWriter, b"{}\n");
    }
}
