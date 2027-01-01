use fw_hooks::child_checkpoint;
use fw_hooks::cli::{Mode, parse_cli};
use fw_hooks::guards;
use fw_hooks::handoff_snapshot;
use fw_hooks::lesson_prompt_inject;
use fw_hooks::polymath_research;
use fw_hooks::rag_inject;
use fw_hooks::usage_hook;
use fw_hooks::usage_statusline;
use fw_hooks::{auto_refill, dispatch_gate_hook};
use std::env;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::time::{Duration, Instant};

// The host starts each advisory as a separate process, sometimes serially.
// Partition one budget so even three stalled invocations cannot stack full waits.
// Polymath is newer and off by default. Its own short limit comes on top.
const ADVISORY_BUDGET_MS: u64 = 2_000;
const RAG_MS: u64 = rag_inject::MAX_TIMEOUT_MS;
const COACH_MS: u64 = 500;
const POLYMATH_MS: u64 = 500;
const USAGE_MS: u64 = ADVISORY_BUDGET_MS - RAG_MS - COACH_MS;
const GUARD_MS: u64 = 2_000;

fn deadline(mode: &Mode) -> Option<(Duration, bool)> {
    let (ms, enforcing) = match mode {
        Mode::UsageHook { .. } => (USAGE_MS, false),
        Mode::LessonPromptInject { .. } => (COACH_MS, false),
        Mode::RagInject { .. } => (RAG_MS, false),
        Mode::PolymathResearch { .. } => (POLYMATH_MS, false),
        Mode::Guard(cli) => (GUARD_MS, guards::deadline::initial_timeout_policy(cli)),
        Mode::DispatchGateHook { .. } => (GUARD_MS, true),
        _ => return None,
    };
    Some((Duration::from_millis(ms), enforcing))
}

fn arm_deadline(start: Instant, mode: &Mode) {
    let Some((budget, enforcing)) = deadline(mode) else {
        return;
    };
    // A watchdog in the one-shot shim also covers blocked stdin, filesystem
    // calls and lock acquisition. Never join a stalled hook on the timeout path.
    guards::deadline::set_enforcing(enforcing);
    let expire = || {
        if guards::deadline::enforcing() {
            let _ = writeln!(io::stderr(), "PreToolUse guard deadline exceeded. Tool call blocked.");
            std::process::exit(2);
        }
        std::process::exit(0);
    };
    if std::thread::Builder::new()
        .name("hook-deadline".into())
        .spawn(move || {
            std::thread::sleep(budget.saturating_sub(start.elapsed()));
            expire();
        })
        .is_err()
    {
        expire();
    }
}

fn write_stdout_safe(mut out: impl Write, bytes: &[u8]) {
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

fn is_handoff_snapshot_invocation(args: &[std::ffi::OsString]) -> bool {
    args.windows(2).any(|pair| {
        pair[0] == OsStr::new("--module") && pair[1] == OsStr::new(handoff_snapshot::MODULE_NAME)
    }) || args
        .iter()
        .any(|arg| arg == OsStr::new("--module=handoff_snapshot"))
}

fn main() {
    std::hint::black_box(env!("ORBIS_GOLDEN_FRAME"));
    let start = Instant::now();
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == OsStr::new("--version") {
        let line = format!("fw-hook-shim {}\n", env!("CARGO_PKG_VERSION"));
        write_stdout_safe(io::stdout().lock(), line.as_bytes());
        return;
    }
    let is_handoff_snapshot = is_handoff_snapshot_invocation(&args);
    match parse_cli(args).map(|(_, mode)| mode).inspect(|mode| arm_deadline(start, mode)) {
        Some(Mode::PostBuildHygiene { config, skill_dir }) => {
            fw_hooks::post_build_hygiene::run(config.as_deref(), skill_dir.as_deref());
        }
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
            if let Some(mut output) = auto_refill::advisory(&skill_dir) {
                fw_hooks::output_spill::spill_hook_envelope_context(
                    &mut output,
                    None,
                    "auto_refill",
                    Some(&skill_dir),
                );
                let output = auto_refill::host_reply(output, io::stdin().lock());
                write_stdout_safe(io::stdout().lock(), output.to_string().as_bytes());
            }
        }
        Some(Mode::RagInject { config, skill_dir }) => {
            rag_inject::run(config.as_deref(), skill_dir.as_deref());
        }
        Some(Mode::LessonPromptInject { config, skill_dir }) => {
            lesson_prompt_inject::run(config.as_deref(), skill_dir.as_deref());
        }
        Some(Mode::PolymathResearch { config, skill_dir }) => {
            polymath_research::run(config.as_deref(), skill_dir.as_deref());
        }
        Some(Mode::HandoffSnapshot { config, skill_dir }) => {
            handoff_snapshot::run(config.as_deref(), skill_dir.as_deref());
        }
        Some(Mode::ChildCheckpoint { config, skill_dir }) => {
            child_checkpoint::run(config.as_deref(), skill_dir.as_deref());
        }
        None => {
            let _ = writeln!(
                io::stderr().lock(),
                "usage:\n  \
                 fw-hook-shim --config PATH --module guard_paths|guard_protected_branches|guard_commands|prompt_cache_guard|surgical_read_guard|write_security_scan\n  \
                 fw-hook-shim --module usage_hook --skill-dir DIR [--compact]\n  \
                 fw-hook-shim --module usage_statusline --skill-dir DIR [--quiet] [--wrap] [--compact]\n  \
                 fw-hook-shim --module dispatch_gate_hook --skill-dir DIR\n  \
                 fw-hook-shim --module auto_refill --skill-dir DIR\n  \
                 fw-hook-shim --module rag_inject [--config PATH] [--skill-dir DIR]\n  \
                 fw-hook-shim --module lesson_prompt_inject [--config PATH] [--skill-dir DIR]\n  \
                 fw-hook-shim --module polymath_research [--config PATH] [--skill-dir DIR]\n  \
                 fw-hook-shim --module handoff_snapshot [--config PATH] [--skill-dir DIR]\n  \
                 fw-hook-shim --module child_checkpoint [--config PATH] [--skill-dir DIR]"
            );
            // Claude Code treats exit 2 on PreCompact as a compaction block; never exit 2
            // on CLI usage errors when invoked for handoff_snapshot.
            std::process::exit(if is_handoff_snapshot { 1 } else { 2 });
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

    #[test]
    fn handoff_snapshot_invocation_detection_matches_separate_and_equals_forms() {
        let os = |items: &[&str]| items.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        assert!(is_handoff_snapshot_invocation(&os(&[
            "--module",
            "handoff_snapshot",
            "--bogus"
        ])));
        assert!(is_handoff_snapshot_invocation(&os(&[
            "--module=handoff_snapshot"
        ])));
        assert!(!is_handoff_snapshot_invocation(&os(&[
            "--module",
            "guard_commands"
        ])));
    }
}
