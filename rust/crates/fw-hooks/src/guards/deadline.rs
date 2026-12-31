//! Deadline policy for the one-shot shim. The watchdog never waits on stdin or config.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

static ENFORCING: AtomicBool = AtomicBool::new(false);

pub fn set_enforcing(value: bool) {
    ENFORCING.store(value, Ordering::Relaxed);
}

pub fn enforcing() -> bool {
    ENFORCING.load(Ordering::Relaxed)
}

pub fn initial_timeout_policy(cli: &GuardCli) -> bool {
    match cli.module.as_str() {
        surgical_read_guard::MODULE_NAME | prompt_cache_guard::MODULE_NAME => false,
        write_security_scan::MODULE_NAME => require_bloom_for_runner(),
        _ => true,
    }
}

pub(super) fn read_input(
    cli: &GuardCli,
    cfg: &Config,
    reader: impl Read,
    data: &mut Vec<u8>,
) -> io::Result<usize> {
    let mut input = reader.take((cfg.input_limit + 1) as u64);
    // A host may send an event and leave the pipe open. Observe the routing
    // field before waiting for EOF, without treating nested prompt text as a tool.
    if cli.module == prompt_cache_guard::MODULE_NAME && cfg.opts["strict"] == true {
        let mut chunk = [0; 8192];
        loop {
            match input.read(&mut chunk) {
                Ok(0) => break Ok(data.len()),
                Ok(n) => {
                    data.extend_from_slice(&chunk[..n]);
                    if chunk[..n].contains(&b'"') {
                        let (_, submit, pre_tool) = crate::event::inspect_prefix(data);
                        if pre_tool || submit {
                            set_enforcing(pre_tool);
                            break input.read_to_end(data);
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(e),
            }
        }
    } else {
        input.read_to_end(data)
    }
}

#[cfg(test)]
thread_local! {
    static RUNNER_REQUIRE_BLOOM_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

pub(super) fn require_bloom_for_runner() -> bool {
    #[cfg(test)]
    if let Some(override_val) = RUNNER_REQUIRE_BLOOM_OVERRIDE.with(std::cell::Cell::get) {
        return override_val;
    }
    write_security_scan::require_bloom_enabled(&|k| std::env::var(k).ok())
}

#[cfg(test)]
pub(crate) fn run_with_reader_env(
    cli: &GuardCli,
    reader: impl Read,
    env_get: &impl Fn(&str) -> Option<String>,
) -> String {
    struct ResetGuard(Option<bool>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            RUNNER_REQUIRE_BLOOM_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let next = Some(write_security_scan::require_bloom_enabled(env_get));
    let prev = RUNNER_REQUIRE_BLOOM_OVERRIDE.with(|cell| cell.replace(next));
    let _reset = ResetGuard(prev);
    run_with_reader(cli, reader)
}
