use fw_daemon::{headless_doctor, launcher_watch, live_status, runtime, service, shell_env, updater};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    io::{self, IsTerminal, Read},
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    thread,
    time::{Duration, Instant},
};

fn error(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s)
}
fn default_dir() -> io::Result<PathBuf> {
    fw_core::skill_dir::default_daemon_state_dir().ok_or_else(|| error("specify --state-dir"))
}

fn health(binary: &Path, version: &str) -> io::Result<()> {
    let mut cmd = fw_core::child_env::command(binary, fw_core::child_env::Child::Tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let until = Instant::now() + Duration::from_secs(5);
    let mut stdout = child.stdout.take().expect("piped version output");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut out = Vec::new();
        let r = (&mut stdout).take(257).read_to_end(&mut out).map(|_| out);
        let _ = tx.send(r);
    });
    while child.try_wait()?.is_none() {
        if Instant::now() >= until {
            child.kill()?;
            child.wait()?;
            return Err(error("updated binary did not respond to --version"));
        }
        thread::sleep(Duration::from_millis(25))
    }
    if !child.wait()?.success() {
        return Err(error("updated executable failed its version check"));
    }
    let bytes = rx
        .recv_timeout(until.saturating_duration_since(Instant::now()))
        .map_err(|_| error("version output did not close"))??;
    let out = std::str::from_utf8(&bytes).map_err(|_| error("invalid version output"))?;
    if bytes.len() > 256 || out.trim() != format!("fleet-watch {version}") {
        return Err(error("updated executable reported an unexpected version"));
    }
    Ok(())
}
/// Most processes a console can list when it was created just for this process.
#[cfg(windows)]
const SOLE_CONSOLE_OWNER: u32 = 1;
/// Scheduled and detached runs (`--supervise`, `--background-run`) must never leave a console
/// window on screen.
///
/// The binary uses the console subsystem so interactive `--status`, `--start` and `--run`
/// print to, and block, the caller's terminal. Spawns by this crate use `CREATE_NO_WINDOW`,
/// so they own no console. A console that lists only this process was made for it (for
/// example by Task Scheduler); release it so its window closes.
#[cfg(windows)]
#[allow(unsafe_code, reason = "detaches the console through Win32")]
fn release_background_console() {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    if !env::args_os().any(|a| a == "--background-run" || a == "--supervise") {
        return;
    }
    let mut pids = [0u32; 2];
    // SAFETY: `pids` is writable for the whole call and the count is its exact length.
    let attached = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) };
    if attached == SOLE_CONSOLE_OWNER {
        // SAFETY: FreeConsole takes no arguments. This process is the console's only user.
        unsafe { FreeConsole() };
    }
}
/// Maps the JSON result to the process exit code: 0 on success,
/// [`runtime::EXIT_ALREADY_RUNNING`] when `--run` found a live daemon,
/// [`runtime::EXIT_RESTART_REQUESTED`] when `--run` ended for a restart, 1 otherwise.
fn exit_code(value: &Value) -> u8 {
    if value["ok"] != true {
        1
    } else if value["already_running"] == true {
        runtime::EXIT_ALREADY_RUNNING
    } else if value["restart_requested"] == true {
        runtime::EXIT_RESTART_REQUESTED
    } else {
        0
    }
}
const DEFAULT_POLL_INTERVAL_SECS: u64 = 30;
const DEFAULT_SERVICE_WAIT_SECS: u64 = 5;
/// Result key for text that replaces the JSON on stdout (`--doctor` without `--json`).
const TABLE_KEY: &str = "table";

#[derive(Debug, PartialEq, Eq)]
enum Directory {
    Skill(PathBuf),
    State(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
struct CliArgs {
    action: String,
    dir: Option<Directory>,
    install: Option<PathBuf>,
    bundle: Option<PathBuf>,
    detached: bool,
    staging: bool,
    demo: bool,
    web: bool,
    port: Option<u16>,
    shared_state: bool,
    config: Option<PathBuf>,
    web_index: Option<PathBuf>,
    deadline_s: Option<u64>,
    request_id: Option<String>,
    json: bool,
}

fn parse_args<I>(args: I) -> io::Result<CliArgs>
where
    I: IntoIterator<Item = OsString>,
{
    let mut action = None;
    let mut dir = None;
    let mut install = None;
    let mut bundle = None;
    let mut detached = false;
    let mut staging = false;
    let mut demo = false;
    let mut web = false;
    let mut port = None;
    let mut shared_state = false;
    let mut config = None;
    let mut web_index = None;
    let mut deadline_s = None;
    let mut request_id = None;
    let mut json = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let flag = arg.to_str().ok_or_else(|| error("invalid option"))?;
        let next = |args: &mut I::IntoIter| -> io::Result<OsString> {
            args.next()
                .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))
                .ok_or_else(|| error("missing option value"))
        };
        match flag {
            #[cfg(windows)]
            "--background-run" if action.is_none() => action = Some("--run".to_owned()),
            "--state-dir" if dir.is_none() => dir = Some(Directory::State(next(&mut args)?.into())),
            "--skill-dir" if dir.is_none() => dir = Some(Directory::Skill(next(&mut args)?.into())),
            "--install-dir" if install.is_none() => install = Some(PathBuf::from(next(&mut args)?)),
            "--bundle" if bundle.is_none() => bundle = Some(PathBuf::from(next(&mut args)?)),
            "--port" if port.is_none() => {
                let raw = next(&mut args)?;
                let parsed = raw
                    .to_str()
                    .and_then(|s| s.parse::<u16>().ok())
                    .ok_or_else(|| error("invalid --port value"))?;
                port = Some(parsed);
            }
            "--no-task" => detached = true,
            "--staging" if !staging => staging = true,
            "--demo" if !demo => demo = true,
            "--web" if !web => web = true,
            "--shared-state" if !shared_state => shared_state = true,
            "--config" if config.is_none() => config = Some(next(&mut args)?.into()),
            "--web-index" if web_index.is_none() => web_index = Some(next(&mut args)?.into()),
            "--deadline-s" if deadline_s.is_none() => {
                let raw = next(&mut args)?;
                let parsed = raw.to_str().and_then(|s| s.parse::<u64>().ok());
                deadline_s = Some(parsed.ok_or_else(|| error("invalid --deadline-s value"))?);
            }
            // Internal: a daemon that is restarting starts this helper.
            "--relaunch-after" if action.is_none() => {
                let id = next(&mut args)?.into_string();
                request_id = Some(id.map_err(|_| error("invalid request id"))?);
                action = Some(flag.to_owned());
            }
            "--json" => json = true,
            "--run"
            | "--supervise"
            | "--start"
            | "--stop"
            | "--status"
            | "--doctor"
            | "--install-service"
            | "--restart-when-idle"
            | "--apply-slot"
            | "--apply-update"
            | "--recover-update"
            | "--reset-update-rollbacks"
                if action.is_none() =>
            {
                action = Some(flag.to_owned())
            }
            _ => return Err(error("unknown or duplicate option")),
        }
    }
    if demo && (dir.is_some() || shared_state || config.is_some()) {
        return Err(error("--demo uses isolated state and cannot use a state directory, shared state or config"));
    }
    if shared_state && !staging {
        return Err(error("--shared-state requires --staging"));
    }
    let action = action.ok_or_else(|| error("specify a daemon action"))?;
    let update_action = matches!(
        action.as_str(),
        "--apply-update" | "--recover-update" | "--reset-update-rollbacks"
    );
    if detached && action != "--start"
        || bundle.is_some() && !matches!(action.as_str(), "--apply-update" | "--apply-slot")
        || install.is_some() && !update_action
        || staging && update_action
        || deadline_s.is_some() && action != "--restart-when-idle"
        || (port.is_some() || shared_state || demo || web || config.is_some() || web_index.is_some())
            && action != "--run"
    {
        return Err(error("option does not apply to this action"));
    }
    Ok(CliArgs {
        action,
        dir,
        install,
        bundle,
        detached,
        staging,
        demo,
        web,
        port,
        shared_state,
        config,
        web_index,
        deadline_s,
        request_id,
        json,
    })
}

impl CliArgs {
    fn resolve_state_dir_with(
        &self,
        default_fn: impl FnOnce() -> io::Result<PathBuf>,
    ) -> io::Result<PathBuf> {
        let mut base = match &self.dir {
            // Service registrations and supervised children pass the resolved path back.
            Some(Directory::State(path)) => return Ok(path.clone()),
            Some(Directory::Skill(root)) => root.join("daemon"),
            None => default_fn()?,
        };
        if self.staging && !self.shared_state {
            base.push(runtime::STAGING_STATE_SUBDIR);
        }
        Ok(base)
    }
}

fn execute() -> io::Result<Value> {
    let cli = parse_args(env::args_os().skip(1))?;
    let update_action = matches!(
        cli.action.as_str(),
        "--apply-update" | "--recover-update" | "--reset-update-rollbacks"
    );
    if update_action {
        let root = cli.install.ok_or_else(|| error("missing --install-dir"))?;
        if cli.action == "--recover-update" {
            return Ok(json!({"ok":true,"recovered":updater::recover(&root)?}));
        }
        if cli.action == "--reset-update-rollbacks" {
            updater::reset_rollbacks(&root)?;
            return Ok(json!({"ok":true,"state":updater::state(&root)?}));
        }
        let b = cli.bundle.ok_or_else(|| error("missing --bundle"))?;
        return Ok(json!({"ok":true,"applied":updater::apply(&root,&b,health)?}));
    }
    let dir = if cli.demo {
        // The demo loop owns its temporary root. Never resolve a user directory.
        PathBuf::new()
    } else {
        cli.resolve_state_dir_with(default_dir)?
    };
    let wait = Duration::from_secs(DEFAULT_SERVICE_WAIT_SECS);
    match cli.action.as_str() {
        "--run" => {
            fw_core::trace_context::disable_env_fallback();
            // Only a person at a terminal resumes after `--stop`; supervisors keep the marker.
            if !cli.demo && service::gate_run_after_stop(&dir, io::stdin().is_terminal())?
                == service::RunGate::BlockedByStopMarker
            {
                return Ok(json!({
                    "ok": true,
                    "action": "run",
                    "started": false,
                    "reason": "stopped_marker_present",
                    "hint": "daemon was stopped with --stop; run fw-daemon --start, or --run from a terminal, to resume",
                }));
            }
            if !cli.demo {
                shell_env::hydrate_login_shell_env();
            }
            runtime::install_signals()?;
            let _launcher_watch = (!cli.demo).then(launcher_watch::start_from_env);
            let outcome = runtime::run_configured(
                &dir,
                Duration::from_secs(DEFAULT_POLL_INTERVAL_SECS),
                runtime::RunOverrides {
                    staging: cli.staging,
                    shared_state: cli.shared_state,
                    demo: cli.demo,
                    web: cli.web,
                    port: cli.port,
                    config: cli.config,
                    web_index: cli.web_index,
                },
            )?;
            match outcome {
                runtime::RunOutcome::Finished => {}
                runtime::RunOutcome::AlreadyRunning => {
                    return Ok(json!({"ok":true,"action":"run","already_running":true}));
                }
                runtime::RunOutcome::RestartRequested => {
                    return Ok(json!({"ok":true,"action":"run","restart_requested":true}));
                }
            }
        }
        "--supervise" => {
            fw_core::trace_context::disable_env_fallback();
            // From a terminal this clears a `--stop` marker. A marker that stays ends
            // supervision at once.
            service::gate_run_after_stop(&dir, io::stdin().is_terminal())?;
            runtime::install_signals()?;
            let outcome = service::supervisor::run(&dir, &env::current_exe()?, cli.staging)?;
            if outcome == service::supervisor::Outcome::AlreadyRunning {
                // Only systemd is told not to restart after exit code 75. launchd and Task
                // Scheduler would retry any failure code, so they get success.
                return Ok(json!({
                    "ok": true,
                    "action": "supervise",
                    "started": false,
                    "reason": "already_running",
                    "already_running": cfg!(target_os = "linux"),
                }));
            }
        }
        "--apply-slot" => {
            let bundle = cli.bundle.ok_or_else(|| error("missing --bundle"))?;
            return service::slots::apply(&dir, &bundle);
        }
        "--start" => {
            return Ok(serde_json::to_value(service::start(
                &dir,
                &env::current_exe()?,
                cli.detached,
                cli.staging,
                wait,
            ))?);
        }
        "--status" => {
            let mut status = match live_status(&dir) {
                Ok(s) => json!({"ok":true,"action":"status","daemon":{"running":true},"status":s}),
                Err(e) => {
                    json!({"ok":false,"action":"status","daemon":{"running":false},"error":e.to_string()})
                }
            };
            let slots = service::slots::report(&dir);
            if !slots.is_null() {
                status["program_slots"] = slots;
            }
            return Ok(status);
        }
        "--doctor" => {
            let mut run = headless_doctor::run(&dir);
            if !cli.json {
                run.json[TABLE_KEY] = Value::String(run.table);
            }
            return Ok(run.json);
        }
        "--stop" => {
            service::stop(&dir, wait)?;
            return Ok(json!({"ok":true,"action":"stop","daemon":{"running":false}}));
        }
        "--restart-when-idle" => {
            return service::restart_request::restart_when_idle(&dir, cli.deadline_s);
        }
        "--relaunch-after" => {
            let id = cli.request_id.ok_or_else(|| error("missing request id"))?;
            let result = service::relaunch::run(&dir, &env::current_exe()?, &id, cli.staging)?;
            return Ok(json!({"ok":true,"action":"relaunch-after","result":result}));
        }
        "--install-service" => service::install(&dir, &env::current_exe()?, cli.staging)?,
        _ => unreachable!(),
    }
    Ok(json!({"ok":true,"action":cli.action.trim_start_matches("--")}))
}

/// The version line when a version flag is the only argument. Nothing else is read or started.
fn version_line(mut args: impl Iterator<Item = OsString>) -> Option<String> {
    let flag = args.next()?;
    (args.next().is_none() && (flag == "--version" || flag == "-V"))
        .then(|| format!("fw-daemon {}", env!("CARGO_PKG_VERSION")))
}

fn main() -> ExitCode {
    fw_daemon::golden::retain_build_identity();
    if let Some(line) = version_line(env::args_os().skip(1)) {
        println!("{line}");
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    release_background_console();
    let value = execute().unwrap_or_else(|e| json!({"ok":false,"error":e.to_string()}));
    match value[TABLE_KEY].as_str() {
        Some(table) => print!("{table}"),
        None => println!("{value}"),
    }
    ExitCode::from(exit_code(&value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_code_distinguishes_already_running_from_success_and_failure() {
        assert_eq!(exit_code(&json!({"ok":true,"action":"run"})), 0);
        assert_eq!(
            exit_code(&json!({"ok":true,"action":"run","already_running":true})),
            runtime::EXIT_ALREADY_RUNNING
        );
        assert_eq!(
            exit_code(&json!({"ok":true,"action":"run","restart_requested":true})),
            runtime::EXIT_RESTART_REQUESTED
        );
        assert_eq!(exit_code(&json!({"ok":false,"error":"x"})), 1);
        assert_eq!(exit_code(&json!({"ok":false,"already_running":true})), 1);
    }

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn version_flag_answers_only_when_alone() {
        let line = |items: &[&str]| version_line(os_args(items).into_iter());
        let expected = Some(format!("fw-daemon {}", env!("CARGO_PKG_VERSION")));
        assert_eq!(line(&["--version"]), expected);
        assert_eq!(line(&["-V"]), expected);
        for args in [
            &[][..],
            &["--run"],
            &["--run", "--version"],
            &["--version", "--run"],
        ] {
            assert_eq!(line(args), None, "{args:?}");
        }
        assert!(parse_args(os_args(&["--run", "--version"])).is_err());
    }

    #[test]
    fn default_state_dir_is_the_daemon_folder_of_the_shared_default_skill_dir() {
        // Same resolver `fleet-watch` and `fw-mcp` use, so `doctor` finds this daemon's state.
        match (default_dir(), fw_core::skill_dir::default_skill_dir()) {
            (Ok(state), Some(skill)) => assert_eq!(state, skill.join("daemon")),
            (Err(_), None) => {}
            (state, skill) => panic!("daemon {state:?} and shared default {skill:?} disagree"),
        }
    }

    #[test]
    fn staging_flag_resolves_isolated_state_dir_and_never_collides_with_production() {
        let cli = parse_args(os_args(&["--run", "--staging"])).unwrap();
        assert!(cli.staging);
        assert_eq!(cli.port, None);
        assert_eq!(cli.dir, None);

        let prod_base = PathBuf::from("/example/skills/usage-ledger/daemon");
        let prod_dir = parse_args(os_args(&["--run"]))
            .unwrap()
            .resolve_state_dir_with(|| Ok(prod_base.clone()))
            .unwrap();
        let staging_dir = cli.resolve_state_dir_with(|| Ok(prod_base.clone())).unwrap();

        assert_eq!(prod_dir, prod_base);
        assert_eq!(staging_dir, prod_base.join(runtime::STAGING_STATE_SUBDIR));
        assert_ne!(staging_dir, prod_dir);
    }

    #[test]
    fn skill_dir_uses_the_same_staging_rules_as_the_default_root() {
        let resolve = |args: &[&str]| {
            parse_args(os_args(args))
                .unwrap()
                .resolve_state_dir_with(|| panic!("explicit skill root"))
                .unwrap()
        };
        let primary = PathBuf::from("/custom/daemon");
        let staging = primary.join("staging");
        assert_eq!(resolve(&["--status", "--skill-dir", "/custom"]), primary);
        assert_eq!(resolve(&["--stop", "--skill-dir", "/custom", "--staging"]), staging);
        assert_eq!(resolve(&["--staging", "--skill-dir", "/custom", "--run"]), staging);
        assert_eq!(
            resolve(&["--run", "--skill-dir", "/custom", "--staging", "--shared-state"]),
            primary
        );
        assert!(parse_args(os_args(&["--run", "--skill-dir", "/a", "--state-dir", "/b"])).is_err());
    }

    #[test]
    fn staging_flag_respects_explicit_state_dir_and_port_overrides() {
        const EXPLICIT_PORT: u16 = 40123;
        let explicit_path = PathBuf::from("/custom/staging-state");
        let cli = parse_args(os_args(&[
            "--run",
            "--staging",
            "--state-dir",
            "/custom/staging-state",
            "--port",
            "40123",
        ]))
        .unwrap();

        assert!(cli.staging);
        assert_eq!(cli.port, Some(EXPLICIT_PORT));
        let resolved =
            cli.resolve_state_dir_with(|| unreachable!("should not use default"))
                .unwrap();
        assert_eq!(resolved, explicit_path);
    }

    #[test]
    fn shared_state_requires_staging_and_a_foreground_run() {
        let err = parse_args(os_args(&["--run", "--shared-state"])).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("requires --staging"));
        for action in ["--stop", "--status", "--start", "--install-service"] {
            assert!(parse_args(os_args(&[action, "--staging", "--shared-state"])).is_err());
        }
        let cli = parse_args(os_args(&[
            "--run", "--shared-state", "--staging", "--config", "dev.json",
            "--web-index", "dev.html", "--port", "39281",
        ])).unwrap();
        assert!(cli.shared_state && cli.staging);
        assert_eq!(cli.config, Some("dev.json".into()));
        assert_eq!(cli.web_index, Some("dev.html".into()));
        assert_eq!(cli.port, Some(39281));
    }

    #[test]
    fn restart_flags_belong_to_their_own_actions() {
        let cli = parse_args(os_args(&["--restart-when-idle", "--deadline-s", "60"])).unwrap();
        assert_eq!((cli.action.as_str(), cli.deadline_s), ("--restart-when-idle", Some(60)));
        let cli = parse_args(os_args(&["--relaunch-after", "r1", "--staging"])).unwrap();
        assert_eq!(cli.request_id.as_deref(), Some("r1"));
        assert!(cli.staging);
        for args in [
            &["--run", "--deadline-s", "60"][..],
            &["--restart-when-idle", "--deadline-s", "soon"],
            &["--restart-when-idle", "--relaunch-after", "r1"],
            &["--relaunch-after"],
            &["--restart-when-idle", "--port", "1"],
        ] {
            assert!(parse_args(os_args(args)).is_err(), "{args:?}");
        }
    }

    #[test]
    fn supervise_and_apply_slot_take_only_their_own_options() {
        let cli = parse_args(os_args(&["--supervise", "--state-dir", "/s", "--staging"])).unwrap();
        assert_eq!((cli.action.as_str(), cli.staging), ("--supervise", true));
        assert_eq!(cli.dir, Some(Directory::State("/s".into())));
        let cli = parse_args(os_args(&["--apply-slot", "--bundle", "/b"])).unwrap();
        assert_eq!(cli.bundle, Some("/b".into()));
        for args in [
            &["--supervise", "--bundle", "/b"][..],
            &["--supervise", "--port", "1"],
            &["--supervise", "--run"],
            &["--apply-slot", "--bundle", "/b", "--install-dir", "/i"],
        ] {
            assert!(parse_args(os_args(args)).is_err(), "{args:?}");
        }
    }

    #[test]
    fn doctor_is_a_read_only_action_with_an_optional_json_form() {
        let cli = parse_args(os_args(&["--doctor", "--state-dir", "/state"])).unwrap();
        assert_eq!((cli.action.as_str(), cli.json), ("--doctor", false));
        assert!(parse_args(os_args(&["--doctor", "--json"])).unwrap().json);
        for extra in [&["--status"][..], &["--no-task"], &["--port", "1"], &["--web"]] {
            assert!(parse_args(os_args(&[&["--doctor"][..], extra].concat())).is_err());
        }
    }

    #[test]
    fn web_dashboard_is_a_run_only_opt_in() {
        let cli = parse_args(os_args(&["--run", "--web", "--port", "39180"])).unwrap();
        assert!(cli.web);
        assert_eq!(cli.port, Some(39180));
        assert!(!parse_args(os_args(&["--run"])).unwrap().web);
        for action in ["--status", "--start", "--stop"] {
            assert!(parse_args(os_args(&[action, "--web"])).is_err());
        }
        assert!(parse_args(os_args(&["--run", "--web", "--web"])).is_err());
    }

    #[test]
    fn staging_and_port_flags_reject_invalid_combinations() {
        assert!(parse_args(os_args(&["--run", "--staging", "--staging"])).is_err());
        assert!(parse_args(os_args(&["--apply-update", "--staging", "--install-dir", "x", "--bundle", "y"])).is_err());
        assert!(parse_args(os_args(&["--status", "--port", "39280"])).is_err());
        assert!(parse_args(os_args(&["--run", "--port", "not-a-port"])).is_err());
    }

    #[test]
    fn demo_flag_requires_run_and_rejects_duplicates() {
        let cli = parse_args(os_args(&["--run", "--demo"])).unwrap();
        assert!(cli.demo);
        for flag in ["--state-dir", "--dir", "--skill-dir", "--config"] {
            assert!(parse_args(os_args(&["--run", flag, "real", "--demo"])).is_err());
            assert!(parse_args(os_args(&["--run", flag, "--demo"])).is_err());
        }
        assert!(parse_args(os_args(&["--run", "--staging", "--shared-state", "--demo"])).is_err());
        assert_eq!(cli.action, "--run");
        assert!(parse_args(os_args(&["--run", "--demo", "--demo"])).is_err());
        assert!(parse_args(os_args(&["--status", "--demo"])).is_err());
    }
}
