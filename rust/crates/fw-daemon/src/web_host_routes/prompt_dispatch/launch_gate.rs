//! ESTOP check made just before a provider or worker starts.

use super::*;

/// ESTOP is on, or its state cannot be read. Without a thread store there is no
/// state directory to hold it.
pub(in super::super) fn estopped(config: &WebHostConfig) -> bool {
    config.prompt_threads.as_ref().is_some_and(|threads| {
        threads.lock().map_or(true, |store| crate::estop::active(store.state_dir()))
    })
}
