//! Lets a committed restart end work that would otherwise block a worker thread.
//!
//! Prompt executors and hook timers run on the thread that admitted them, so the thread
//! carries the gate. [`AdmissionGate::interrupt`] then ends their wait.
#![forbid(unsafe_code)]

use super::admission::AdmissionGate;
use fw_meters::ChildGuard;
use std::{cell::RefCell, io, process::ExitStatus};

thread_local! {
    static GATE: RefCell<Option<AdmissionGate>> = const { RefCell::new(None) };
}

/// Ties the current thread to `gate` for the rest of its life.
pub(crate) fn install(gate: &AdmissionGate) {
    GATE.set(Some(gate.clone()));
}

/// True once a restart has interrupted the work of this thread.
pub(crate) fn thread_interrupted() -> bool {
    GATE.with_borrow(|gate| gate.as_ref().is_some_and(AdmissionGate::is_interrupted))
}

/// [`ChildGuard::try_wait_exited`], or an error once a restart interrupts this thread.
/// The caller stops the child on any error.
pub(crate) fn try_wait_exited(child: &mut ChildGuard) -> io::Result<Option<ExitStatus>> {
    if thread_interrupted() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "daemon is restarting",
        ));
    }
    child.try_wait_exited()
}
