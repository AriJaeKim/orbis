impl CustomScriptsError {
    /// Stable machine-readable error code for HTTP responses.
    pub const fn http_status_and_code(&self) -> (u16, &'static str) {
        match self {
            Self::InvalidInput(code) => (400, code),
            Self::PathForbidden(code) => (403, code),
            Self::DuplicateId => (409, "script_already_exists"),
            Self::NotFound => (404, "script_not_found"),
            Self::CapacityFull => (409, "script_registry_full"),
            Self::ConfirmationRequired => (403, "script_confirmation_required"),
            Self::ScriptDisabled => (403, "script_disabled"),
            Self::ConcurrencyLimit => (429, "script_concurrency_limit"),
            Self::ExecutionFailed(_) | Self::ExecutionWaitFailed { .. } => {
                (500, "script_execution_failed")
            }
            Self::StoreUnavailable(_) => (503, "script_store_unavailable"),
        }
    }
}

struct ActiveRunGuard(Arc<AtomicUsize>);

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct StoreWriteGuard<'a> {
    _sidecar: fw_core::storage::SidecarLock,
    _mutex: std::sync::MutexGuard<'a, ()>,
}

/// Persistent store and shell-free executor for custom scripts.
#[derive(Clone, Debug)]
pub struct CustomScriptsStore {
    state_dir: PathBuf,
    file_path: PathBuf,
    lock_path: PathBuf,
    default_scripts_dir: PathBuf,
    lock: Arc<Mutex<()>>,
    active_runs: Arc<AtomicUsize>,
}
