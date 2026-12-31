//! Typed registry of every `fw-hook-shim` mode and the canonical hook configuration path.
//!
//! The CLI installer, the guard consumer and the daemon status view all resolve the
//! configuration file and supported events from this one table, so a registration
//! written by `fleet-watch hooks install` is always read back by the shim it targets.

use crate::{
    post_build_hygiene,
    child_checkpoint, guards, handoff_snapshot, lesson_prompt_inject, polymath_research, prompt_cache_guard, rag_inject,
    surgical_read_guard, write_security_scan,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Canonical hook configuration file, shared by installer, guards and opt-in hooks.
pub const CANONICAL_CONFIG_FILE: &str = "hooks-config.json";
/// Dedicated guard configuration file that the Safety tab overlay also honours.
pub const GUARD_CONFIG_FILE: &str = "hooks-guard-config.json";
/// Legacy guard target written by earlier installers; the overlay never read it.
pub const LEGACY_CONFIG_FILE: &str = "hooks.json";
/// Config files whose guard switches the daemon overlay (`daemon/hooks_toggles.json`) controls.
pub const OVERLAY_CONFIG_FILES: [&str; 2] = [CANONICAL_CONFIG_FILE, GUARD_CONFIG_FILE];
/// Daemon sub-directory that holds the guard overlay store.
pub const DAEMON_DIR_NAME: &str = "daemon";
/// Guard overlay store written by `POST /api/hooks/toggle`.
pub const TOGGLES_FILE_NAME: &str = "hooks_toggles.json";
/// Command that every registration launches.
pub const SHIM_BINARY: &str = "fw-hook-shim";

pub const SESSION_START: &str = "SessionStart";
pub const USER_PROMPT_SUBMIT: &str = "UserPromptSubmit";
pub const PRE_TOOL_USE: &str = "PreToolUse";
pub const POST_TOOL_USE: &str = "PostToolUse";
pub const PRE_COMPACT: &str = "PreCompact";
pub const STOP: &str = "Stop";
/// Antigravity's per-invocation event, dispatched before each model call.
pub const PRE_INVOCATION: &str = "PreInvocation";
/// Claude Code's single-command status line slot (not a hook event list).
pub const STATUS_LINE: &str = "statusLine";

/// Resolve the canonical configuration file inside a Fleet Watch skill directory.
#[must_use]
pub fn canonical_config_path(skill_dir: &Path) -> PathBuf {
    skill_dir.join(CANONICAL_CONFIG_FILE)
}

/// Resolve the legacy guard configuration target inside a Fleet Watch skill directory.
#[must_use]
pub fn legacy_config_path(skill_dir: &Path) -> PathBuf {
    skill_dir.join(LEGACY_CONFIG_FILE)
}

/// Skill sub-directory that holds provider hook adapters (`~/.fleet-watch/hooks-pack/adapters/`).
pub const HOOKS_DIR_NAME: &str = "hooks-pack/adapters";
pub const TOOLS_DIR_NAME: &str = "feature-lane-runtime/tools";
pub const ADAPTERS: [&str; 4] = ["antigravity.py", "claude_code.py", "codex.py", "codex_t3.py"];
pub const LANE_TOOLS: [&str; 2] = ["feature_lane.py", "feature_native_receipt.py"];
/// Folder-name suffix used for disposable agent worktree roots (`neon-wt`, `cuw-wt`).
const WORKTREE_ROOT_SUFFIX: &str = "-wt";

/// The canonical hook adapter directory inside a Fleet Watch skill directory.
#[must_use]
pub fn canonical_hooks_dir(skill_dir: &Path) -> PathBuf {
    skill_dir.join(HOOKS_DIR_NAME)
}

/// The nearest ancestor of `path` that is an ephemeral checkout: a folder named `*-wt`,
/// or a linked git worktree (an ancestor holding a `.git` *file*). Hook registrations
/// must never point there, because the worktree is deleted after its task.
#[must_use]
pub fn ephemeral_worktree_root(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|dir| {
            let named = dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.len() > WORKTREE_ROOT_SUFFIX.len() && n.to_ascii_lowercase().ends_with(WORKTREE_ROOT_SUFFIX));
            named || dir.join(".git").is_file()
        })
        .map(Path::to_path_buf)
}

fn file_name_is(path: &Path, names: &[&str]) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| names.contains(&name))
}

/// True when the daemon guard overlay applies to a `--config` file.
#[must_use]
pub fn is_overlay_config(path: &Path) -> bool {
    file_name_is(path, &OVERLAY_CONFIG_FILES)
}

/// True when a `--config` file is the legacy installer target.
#[must_use]
pub fn is_legacy_config(path: &Path) -> bool {
    file_name_is(path, &[LEGACY_CONFIG_FILE])
}

/// Hook host that `fleet-watch hooks install` can register with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Client {
    Claude,
    Codex,
    Antigravity,
}

impl Client {
    pub const ALL: [Client; 3] = [Client::Claude, Client::Codex, Client::Antigravity];

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Client::Claude => "claude",
            Client::Codex => "codex",
            Client::Antigravity => "antigravity",
        }
    }

    /// Client hook file as `(home sub-directory, file name, directory override variable)`.
    ///
    /// The override variable, when set, replaces `<home>/<sub-directory>`.
    #[must_use]
    pub const fn host_file(self) -> (&'static str, &'static str, Option<&'static str>) {
        match self {
            Client::Claude => (".claude", "settings.json", Some("CLAUDE_CONFIG_DIR")),
            Client::Codex => (".codex", "hooks.json", Some("CODEX_HOME")),
            Client::Antigravity => (".gemini/config", "hooks.json", None),
        }
    }

    /// Resolve this client's hook file; `None` without an absolute directory.
    #[must_use]
    pub fn host_file_path(
        self,
        home: Option<&Path>,
        var: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Option<PathBuf> {
        let (dir, file, key) = self.host_file();
        key.and_then(var)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(dir)))
            .filter(|root| root.is_absolute())
            .map(|root| root.join(file))
    }

    /// Hook events this host dispatches to command hooks.
    #[must_use]
    pub const fn events(self) -> &'static [&'static str] {
        match self {
            Client::Claude => &[
                SESSION_START,
                USER_PROMPT_SUBMIT,
                PRE_TOOL_USE,
                POST_TOOL_USE,
                PRE_COMPACT,
                STOP,
                STATUS_LINE,
            ],
            Client::Codex => &[
                SESSION_START,
                USER_PROMPT_SUBMIT,
                PRE_TOOL_USE,
                POST_TOOL_USE,
                PRE_COMPACT,
                STOP,
            ],
            Client::Antigravity => &[
                SESSION_START,
                PRE_INVOCATION,
                PRE_TOOL_USE,
                STOP,
            ],
        }
    }
}

/// Whether a mode is a Safety-tab guard overlay or an independently configured hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookKind {
    /// Reads `--config`; `daemon/hooks_toggles.json` overrides its module switch.
    GuardOverlay,
    /// Reads its own settings or skill-dir state. Only [`OVERLAY_OPT_IN`] modes read the overlay.
    Independent,
}

/// Where a mode's on/off decision lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSource {
    /// `modules.<name>.enabled` in the canonical config, overridden by the daemon overlay.
    GuardOverlay,
    /// Global `enabled` and `modules.<name>.enabled` in the canonical config (opt-in). The
    /// overlay overrides the module switch of an [`OVERLAY_OPT_IN`] mode.
    OptIn,
    /// No switch: registration alone enables it and it reads skill-dir state.
    SkillState,
}

/// Which argument the shim receives in the registered command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShimArg {
    /// `--config <skill>/hooks-config.json`.
    Config,
    /// `--skill-dir <skill>`.
    SkillDir,
}

impl ShimArg {
    #[must_use]
    pub const fn flag(self) -> &'static str {
        match self {
            ShimArg::Config => "--config",
            ShimArg::SkillDir => "--skill-dir",
        }
    }
}

/// One `fw-hook-shim --module` mode and its capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HookMode {
    pub name: &'static str,
    pub label: &'static str,
    pub desc: &'static str,
    pub kind: HookKind,
    pub config: ConfigSource,
    pub shim_arg: ShimArg,
    /// Every event the shim handles for this mode, in registration order.
    pub events: &'static [&'static str],
    /// Restricts registration to Claude Code (status line).
    pub claude_only: bool,
    /// Event the mode cannot work without. A client that never sends it cannot host the mode.
    #[serde(skip)]
    pub required_event: Option<&'static str>,
    /// Human-readable configuration schema.
    pub config_schema: &'static str,
}

const GUARD_SCHEMA: &str =
    "hooks-config.json {enabled:bool, modules:{<name>:{enabled:bool, ...rules}}}; \
     daemon/hooks_toggles.json {schema_version:1, hooks:{<name>:bool}} overrides modules.<name>.enabled";
const OPT_IN_SCHEMA: &str =
    "hooks-config.json {enabled:bool, modules:{<name>:{enabled:bool, ...options}}}; \
     both switches must be true";
const OVERLAY_OPT_IN_SCHEMA: &str =
    "hooks-config.json {enabled:bool, modules:{<name>:{enabled:bool, ...options}}}; \
     daemon/hooks_toggles.json {schema_version:1, hooks:{<name>:bool}} overrides modules.<name>.enabled";
const SKILL_STATE_SCHEMA: &str = "none: registration enables it; reads skill-dir state";

const fn guard(name: &'static str, label: &'static str, desc: &'static str) -> HookMode {
    HookMode {
        name,
        label,
        desc,
        kind: HookKind::GuardOverlay,
        config: ConfigSource::GuardOverlay,
        shim_arg: ShimArg::Config,
        events: &[PRE_TOOL_USE],
        claude_only: false,
        required_event: None,
        config_schema: GUARD_SCHEMA,
    }
}

const fn independent(
    name: &'static str,
    label: &'static str,
    desc: &'static str,
    config: ConfigSource,
    events: &'static [&'static str],
) -> HookMode {
    HookMode {
        name,
        label,
        desc,
        kind: HookKind::Independent,
        config,
        shim_arg: ShimArg::SkillDir,
        events,
        claude_only: false,
        required_event: None,
        config_schema: match config {
            ConfigSource::SkillState => SKILL_STATE_SCHEMA,
            _ => OPT_IN_SCHEMA,
        },
    }
}

/// Opt-in modes whose module switch the daemon overlay overrides, like a guard's.
pub const OVERLAY_OPT_IN: [&str; 1] = [polymath_research::MODULE_NAME];

/// Number of shim modes that `fleet-watch hooks install` can register.
pub const HOOK_MODE_COUNT: usize = 16;

/// Every shim mode, guards first (Safety tab order), then independent hooks.
pub const HOOK_MODES: [HookMode; HOOK_MODE_COUNT] = [
    guard(
        guards::BRANCHES,
        "Protected Branch Guard",
        "Checks configured branches and tools",
    ),
    guard(guards::PATHS, "Path Guard", "Checks configured path rules"),
    guard(
        guards::COMMANDS,
        "Command Guard",
        "Checks configured command rules",
    ),
    HookMode {
        events: &[PRE_TOOL_USE, USER_PROMPT_SUBMIT],
        ..guard(
            prompt_cache_guard::MODULE_NAME,
            "Prompt Cache Guard",
            "Flags prefix edits and idle cache risk",
        )
    },
    guard(
        surgical_read_guard::MODULE_NAME,
        "Surgical Read Guard",
        "Suggests ranges for large file reads",
    ),
    guard(
        write_security_scan::MODULE_NAME,
        "Write Security Scan",
        "Warns about dangerous code in file writes",
    ),
    independent(
        "usage_hook",
        "Usage Context",
        "Adds usage pace context to prompts, tool results and new sessions",
        ConfigSource::SkillState,
        &[USER_PROMPT_SUBMIT, SESSION_START, POST_TOOL_USE],
    ),
    HookMode {
        claude_only: true,
        ..independent(
            "usage_statusline",
            "Usage Status Line",
            "Renders usage pace in the Claude Code status line",
            ConfigSource::SkillState,
            &[STATUS_LINE],
        )
    },
    independent(
        "dispatch_gate_hook",
        "Dispatch Gate",
        "Denies dispatch tools while the team gate is closed",
        ConfigSource::SkillState,
        &[PRE_TOOL_USE],
    ),
    independent(
        "auto_refill",
        "Auto Refill Advisory",
        "Reports the scheduler's latest refill observation",
        ConfigSource::SkillState,
        &[PRE_TOOL_USE],
    ),
    HookMode {
        required_event: Some(POST_TOOL_USE),
        ..independent(
            post_build_hygiene::MODULE_NAME,
            "Post-build cleanup",
            "Requests an idle worktree and Rust cache sweep after builds",
            ConfigSource::OptIn,
            &[POST_TOOL_USE],
        )
    },
    independent(
        rag_inject::MODULE_NAME,
        "RAG Inject",
        "Adds retrieved local context to substantive prompts",
        ConfigSource::OptIn,
        &[USER_PROMPT_SUBMIT],
    ),
    independent(
        lesson_prompt_inject::MODULE_NAME,
        "Lesson Prompt Inject",
        "Adds matching Coach lessons to prompts",
        ConfigSource::OptIn,
        &[USER_PROMPT_SUBMIT],
    ),
    HookMode {
        config_schema: OVERLAY_OPT_IN_SCHEMA,
        ..independent(
            polymath_research::MODULE_NAME,
            "Polymath Research",
            "Names enabled Polymath Packs that match a prompt",
            ConfigSource::OptIn,
            &[USER_PROMPT_SUBMIT],
        )
    },
    independent(
        handoff_snapshot::MODULE_NAME,
        "Handoff Snapshot",
        "Writes a handoff checkpoint at turn end and before compaction",
        ConfigSource::OptIn,
        &[STOP, USER_PROMPT_SUBMIT, PRE_COMPACT, POST_TOOL_USE, SESSION_START],
    ),
    HookMode {
        // The two earlier events only record the owning session.
        required_event: Some(POST_TOOL_USE),
        ..independent(
            child_checkpoint::MODULE_NAME,
            "Child Checkpoint",
            "Hands a delegated child over to a fresh one before its context fills up",
            ConfigSource::OptIn,
            &[SESSION_START, USER_PROMPT_SUBMIT, POST_TOOL_USE],
        )
    },
];

/// Look up a mode by its `--module` name.
#[must_use]
pub fn find(name: &str) -> Option<&'static HookMode> {
    HOOK_MODES.iter().find(|m| m.name == name)
}

/// Names of the guard overlay modes, in Safety tab order.
pub fn guard_overlay_names() -> impl Iterator<Item = &'static str> {
    HOOK_MODES
        .iter()
        .filter(|m| m.kind == HookKind::GuardOverlay)
        .map(|m| m.name)
}

impl HookMode {
    /// True when the client can host this mode at all.
    #[must_use]
    pub fn supports(&self, client: Client) -> bool {
        (!self.claude_only || client == Client::Claude) && !self.supported_events(client).is_empty()
    }

    /// Events to register for this client: the mode's events the client dispatches.
    #[must_use]
    pub fn supported_events(&self, client: Client) -> Vec<&'static str> {
        let missing = |event: &str| !client.events().contains(&event);
        if (self.claude_only && client != Client::Claude) || self.required_event.is_some_and(missing)
        {
            return Vec::new();
        }
        self.events
            .iter()
            .copied()
            .map(|event| match (client, event) {
                (Client::Antigravity, USER_PROMPT_SUBMIT) => PRE_INVOCATION,
                _ => event,
            })
            .filter(|e| client.events().contains(e))
            .collect()
    }

    /// Clients that can host this mode.
    #[must_use]
    pub fn supported_clients(&self) -> Vec<Client> {
        Client::ALL
            .into_iter()
            .filter(|c| self.supports(*c))
            .collect()
    }

    /// The `--config`/`--skill-dir` target for a skill directory.
    #[must_use]
    pub fn shim_target(&self, skill_dir: &Path) -> PathBuf {
        match self.shim_arg {
            ShimArg::Config => canonical_config_path(skill_dir),
            ShimArg::SkillDir => skill_dir.to_path_buf(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_covers_every_shim_mode_once() {
        let mut names: Vec<_> = HOOK_MODES.iter().map(|m| m.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), HOOK_MODE_COUNT);
        assert_eq!(guard_overlay_names().count(), 6);
        assert!(HOOK_MODES
            .iter()
            .all(|m| (m.kind == HookKind::GuardOverlay) == (m.shim_arg == ShimArg::Config)));
    }

    #[test]
    fn event_sets_match_handlers() {
        let events = |name: &str| find(name).unwrap().events;
        assert_eq!(
            events("handoff_snapshot"),
            [STOP, USER_PROMPT_SUBMIT, PRE_COMPACT, POST_TOOL_USE, SESSION_START]
        );
        // Antigravity dispatches neither PreCompact nor PostToolUse.
        assert_eq!(
            find("handoff_snapshot").unwrap().supported_events(Client::Antigravity),
            [STOP, PRE_INVOCATION, SESSION_START]
        );
        assert_eq!(
            events("prompt_cache_guard"),
            [PRE_TOOL_USE, USER_PROMPT_SUBMIT]
        );
        assert_eq!(
            events("usage_hook"),
            [USER_PROMPT_SUBMIT, SESSION_START, POST_TOOL_USE]
        );
        let status = find("usage_statusline").unwrap();
        assert_eq!(status.supported_clients(), [Client::Claude]);
        assert!(status.supported_events(Client::Codex).is_empty());
        assert_eq!(
            find("usage_hook")
                .unwrap()
                .supported_events(Client::Antigravity),
            [PRE_INVOCATION, SESSION_START]
        );
        let child = find("child_checkpoint").unwrap();
        assert_eq!(child.events, [SESSION_START, USER_PROMPT_SUBMIT, POST_TOOL_USE]);
        assert_eq!(child.supported_clients(), [Client::Claude, Client::Codex]);
        assert!(child.supported_events(Client::Antigravity).is_empty());
        assert!(Client::Antigravity.events().contains(&PRE_INVOCATION));
        assert!(Client::Antigravity.events().contains(&SESSION_START));
    }

    #[test]
    fn host_file_path_prefers_the_override_then_home() {
        let home = std::path::absolute("home").unwrap();
        let custom = std::path::absolute("custom").unwrap();
        let none = |_: &str| None;
        let set = |key: &str| (key == "CODEX_HOME").then(|| custom.clone().into_os_string());
        let resolve = |c: Client, var: &dyn Fn(&str) -> Option<std::ffi::OsString>| {
            c.host_file_path(Some(&home), var)
        };
        assert_eq!(
            resolve(Client::Claude, &none),
            Some(home.join(".claude/settings.json"))
        );
        assert_eq!(
            resolve(Client::Codex, &set),
            Some(custom.join("hooks.json"))
        );
        assert_eq!(
            resolve(Client::Antigravity, &set),
            Some(home.join(".gemini/config/hooks.json"))
        );
        assert_eq!(Client::Codex.host_file_path(None, none), None);
        let relative = |_: &str| Some("rel".into());
        assert_eq!(Client::Codex.host_file_path(None, relative), None);
    }

    #[test]
    fn canonical_path_is_an_overlay_config_and_legacy_is_not() {
        let skill = Path::new("skill");
        assert!(is_overlay_config(&canonical_config_path(skill)));
        assert!(is_overlay_config(&skill.join(GUARD_CONFIG_FILE)));
        assert!(!is_overlay_config(&legacy_config_path(skill)));
        assert!(is_legacy_config(&legacy_config_path(skill)));
        assert_eq!(
            find("guard_paths").unwrap().shim_target(skill),
            canonical_config_path(skill)
        );
    }

    #[test]
    fn hooks_dir_is_canonical_and_worktrees_are_detected() {
        let base = std::env::temp_dir().join(format!("fw-hooks-wt-{}", std::process::id()));
        let skill = base.join(".fleet-watch");
        assert_eq!(canonical_hooks_dir(&skill), skill.join("hooks-pack/adapters"));
        assert_eq!(ephemeral_worktree_root(&canonical_hooks_dir(&skill)), None);
        let named = base.join("cuw-wt").join("install-main").join("adapters").join("codex.py");
        assert_eq!(ephemeral_worktree_root(&named), Some(base.join("cuw-wt")));
        assert_eq!(ephemeral_worktree_root(&base.join("-wt").join("x")), None, "bare suffix is not a root");
        let linked = base.join("checkout");
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::write(linked.join(".git"), "gitdir: elsewhere").unwrap();
        assert_eq!(ephemeral_worktree_root(&linked.join("tools").join("a.py")), Some(linked.clone()));
        let main = base.join("main");
        std::fs::create_dir_all(main.join(".git")).unwrap();
        assert_eq!(ephemeral_worktree_root(&main.join("a.py")), None, "a primary checkout is not ephemeral");
        let _ = std::fs::remove_dir_all(&base);
    }
}
