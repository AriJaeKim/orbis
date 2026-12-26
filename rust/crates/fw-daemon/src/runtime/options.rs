use super::{
    DEFAULT_HTTP_PORT, DelegateRunnerConfig, HttpConfig, LicenseConfig, PhonePwaRuntimeConfig,
    RuntimeEnvironment, STAGING_DEFAULT_HTTP_PORT, WEB_HOST_CONFIG_KEY, WebHostRuntimeConfig,
    config::{
        TOKEN_ECONOMICS_SUMMARY_ENV, load_skill_config, load_worktree_config, token_economics_path,
    },
    paths::default_runtime_fw_dir,
    resolve_skill_dir_for_state_dir,
};
use crate::{
    colab_keepwarm::ColabKeepWarmConfig,
    harness_api::HarnessConfig,
    hook_timers::HookTimerConfig,
    schedules::{ScheduleConfig, ScheduleResourceLimits},
    slot_refill_publisher,
    storage::{invalid, read},
    t3_quota::T3QuotaConfig,
    web_host_routes::WEB_UI_DIR_ENV,
    worktrees::WorktreeConfig,
};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

const DASHBOARD_PORT: u16 = 39180;

#[derive(Default)]
pub struct RunOverrides {
    pub staging: bool,
    pub shared_state: bool,
    pub demo: bool,
    /// Explicit --web enables the dashboard for this run only.
    pub web: bool,
    pub port: Option<u16>,
    pub config: Option<PathBuf>,
    pub web_index: Option<PathBuf>,
}

impl RunOverrides {
    /// The replacement started after a restart only keeps `--staging`.
    fn relaunch_plan(&self) -> Option<super::RelaunchPlan> {
        let one_off = self.shared_state
            || self.demo
            || self.web
            || self.port.is_some()
            || self.config.is_some()
            || self.web_index.is_some();
        if one_off {
            return None;
        }
        Some(super::RelaunchPlan {
            runner: std::env::current_exe().ok()?,
            staging: self.staging,
        })
    }
}

/// Everything [`super::run_with_options`] needs beyond the poll. `Default` is the plain daemon.
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub http: HttpConfig,
    /// Runtime environment reported by `/v1/health`, `/v1/status`, and `status.json`
    /// (`Production` by default; `Staging` when `--staging` is active).
    pub environment: RuntimeEnvironment,
    /// Secondary staging process sharing the primary data directory.
    pub shared_state: bool,
    /// Explicit zero-key synthetic Demo mode (`--demo`). Never writes real user stores.
    pub demo_mode: bool,
    /// Sole state directory allowed to run Coach. Isolated callers can supply their own.
    pub coach_daemon_dir: Option<PathBuf>,
    /// Served sanitized at `/v1/providers` when the HTTP API is enabled.
    pub providers: Value,
    /// Opt-in Phone PWA & attachment delivery server config (disabled by default).
    pub phone_pwa: PhonePwaRuntimeConfig,
    /// Optional provider instance ID overrides for `GET /v1/integrations/t3/quota-source`.
    pub t3_quota: T3QuotaConfig,
    /// Opt-in `/v1/worktrees` service (disabled by default; needs the HTTP API).
    pub worktrees: WorktreeConfig,
    /// Opt-in live [`SubprocessAgentRunner`](crate::subprocess_runner::SubprocessAgentRunner) config for `/v1/delegates` (disabled by default).
    pub delegate_runner: DelegateRunnerConfig,
    pub delegate_logs_enabled: bool,
    pub verify_endpoint_enabled: bool,
    /// Opt-in `/v1/prs` PR/CI watch with its background `gh` poll
    /// (`pr_watch.enabled: true`; off by default).
    pub pr_watch_enabled: bool,
    /// Exact source of pr_watch.enabled. Only the primary may persist changes.
    pub pr_watch_config: Option<PathBuf>,
    /// Resume recorded web prompts after a known provider quota reset (off by default).
    pub usage_limit_recovery: bool,
    /// Initial refill setting. The primary re-reads it on each independent refill tick.
    pub slot_refill: bool,
    /// Local summary for `GET /v1/token-economics`. `None` leaves it unavailable.
    pub token_economics_summary: Option<PathBuf>,
    /// Optional local LiteLLM rates for summary buckets without a charge.
    pub token_economics_rates: Option<PathBuf>,
    /// Override license storage defaults for the loopback HTTP API.
    pub license: Option<LicenseConfig>,
    /// Opt-in native harness behind `POST /v1/harness/prompt` (disabled by default).
    /// Requires HTTP and is served only through the bearer-authenticated API.
    pub harness: HarnessConfig,
    /// Opt-in stored schedules on `/v1/schedules*` plus the scheduler tick thread
    /// (`daemon_schedules.enabled: true`; off by default). Needs the HTTP API.
    pub schedules: ScheduleConfig,
    /// Per-tick cadence dispatch cap and host RAM ceiling for those runs
    /// (`daemon_schedules.max_dispatches_per_tick`, `.max_ram_percent`).
    pub schedule_limits: ScheduleResourceLimits,
    pub wake_router: crate::wake_router::WakeConfig,
    /// Opt-in configurable hook timers on `/v1/hook-timers*` plus the background
    /// hook-timer worker (`daemon_hook_timers.enabled: true`; off by default). Needs the HTTP API.
    pub hook_timers: HookTimerConfig,
    /// Opt-in Stage-1 web host routes (`/`, `/download/fleet-watch.apk`, `/healthz`).
    pub web_host: WebHostRuntimeConfig,
    /// Opt-in 24/7 Colab Keep-Warm supervisor (`daemon_colab_keepwarm.enabled: true`;
    /// off by default). Uses the HTTP API's attached [`ColabController`](crate::colab_routes::ColabController).
    pub colab_keepwarm: ColabKeepWarmConfig,
    /// Optional `.fleet-watch` root for [`LocalColabController`](crate::colab_routes::LocalColabController) (defaults to `skill_dir`
    /// when constructed via `Options::default()` for test isolation; populated with
    /// `~/.fleet-watch` by [`Options::for_daemon_dir`]).
    pub colab_fw_dir: Option<PathBuf>,
    /// T3 projection source for a configured daemon. Default and demo instances
    /// do not read the operator's chats or attachments.
    pub bridge_userdata: Option<PathBuf>,
    /// Allowlisted read-only workspace roots for `/v1/workspace/*`.
    pub workspace_roots: crate::workspace_routes::WorkspaceRoots,
    /// Opt-in period of the background incremental RAG sync ticker (`None` = off). Set from
    /// `FW_RAG_AUTO_SYNC_SECS` or `daemon_rag_sync`, clamped to 60..=86400 s; needs the HTTP API.
    /// Only the starting cadence: `POST /v1/rag/sync/config` changes it live.
    pub rag_auto_sync: Option<Duration>,
    /// How to start the replacement after a requested restart. `None` when this run has
    /// one-off overrides that a fresh start would lose.
    pub relaunch: Option<super::RelaunchPlan>,
}
impl Options {
    /// Load options from the installed skill's config.json (HTTP switch, Phone PWA switch,
    /// live delegate runner config, worktrees, stored schedules, provider registry, T3
    /// quota config, and token economics). Token economics is off unless
    /// `token_economics.enabled` is true. Stored schedules are read only with HTTP on.
    /// `FW_TOKEN_ECONOMICS_SUMMARY` can override `token_economics.summary_path` when enabled.
    /// Relative paths are resolved from the skill directory.
    pub fn for_daemon_dir(dir: &Path) -> io::Result<Self> {
        Self::for_run(dir, &RunOverrides::default())
    }

    pub(super) fn for_run(dir: &Path, args: &RunOverrides) -> io::Result<Self> {
        let mut options = Self::load_for_run(dir, args)?;
        options.relaunch = args.relaunch_plan();
        if args.web && !args.demo {
            options.web_host.enabled = true;
            options.http.enabled = true;
            if args.port.is_none() && options.http.port == DEFAULT_HTTP_PORT {
                options.http.port = DASHBOARD_PORT;
            }
        }
        Ok(options)
    }

    fn load_for_run(dir: &Path, args: &RunOverrides) -> io::Result<Self> {
        if args.shared_state && !args.staging {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--shared-state requires --staging",
            ));
        }
        if args.demo {
            if args.shared_state || args.config.is_some() {
                return Err(invalid("--demo cannot use shared state or config"));
            }
            let mut options = Self::default();
            options.apply_runtime_overrides(args.staging, args.port);
            options.enable_demo_mode();
            options.web_host.index_html_path = args.web_index.clone();
            return Ok(options);
        }
        let root = resolve_skill_dir_for_state_dir(dir);
        let skill = root.as_deref().unwrap_or(Path::new("."));
        if root.is_none() && args.config.is_none() && args.web_index.is_none() && !args.shared_state
        {
            let mut options = Self {
                bridge_userdata: crate::t3_integration::userdata(),
                web_host: WebHostRuntimeConfig::from_config_with_env(
                    &Value::Null,
                    skill,
                    std::env::var_os(WEB_UI_DIR_ENV).as_deref(),
                )?,
                ..Self::default()
            };
            options.apply_runtime_overrides(args.staging, args.port);
            return Ok(options);
        }
        let mut config = if let Some(path) = &args.config {
            let limits = fw_core::json::Limits::default();
            let bytes = read(path, limits.max_bytes)?;
            let value = fw_core::json::parse_strict(&bytes, limits)
                .map_err(|e| invalid(format!("--config: {e}")))?;
            if !value.is_object() {
                return Err(invalid("--config must contain a JSON object"));
            }
            value
        } else {
            root.as_deref().map(load_skill_config).unwrap_or_default()
        };
        // Apply before path validation so an absent production bundle cannot block dev.
        let env_index = args
            .shared_state
            .then(|| std::env::var_os("FW_WEB_INDEX_HTML"))
            .flatten()
            .map(PathBuf::from);
        if let Some(path) = args.web_index.as_ref().or(env_index.as_ref()) {
            if config.is_null() {
                config = json!({});
            }
            let section = config
                .as_object_mut()
                .ok_or_else(|| invalid("invalid config"))?
                .entry(WEB_HOST_CONFIG_KEY)
                .or_insert_with(|| json!({}));
            if !section.is_object() || path.as_os_str().is_empty() {
                return Err(invalid("invalid web host or index path"));
            }
            section["enabled"] = json!(true);
            section["index_html_path"] = serde_json::to_value(std::path::absolute(path)?)?;
        }
        let http = HttpConfig::from_config(&config)?;
        let phone_pwa = PhonePwaRuntimeConfig::from_config(&config)?;
        let t3_quota = if http.enabled {
            T3QuotaConfig::from_config(&config).unwrap_or_else(|err| {
                eprintln!(
                    "fw-daemon: invalid t3_provider_instance_ids ({:?}); disabling T3 provider bridge",
                    err.kind()
                );
                T3QuotaConfig::disabled()
            })
        } else {
            T3QuotaConfig::default()
        };
        let worktrees = if http.enabled {
            load_worktree_config(&config)?
        } else {
            WorktreeConfig::default()
        };
        let schedules = if http.enabled {
            ScheduleConfig::from_config(&config)?
        } else {
            ScheduleConfig::default()
        };
        let schedule_limits = ScheduleResourceLimits::from_config(&config);
        let wake_router = if http.enabled {
            crate::wake_router::WakeConfig::from_config(&config, skill)?
        } else {
            crate::wake_router::WakeConfig::default()
        };
        let hook_timers = if http.enabled {
            HookTimerConfig::from_config(&config)?
        } else {
            HookTimerConfig::default()
        };
        // The same directory the web hook settings write to.
        let hooks_dir = default_runtime_fw_dir().unwrap_or_else(|| skill.to_path_buf());
        let delegate_runner =
            DelegateRunnerConfig::from_config(&config)?.follow_hook(&config, &hooks_dir);
        let slot_refill = match crate::toggles::ToggleStore::new(dir).load() {
            Err(_) => false,
            Ok(t) => t.engine_settings.map_or_else(
                || {
                    if args.config.is_some() {
                        slot_refill_publisher::enabled_in_config(&config)
                    } else {
                        slot_refill_publisher::load_enabled(skill)
                    }
                },
                |engine| engine.slot_refill.enabled,
            ),
        };
        let harness = HarnessConfig::from_config(&config)?;
        let web_host = WebHostRuntimeConfig::from_config_with_env(
            &config,
            skill,
            std::env::var_os(WEB_UI_DIR_ENV).as_deref(),
        )?;
        let colab_keepwarm = ColabKeepWarmConfig::from_config(&config)?;
        let providers = if http.enabled {
            let registry =
                fw_core::providers::inspect(fw_core::providers::Source::SkillDir(skill), |name| {
                    std::env::var_os(name).is_some()
                });
            serde_json::to_value(registry.providers)?
        } else {
            Value::Null
        };
        let endpoint_config = http.enabled.then_some(&config);
        let endpoint_enabled = |key: &str| {
            endpoint_config
                .as_ref()
                .and_then(|config| config[key]["enabled"].as_bool())
                == Some(true)
        };
        let token_economics_summary = if http.enabled {
            token_economics_path(
                &config,
                skill,
                "summary_path",
                std::env::var_os(TOKEN_ECONOMICS_SUMMARY_ENV).map(PathBuf::from),
            )
        } else {
            None
        };
        let token_economics_rates = if http.enabled {
            token_economics_path(&config, skill, "rates_path", None)
        } else {
            None
        };
        let workspace_roots = if http.enabled {
            let default_repo_root = worktrees.default_repo.as_deref().map(|repo| {
                if repo.is_absolute() {
                    repo.to_path_buf()
                } else {
                    skill.join(repo)
                }
            });
            crate::workspace_routes::WorkspaceRoots::from_config(
                &config,
                skill,
                default_repo_root.as_deref(),
            )
        } else {
            crate::workspace_routes::WorkspaceRoots::new()
        };
        let mut options = Self {
            http,
            shared_state: args.shared_state,
            demo_mode: false,
            coach_daemon_dir: if root.is_some()
                && args
                    .config
                    .as_ref()
                    .is_none_or(|p| super::coach::same_path(p, &skill.join("config.json")))
                && super::coach::ticks_enabled(&config)
            {
                fw_core::skill_dir::default_daemon_state_dir()
            } else {
                None
            },
            environment: RuntimeEnvironment::Production,
            providers,
            phone_pwa,
            t3_quota,
            worktrees,
            delegate_runner,
            delegate_logs_enabled: endpoint_enabled("delegate_logs"),
            verify_endpoint_enabled: endpoint_enabled("verify_endpoint"),
            pr_watch_enabled: endpoint_enabled("pr_watch"),
            pr_watch_config: args
                .config
                .clone()
                .or_else(|| root.as_ref().map(|dir| dir.join("config.json"))),
            usage_limit_recovery: endpoint_enabled("usage_limit_recovery"),
            slot_refill,
            token_economics_summary,
            token_economics_rates,
            license: if http.enabled {
                Some(LicenseConfig::load(skill))
            } else {
                None
            },
            harness,
            schedules,
            schedule_limits,
            wake_router,
            hook_timers,
            web_host,
            colab_keepwarm,
            colab_fw_dir: default_runtime_fw_dir(),
            bridge_userdata: crate::t3_integration::userdata(),
            workspace_roots,
            relaunch: None,
            rag_auto_sync: if http.enabled {
                crate::rag_indexer::auto_sync_interval(
                    &config,
                    std::env::var(crate::rag_indexer::AUTO_SYNC_ENV)
                        .ok()
                        .as_deref(),
                )
            } else {
                None
            },
        };
        let port = args
            .port
            .or(args.shared_state.then_some(STAGING_DEFAULT_HTTP_PORT));
        options.apply_runtime_overrides(args.staging, port);
        if args.shared_state {
            options.schedules.enabled = false;
            options.phone_pwa.phone_pwa_enabled = false;
        }
        Ok(options)
    }

    /// Apply `--staging` and optional explicit `--port` overrides to loaded options.
    ///
    /// In staging mode, the loopback HTTP API is enabled by default and binds
    /// [`STAGING_DEFAULT_HTTP_PORT`] unless an explicit non-zero port was already
    /// configured in `config.json` or passed via `port_override`.
    pub fn apply_runtime_overrides(&mut self, staging: bool, port_override: Option<u16>) {
        self.environment = if staging {
            RuntimeEnvironment::Staging
        } else {
            RuntimeEnvironment::Production
        };
        if let Some(port) = port_override {
            self.http.enabled = true;
            self.http.port = port;
        } else if staging {
            self.http.enabled = true;
            if self.http.port == DEFAULT_HTTP_PORT {
                self.http.port = STAGING_DEFAULT_HTTP_PORT;
            }
        }
    }

    /// Enable explicit zero-key synthetic Demo mode. Disables external workers and
    /// enables the loopback HTTP API so OSS users can preview without API keys.
    pub fn enable_demo_mode(&mut self) {
        *self = Self {
            demo_mode: true,
            http: HttpConfig {
                enabled: true,
                port: self.http.port,
            },
            environment: self.environment,
            providers: crate::demo::synthetic_providers(),
            ..Self::default()
        };
    }
}

impl crate::runtime_capabilities::CapabilityOptions for Options {
    fn http_enabled(&self) -> bool {
        self.http.enabled
    }
    fn harness_enabled(&self) -> bool {
        self.harness.enabled
    }
    fn harness_targets_is_empty(&self) -> bool {
        self.harness.targets.is_empty()
    }
    fn delegate_runner_enabled(&self) -> bool {
        self.delegate_runner.enabled
    }
    fn pr_watch_enabled(&self) -> bool {
        self.pr_watch_enabled
    }
    fn shared_state(&self) -> bool {
        self.shared_state
    }
    fn hook_timers_enabled(&self) -> bool {
        self.hook_timers.enabled
    }
    fn schedules_enabled(&self) -> bool {
        self.schedules.enabled
    }
}
