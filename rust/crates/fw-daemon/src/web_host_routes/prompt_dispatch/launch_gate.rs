//! ESTOP check made just before a provider or worker starts.

use super::*;

/// The state directory that holds ESTOP, found as at admission: the core directory,
/// then the thread store, then the routing toggles. `Err` when the store is unreadable.
pub(in super::super) fn estop_dir(config: &WebHostConfig) -> Result<Option<std::path::PathBuf>, ()> {
    if let Some(dir) = &config.core_dir {
        return Ok(Some(dir.clone()));
    }
    Ok(config.prompt_state_dir()?.or_else(|| {
        config.task_routing_toggles.as_ref().map(|store| store.state_dir().to_owned())
    }))
}

/// ESTOP is on, or its state cannot be read. Without any state directory there is
/// nothing that could hold it.
pub(in super::super) fn estopped(config: &WebHostConfig) -> bool {
    estop_dir(config).map_or(true, |dir| dir.is_some_and(|dir| crate::estop::active(&dir)))
}
