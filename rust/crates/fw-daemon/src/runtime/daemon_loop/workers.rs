//! Background workers that start before the session service exists.
#![forbid(unsafe_code)]

use super::startup::Site;
use crate::{
    colab_keepwarm::ColabKeepWarmWorker,
    feature_requests::{
        DEFAULT_FR_DISPATCH_INTERVAL, FeatureRequestDispatcher, FeatureRequestDispatcherWorker,
    },
    hook_timers::{HookTimerAccess, HookTimerWorker},
    http::LoopbackServer,
    phone_pwa::PhonePwaServer,
    rag_indexer::{AutoSyncWorker, SyncJob},
    resource_telemetry::Background,
    runtime::{admission::AdmissionGate, phone_pwa::PhonePwaWorker},
};
use std::{io, path::PathBuf, sync::Arc};

/// Running workers. Fields drop in order, so the last one started stops first when a
/// later startup step fails.
pub(super) struct EarlyWorkers {
    pub(super) colab_keepwarm: Option<ColabKeepWarmWorker>,
    pub(super) feature_requests: Option<FeatureRequestDispatcherWorker>,
    pub(super) rag_auto_sync: Option<AutoSyncWorker>,
    pub(super) hook_timers: Option<HookTimerWorker>,
    pub(super) phone_pwa: Option<PhonePwaWorker>,
}

pub(super) struct WorkerInputs<'a> {
    pub(super) site: Site<'a>,
    pub(super) http: Option<&'a LoopbackServer>,
    pub(super) phone_pwa: Option<PhonePwaServer>,
    pub(super) hook_timer_access: &'a HookTimerAccess,
    pub(super) rag_auto_sync_plan: Option<(Arc<SyncJob>, PathBuf)>,
    pub(super) rag_root: PathBuf,
    pub(super) fr_dispatcher: Option<&'a Arc<FeatureRequestDispatcher>>,
    pub(super) background: &'a Background,
    pub(super) gate: &'a AdmissionGate,
}

pub(super) fn spawn(inputs: WorkerInputs<'_>) -> io::Result<EarlyWorkers> {
    let Site { dir, options, .. } = inputs.site;
    let gate = inputs.gate;
    let phone_pwa = inputs
        .phone_pwa
        .map(|server| server.with_devices(dir, options.environment))
        .map(PhonePwaWorker::spawn)
        .transpose()?;
    let hook_timers = inputs
        .hook_timer_access
        .service()
        .filter(|_| !options.shared_state)
        .map(|service| {
            HookTimerWorker::spawn_gated(
                Arc::clone(service),
                options.hook_timers.tick_interval,
                gate.clone(),
            )
        })
        .transpose()?;
    let rag_root = inputs.rag_root;
    let rag_auto_sync = inputs
        .rag_auto_sync_plan
        .filter(|(state, _)| state.prepare_worker(options.shared_state, inputs.background))
        .map(|(state, path)| {
            AutoSyncWorker::spawn(
                state,
                path,
                rag_root,
                crate::dynamic_rag::RagPolicyStore::new(dir),
                crate::host::ram_percent,
            )
        })
        .transpose()?;
    let feature_requests = inputs
        .fr_dispatcher
        .filter(|_| !options.shared_state)
        .map(|dispatcher| {
            FeatureRequestDispatcherWorker::spawn_gated(
                Arc::clone(dispatcher),
                DEFAULT_FR_DISPATCH_INTERVAL,
                gate.clone(),
            )
        })
        .transpose()?;
    let colab_keepwarm = if !options.shared_state && options.colab_keepwarm.enabled {
        inputs
            .http
            .and_then(|server| server.colab_controller().cloned())
            .map(|controller| {
                ColabKeepWarmWorker::spawn_for_dir(
                    controller,
                    options.colab_keepwarm.clone(),
                    dir.to_path_buf(),
                )
            })
            .transpose()?
    } else {
        None
    };
    Ok(EarlyWorkers { colab_keepwarm, feature_requests, rag_auto_sync, hook_timers, phone_pwa })
}
