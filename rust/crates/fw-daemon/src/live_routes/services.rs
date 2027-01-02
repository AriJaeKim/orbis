//! `LiveServices` dependency container and bounded `/v1/live` snapshot cache state.
use super::fleet_peers::FleetPeersBackend;
use super::hardware::HardwareProbeBackend;
use super::helpers::MIB_BYTES;
use super::live_cache::LiveBody;
use super::probes::{ProviderTestBackend, ServiceProbeBackend};
use super::prs::PrSnapshotBackend;
use super::rag::RagBackend;
use crate::schedules::ScheduleAccess;
use crate::toggles::ToggleStore;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, Weak, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant, SystemTime};

/// Short TTL (milliseconds) for the bounded in-memory `/v1/live` snapshot cache.
pub const LIVE_SNAPSHOT_CACHE_TTL_MS: u64 = 1_500;
/// Duration corresponding to [`LIVE_SNAPSHOT_CACHE_TTL_MS`].
pub const LIVE_SNAPSHOT_CACHE_TTL: Duration = Duration::from_millis(LIVE_SNAPSHOT_CACHE_TTL_MS);
/// An expired snapshot this young is served once more while its replacement is built.
/// It must exceed the dashboard's five-second poll. Mutations and file changes never wait.
pub(super) const LIVE_SNAPSHOT_STALE_WINDOW: Duration = Duration::from_secs(10);
/// Maximum serialized `/v1/live` body bytes retained in the in-memory snapshot cache (4 MiB).
pub(super) const MAX_LIVE_SNAPSHOT_CACHE_BYTES: usize = 4 * MIB_BYTES;

type FileStatStamp = Option<(u64, Option<SystemTime>)>;

fn file_stat_stamp(path: &Path) -> FileStatStamp {
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LiveSnapshotFingerprint {
    daemon_dir: Option<PathBuf>,
    skill_dir: Option<PathBuf>,
    fw_dir: Option<PathBuf>,
    lessons_path: Option<PathBuf>,
    policy_dir: Option<PathBuf>,
    active_prompts: Option<usize>,
    has_schedules: bool,
    toggles_stamp: FileStatStamp,
    team_gate_stamp: FileStatStamp,
    gate_queue_stamp: FileStatStamp,
    hooks_toggles_stamp: FileStatStamp,
    hook_config_stamps: [FileStatStamp; 2],
    t3_schedules_stamp: FileStatStamp,
    rag_index_stamp: FileStatStamp,
    lessons_stamp: FileStatStamp,
    file_policy_stamp: FileStatStamp,
    rag_policy_stamp: FileStatStamp,
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input to the cache key"
)]
pub(super) fn build_live_snapshot_fingerprint(
    effective_daemon_dir: Option<&Path>,
    effective_skill_dir: Option<&Path>,
    effective_fw_dir: Option<&Path>,
    effective_lessons_path: Option<&Path>,
    effective_policy_dir: Option<&Path>,
    toggles: Option<&ToggleStore>,
    live: Option<&LiveServices>,
    schedules: Option<&ScheduleAccess>,
    active_prompts: Option<usize>,
) -> LiveSnapshotFingerprint {
    let toggles_stamp = toggles.map(|store| file_stat_stamp(&store.path())).unwrap_or(None);
    let team_gate_stamp = effective_daemon_dir
        .map(|dir| file_stat_stamp(&dir.join("team_gate.json")))
        .unwrap_or(None);
    let gate_queue_stamp = effective_daemon_dir
        .map(|dir| file_stat_stamp(&dir.join("gates").join("queue.json")))
        .unwrap_or(None);
    let hooks_toggles_stamp = effective_daemon_dir
        .map(|dir| file_stat_stamp(&dir.join(crate::web_host_routes::HOOKS_TOGGLES_FILE_NAME)))
        .unwrap_or(None);
    let t3_schedules_stamp = live
        .and_then(|s| s.t3_schedules_path.as_deref())
        .map(file_stat_stamp)
        .or_else(|| {
            effective_daemon_dir.map(|dir| file_stat_stamp(&dir.join("t3_schedules.json")))
        })
        .unwrap_or(None);
    let rag_index_stamp = live
        .and_then(|s| s.rag.as_ref()?.sync_path())
        .map(file_stat_stamp)
        .unwrap_or_else(|| {
            live.map_or(effective_fw_dir, LiveServices::rag_root)
                .and_then(|dir| file_stat_stamp(&dir.join("index/symbols.sqlite3")))
        });
    let lessons_stamp = effective_lessons_path.map(file_stat_stamp).unwrap_or(None);
    let file_policy_stamp = effective_policy_dir
        .map(|dir| file_stat_stamp(&dir.join("file-policy.json")))
        .unwrap_or(None);
    let rag_policy_stamp = effective_policy_dir
        .map(|dir| file_stat_stamp(&dir.join(crate::dynamic_rag::DYNAMIC_RAG_POLICY_FILE_NAME)))
        .unwrap_or(None);
    LiveSnapshotFingerprint {
        daemon_dir: effective_daemon_dir.map(Path::to_path_buf),
        skill_dir: effective_skill_dir.map(Path::to_path_buf),
        fw_dir: effective_fw_dir.map(Path::to_path_buf),
        lessons_path: effective_lessons_path.map(Path::to_path_buf),
        policy_dir: effective_policy_dir.map(Path::to_path_buf),
        has_schedules: matches!(schedules, Some(ScheduleAccess::Ready(_) | ScheduleAccess::EditOnly(_))),
        active_prompts,
        toggles_stamp,
        team_gate_stamp,
        gate_queue_stamp,
        hooks_toggles_stamp,
        hook_config_stamps: ["hooks-config.json", "hooks-guard-config.json"]
            .map(|name| effective_fw_dir.and_then(|dir| file_stat_stamp(&dir.join(name)))),
        t3_schedules_stamp,
        rag_index_stamp,
        lessons_stamp,
        file_policy_stamp,
        rag_policy_stamp,
    }
}

#[derive(Debug, Clone)]
pub(super) struct CachedLiveSnapshot {
    pub(super) cached_at: Instant,
    pub(super) generation: u64,
    pub(super) fingerprint: LiveSnapshotFingerprint,
    pub(super) snap_status: Value,
    pub(super) snap_providers: Value,
    pub(super) body: Arc<LiveBody>,
}

/// The sampler never owns the service or waits for a live request.
struct CacheTrim {
    cache: Weak<Mutex<LiveSnapshotCacheState>>,
    shedding: Arc<AtomicBool>,
}

impl crate::resource_telemetry::LiveTrim for CacheTrim {
    fn set(&self, held: bool) {
        self.shedding.store(held, Ordering::Release);
    }

    fn try_trim(&self) {
        let Some(cache) = self.cache.upgrade() else { return };
        let Ok(guard) = cache.try_lock() else { return };
        let body = guard.entry.as_ref().map(|e| e.body.clone());
        drop(guard);
        if let Some(body) = body {
            body.trim_if_held();
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct LiveSnapshotCacheState {
    pub(super) generation: u64,
    pub(super) entry: Option<CachedLiveSnapshot>,
    builds: Vec<std::sync::Weak<SnapshotBuild>>,
    pub(super) hits: u64,
    pub(super) misses: u64,
}

/// Concurrent misses for the same inputs wait for one producer. No cache
/// mutex is held during disk or probe work. Failed builds release waiters too.
#[derive(Debug)]
pub(super) struct SnapshotBuild {
    pub(super) generation: u64,
    fingerprint: LiveSnapshotFingerprint,
    status: Value,
    providers: Value,
    result: Arc<SnapshotResult>,
}

pub(super) enum SnapshotRequest {
    Produce(Arc<SnapshotBuild>),
    Wait(Arc<SnapshotResult>),
}

#[derive(Debug, Default)]
pub(super) struct SnapshotResult {
    state: Mutex<BuildState>,
    ready: Condvar,
}

#[derive(Debug, Default, Clone)]
pub(super) enum BuildState {
    #[default]
    Pending,
    Complete(Arc<LiveBody>),
    Cancelled,
}

impl SnapshotResult {
    pub(super) fn wait(&self, timeout: Duration) -> BuildState {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (state, _) = self
            .ready
            .wait_timeout_while(state, timeout, |s| matches!(s, BuildState::Pending))
            .unwrap_or_else(|e| e.into_inner());
        state.clone()
    }

    fn finish(&self, outcome: BuildState) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*state, BuildState::Pending) {
            *state = outcome;
            self.ready.notify_all();
        }
    }
}

impl Drop for SnapshotBuild {
    fn drop(&mut self) {
        // Only the producer owns the build. Wake its waiters even on unwinding.
        self.result.finish(BuildState::Cancelled);
    }
}

pub(super) enum Hit {
    Fresh(Arc<LiveBody>),
    /// Usable now, but a replacement is due. `status_changed` parts must be replaced first.
    Stale {
        body: Arc<LiveBody>,
        status_changed: bool,
    },
}

impl LiveSnapshotCacheState {
    pub(super) fn hit(
        &mut self,
        fp: &LiveSnapshotFingerprint,
        status: &Value,
        providers: &Value,
        ttl: Duration,
        stale_window: Duration,
    ) -> Option<Hit> {
        let entry = self.entry.as_ref()?;
        let age = entry.cached_at.elapsed();
        if entry.generation != self.generation
            || age >= ttl.max(stale_window)
            || entry.fingerprint != *fp
            || entry.snap_providers != *providers
        {
            return None;
        }
        let status_changed = entry.snap_status != *status;
        let body = Arc::clone(&entry.body);
        self.hits = self.hits.saturating_add(1);
        Some(if status_changed || age >= ttl {
            Hit::Stale { body, status_changed }
        } else {
            Hit::Fresh(body)
        })
    }

    pub(super) fn build(
        &mut self,
        fp: &LiveSnapshotFingerprint,
        status: &Value,
        providers: &Value,
    ) -> SnapshotRequest {
        self.builds.retain(|b| b.strong_count() > 0);
        if let Some(build) = self.builds.iter().filter_map(|b| b.upgrade()).find(|b| {
            b.generation == self.generation
                && b.fingerprint == *fp
                && b.status == *status
                && b.providers == *providers
        }) {
            return SnapshotRequest::Wait(Arc::clone(&build.result));
        }
        let build = Arc::new(SnapshotBuild {
            generation: self.generation,
            fingerprint: fp.clone(),
            status: status.clone(),
            providers: providers.clone(),
            result: Arc::default(),
        });
        self.builds.push(Arc::downgrade(&build));
        self.misses = self.misses.saturating_add(1);
        SnapshotRequest::Produce(build)
    }

    pub(super) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entry = None;
        for build in self.builds.drain(..).filter_map(|b| b.upgrade()) {
            build.result.finish(BuildState::Cancelled);
        }
    }

    pub(super) fn publish(&mut self, build: Arc<SnapshotBuild>, body: &Arc<LiveBody>) {
        if self.generation != build.generation {
            return;
        }
        // Waiters own only the result. Dropping the producer before releasing
        // this lock prevents later requests from joining an oversized response.
        let retain = body.full.len() <= MAX_LIVE_SNAPSHOT_CACHE_BYTES;
        if !retain && Arc::strong_count(&build.result) == 1 {
            return;
        }
        build.result.finish(BuildState::Complete(Arc::clone(body)));
        if retain {
            self.entry = Some(CachedLiveSnapshot {
                cached_at: Instant::now(),
                generation: build.generation,
                fingerprint: build.fingerprint.clone(),
                snap_status: build.status.clone(),
                snap_providers: build.providers.clone(),
                body: Arc::clone(body),
            });
        }
    }

    #[cfg(test)]
    pub(super) fn has_waiter(&self) -> bool {
        self.builds
            .iter()
            .filter_map(|b| b.upgrade())
            .any(|build| Arc::strong_count(&build.result) > 1)
    }
}

/// Optional live/RAG/provider-test/export-import/service-probe/hardware/pr-snapshot/fleet backends wired into HTTP.
#[derive(Clone)]
pub struct LiveServices {
    pub(crate) worktree_activity: Arc<crate::worktree_activity::Activity>,
    pub(crate) colab: Option<Arc<dyn crate::colab_routes::ColabController>>,
    pub(crate) runtime_capabilities: Option<crate::runtime_capabilities::RuntimeCapabilities>,
    pub(crate) bridge_userdata: Option<PathBuf>,
    pub provider_tester: Option<Arc<dyn ProviderTestBackend>>,
    pub rag: Option<Arc<dyn RagBackend>>,
    /// Root selected for this profile's vector reads and writes at startup.
    pub(crate) rag_root: Option<PathBuf>,
    pub export_import: Option<Arc<crate::export_import_routes::ExportImportConfig>>,
    pub service_prober: Option<Arc<dyn ServiceProbeBackend>>,
    pub hardware_prober: Option<Arc<dyn HardwareProbeBackend>>,
    pub pr_snapshot: Option<Arc<dyn PrSnapshotBackend>>,
    pub fleet_peers: Option<Arc<dyn FleetPeersBackend>>,
    pub daemon_dir: Option<PathBuf>,
    pub skill_dir: Option<PathBuf>,
    pub fw_dir: Option<PathBuf>,
    pub t3_schedules_path: Option<PathBuf>,
    pub coach_lessons_path: Option<PathBuf>,
    pub(crate) coach: Option<Arc<crate::runtime::coach::Runner>>,
    pub skills_dirs: Vec<PathBuf>,
    pub(crate) skill_repo: Option<PathBuf>,
    pub worktree_roots: Vec<PathBuf>,
    pub collab_md_path: Option<PathBuf>,
    pub(crate) sync: Arc<crate::rag_indexer::SyncJob>,
    pub(crate) rebuild: Arc<crate::rag_rebuild::Rebuild>,
    pub(crate) t3_view: Arc<crate::t3_handoff::ViewCache>,
    pub(super) shedding: Arc<AtomicBool>,
    pub(super) snapshot_cache: Arc<Mutex<LiveSnapshotCacheState>>,
    pub(super) snapshot_cache_ttl: Duration,
    pub(super) snapshot_stale_window: Duration,
}

impl Default for LiveServices {
    fn default() -> Self {
        Self {
            colab: None,
            provider_tester: None,
            rag: None,
            rag_root: None,
            export_import: None,
            runtime_capabilities: None,
            bridge_userdata: None,
            service_prober: None,
            hardware_prober: None,
            pr_snapshot: None,
            fleet_peers: None,
            worktree_activity: Arc::default(),
            daemon_dir: None,
            skill_dir: None,
            fw_dir: None,
            t3_schedules_path: None,
            coach_lessons_path: None,
            coach: None,
            skills_dirs: Vec::new(),
            skill_repo: None,
            worktree_roots: Vec::new(),
            collab_md_path: None,
            sync: Arc::default(),
            rebuild: Arc::default(),
            t3_view: Arc::default(),
            shedding: Arc::default(),
            snapshot_cache: Arc::new(Mutex::new(LiveSnapshotCacheState::default())),
            snapshot_cache_ttl: LIVE_SNAPSHOT_CACHE_TTL,
            snapshot_stale_window: LIVE_SNAPSHOT_STALE_WINDOW,
        }
    }
}

impl LiveServices {
    pub fn new() -> Self {
        Self::default()
    }

    /// Invalidate any cached `/v1/live` snapshot so the next poll
    /// recomputes fresh state immediately (e.g. after a mutating route succeeds).
    pub fn invalidate_live_cache(&self) {
        self.cache().invalidate();
    }

    pub(crate) fn live_trim(&self) -> Arc<dyn crate::resource_telemetry::LiveTrim> {
        Arc::new(CacheTrim {
            cache: Arc::downgrade(&self.snapshot_cache),
            shedding: self.shedding.clone(),
        })
    }

    pub(super) fn cache(&self) -> std::sync::MutexGuard<'_, LiveSnapshotCacheState> {
        self.snapshot_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn with_snapshot_cache_ttl(mut self, ttl: Duration) -> Self {
        self.snapshot_cache_ttl = ttl;
        self.snapshot_stale_window = Duration::ZERO;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_stale_window(mut self, ttl: Duration, window: Duration) -> Self {
        self.snapshot_cache_ttl = ttl;
        self.snapshot_stale_window = window;
        self
    }

    #[cfg(test)]
    pub(crate) fn snapshot_cache_stats(&self) -> (u64, u64) {
        let guard = self.cache();
        (guard.hits, guard.misses)
    }

    #[cfg(test)]
    pub(crate) fn with_provider_tester(mut self, tester: Arc<dyn ProviderTestBackend>) -> Self {
        self.provider_tester = Some(tester);
        self
    }

    pub(crate) fn rag_root(&self) -> Option<&Path> {
        // Standalone callers can supply an explicit store without a daemon profile.
        self.rag_root
            .as_deref()
            .or(self.fw_dir.as_deref())
            .or(self.daemon_dir.as_deref())
    }

    pub fn with_rag(mut self, rag: Arc<dyn RagBackend>) -> Self {
        self.rag = Some(rag);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_export_import(
        mut self,
        export_import: Arc<crate::export_import_routes::ExportImportConfig>,
    ) -> Self {
        self.export_import = Some(export_import);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_service_prober(mut self, prober: Arc<dyn ServiceProbeBackend>) -> Self {
        self.service_prober = Some(prober);
        self
    }

    pub fn with_hardware_prober(mut self, prober: Arc<dyn HardwareProbeBackend>) -> Self {
        self.hardware_prober = Some(prober);
        self
    }

    pub fn with_pr_snapshot(mut self, backend: Arc<dyn PrSnapshotBackend>) -> Self {
        self.pr_snapshot = Some(backend);
        self
    }

    pub fn with_fleet_peers(mut self, fleet_peers: Arc<dyn FleetPeersBackend>) -> Self {
        self.fleet_peers = Some(fleet_peers);
        self
    }

    #[must_use]
    pub(crate) fn without_fleet_peers(&self) -> Self {
        let mut copy = self.clone();
        copy.fleet_peers = None;
        copy
    }

    pub fn with_daemon_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.daemon_dir = Some(path.into());
        self
    }

    pub fn with_skill_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.skill_dir = Some(path.into());
        self
    }

    pub fn with_fw_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.fw_dir = Some(path.into());
        self
    }

    #[cfg(test)]
    pub(crate) fn with_t3_schedules_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.t3_schedules_path = Some(path.into());
        self
    }

    pub fn with_coach_lessons_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.coach_lessons_path = Some(path.into());
        self
    }

    pub fn with_skills_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.skills_dirs = dirs;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_worktree_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.worktree_roots = roots;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_collab_md_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.collab_md_path = Some(path.into());
        self
    }
}
