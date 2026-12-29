//! Reserve worktrees atomically, without holding a mutex across Git or socket I/O.
use super::{Arc, Mutex, Response, error};
use std::collections::HashSet;

#[derive(Default)]
pub(crate) struct Activity(Mutex<State>);

#[derive(Default)]
struct State {
    verifying: Option<String>,
    removing: HashSet<String>,
}

pub(crate) enum Permit {
    Verify(Arc<Activity>),
    Remove(Arc<Activity>, String),
}

impl Activity {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn verify(self: &Arc<Self>, id: &str) -> Result<Permit, Response> {
        #[cfg(windows)]
        let normalized = id.to_ascii_lowercase();
        #[cfg(windows)]
        let id = normalized.as_str();
        let mut state = self.lock();
        if state.removing.contains(id) {
            return Err(error(409, "removal_in_progress"));
        }
        if state.verifying.is_some() {
            return Err(error(503, "verify_at_capacity"));
        }
        state.verifying = Some(id.to_owned());
        Ok(Permit::Verify(self.clone()))
    }

    pub(crate) fn remove(self: &Arc<Self>, id: &str) -> Result<Permit, Response> {
        #[cfg(windows)]
        let normalized = id.to_ascii_lowercase();
        #[cfg(windows)]
        let id = normalized.as_str();
        let mut state = self.lock();
        if state.verifying.as_deref() == Some(id) {
            return Err(error(409, "verification_in_progress"));
        }
        if !state.removing.insert(id.to_owned()) {
            return Err(error(409, "removal_in_progress"));
        }
        Ok(Permit::Remove(self.clone(), id.to_owned()))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        match self {
            Self::Verify(activity) => activity.lock().verifying = None,
            Self::Remove(activity, id) => {
                activity.lock().removing.remove(id);
            }
        }
    }
}
