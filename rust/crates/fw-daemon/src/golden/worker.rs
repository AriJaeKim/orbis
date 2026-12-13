use super::{
    Result, UNAVAILABLE,
    provenance::{self, Install},
    rank::Output,
    runner::Request,
};
use std::{process::ExitCode, time::Instant};

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use super::linux as platform;

// No weaker fallback on Windows: a job or AppContainer alone cannot prove
// syscall attribution and handle confinement. Validation remains available.
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
mod platform {
    use super::*;
    pub fn invoke(_: &Install, _: Option<&Request<'_>>, _: Instant) -> Result<Option<Output>> {
        Err(UNAVAILABLE)
    }
    pub fn child() -> ExitCode {
        ExitCode::FAILURE
    }
}

pub fn probe(install: &Install, until: Instant) -> Result<()> {
    let deadline = until
        .min(Instant::now() + std::time::Duration::from_millis(super::limits::WORKER_DEADLINE_MS));
    match platform::invoke(install, None, deadline) {
        Ok(None) => Ok(()),
        _ => Err(UNAVAILABLE),
    }
}
pub fn run(install: &Install, request: &Request<'_>, stop: Instant) -> Result<Output> {
    platform::invoke(install, Some(request), stop)?.ok_or(super::HELD)
}
pub fn worker_main() -> ExitCode {
    provenance::retain();
    platform::child()
}

// The adapter has no I/O capabilities. The only broker operation records
// an attempted effect on the private channel and then denies it.
#[cfg(any(target_os = "linux", test))]
pub const VIOLATION: u8 = b'V';

#[cfg(any(target_os = "linux", test))]
pub fn monitor(ready: &[u8], bytes: &[u8], closed: bool) -> Result<bool> {
    let complete = bytes.strip_prefix(ready);
    match complete {
        Some([DONE]) => Ok(true),
        Some([VIOLATION, ..]) => Err(super::HELD),
        _ if !closed && ready.starts_with(bytes) => Ok(bytes == ready),
        _ => Err(super::HELD),
    }
}

#[cfg(any(target_os = "linux", test))]
pub const DONE: u8 = b'D';

#[cfg(any(target_os = "linux", test))]
pub fn deny_effect(channel: &mut impl std::io::Write) -> Result<()> {
    channel.write_all(&[VIOLATION]).map_err(|_| super::HELD)?;
    Err(super::HELD)
}
