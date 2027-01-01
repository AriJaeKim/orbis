use fw_daemon::{
    live_status,
    runtime::{
        EXIT_ALREADY_RUNNING, HttpConfig, Options, run_with_options, run_with_poll, saved_meter,
    },
    service::{self, Outcome},
};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

struct State(PathBuf);
impl State {
    fn new() -> Self {
        let mut id = [0; 16];
        getrandom::fill(&mut id).unwrap();
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).unwrap();
        let dir = base.join(format!("fw-daemon-test-{}", hex::encode(id)));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    // The daemon treats the parent of its state directory as the skill root.
    // Give each CLI test a private configuration and avoid real provider polling.
    fn cli_state(&self) -> Self {
        fs::write(
            self.0.join("config.json"),
            br#"{"meters":[],"limits_only":true}"#,
        )
        .unwrap();
        let dir = self.0.join("daemon");
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for State {
    fn drop(&mut self) {
        let _ = service::stop(&self.0, Duration::from_secs(2));
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn binary() -> PathBuf {
    // Cargo provides the host path. Cross-target runners can supply its guest equivalent.
    std::env::var_os("FW_TEST_DAEMON_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_fw-daemon")))
}
fn cli(dir: &Path, action: &str) -> (bool, Value) {
    let (code, value) = cli_code(dir, action);
    (code == Some(0), value)
}
fn cli_code(dir: &Path, action: &str) -> (Option<i32>, Value) {
    let mut cmd = Command::new(binary());
    cmd.env("USERPROFILE", dir)
        .env("HOME", dir)
        .env_remove("ORBIS_WATCH_LAUNCHER_PID")
        .env_remove("ORBIS_WATCH_LAUNCHER")
        .args([action, "--json", "--state-dir"])
        .arg(dir);
    if action == "--doctor" {
        // Do not query the host's Tailscale.
        cmd.env("PATH", "");
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = tx.send(cmd.output());
    });
    let o = rx
        .recv_timeout(Duration::from_secs(9))
        .expect("CLI left its output pipe open")
        .unwrap();
    let lines = String::from_utf8(o.stdout).unwrap();
    assert_eq!(lines.lines().count(), 1, "{lines}");
    (o.status.code(), serde_json::from_str(&lines).unwrap())
}
fn until(mut predicate: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !predicate() {
        assert!(Instant::now() < end, "timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_install_registers_one_valid_agent_without_starting_it() {
    let home = State::new();
    let dir = home.0.join("state & data");
    for _ in 0..2 {
        let result = Command::new(binary())
            .env("HOME", &home.0)
            .args(["--install-service", "--staging", "--state-dir"])
            .arg(&dir)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(!dir.join("daemon.lock").exists());
    }
    let receipt: Value = serde_json::from_slice(&fs::read(dir.join("service.json")).unwrap()).unwrap();
    let label = format!("com.orbis.{}", receipt["name"].as_str().unwrap());
    let agents = home.0.join("Library/LaunchAgents");
    assert_eq!(fs::read_dir(&agents).unwrap().count(), 1);
    let output = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(agents.join(format!("{label}.plist")))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let plist: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plist["Label"], label);
    assert_eq!(plist["ProgramArguments"], json!([
        binary().canonicalize().unwrap(), "--supervise", "--state-dir", dir, "--staging"
    ]));
    assert_eq!(plist["RunAtLoad"], true);
    assert_eq!(plist["KeepAlive"]["SuccessfulExit"], false);
}

#[test]
fn cli_start_duplicate_status_stop_and_explicit_restart() {
    let root = State::new();
    let d = root.cli_state();
    let (ok, first) = cli(&d.0, "--start");
    assert!(ok, "{first}");
    assert_eq!(first["outcome"], "ready", "{first}");
    assert_eq!(first["daemon"]["running"], true);
    let (ok, second) = cli(&d.0, "--start");
    assert!(ok, "{second}");
    assert_eq!(second["outcome"], "already_running", "{second}");
    let pid = &first["daemon"]["pid"];
    assert_eq!(pid, &second["daemon"]["pid"]);
    let (ok, status) = cli(&d.0, "--status");
    assert!(ok);
    assert_eq!(&status["status"]["pid"], pid);
    let (_, doctor) = cli(&d.0, "--doctor");
    assert_eq!(doctor["daemon"]["running"], true, "{doctor}");
    let metrics = &doctor["report"]["metrics"];
    assert!(metrics["daemon_rss_bytes"].as_u64().unwrap() > 0, "{doctor}");
    assert_eq!(metrics["idle_cpu_pct"], "unknown", "{doctor}");
    assert!(cli(&d.0, "--stop").0);
    assert!(!cli(&d.0, "--status").0);
    let (ok, doctor) = cli(&d.0, "--doctor");
    assert!(!ok);
    assert_eq!(doctor["report"]["metrics"]["daemon_rss_bytes"], "unknown", "{doctor}");
    let before = fs::read(d.0.join("status.json")).unwrap();
    assert!(cli(&d.0, "--run").0);
    assert_eq!(before, fs::read(d.0.join("status.json")).unwrap());
    let (ok, restarted) = cli(&d.0, "--start");
    assert!(ok, "{restarted}");
    assert_eq!(restarted["outcome"], "ready", "{restarted}");
    assert!(!d.0.join("stopped.json").exists());
}

#[test]
fn lock_without_live_heartbeat_is_pending_even_with_fresh_status() {
    let d = State::new();
    fs::write(
        d.0.join("status.json"),
        json!({"updated_at":chrono::Utc::now(),"pid":1234}).to_string(),
    )
    .unwrap();
    let guard = fs::File::create(d.0.join("daemon.lock")).unwrap();
    guard.lock().unwrap();
    let r = service::start(&d.0, &binary(), true, false, Duration::from_millis(30));
    assert_eq!(r.outcome, Outcome::PendingHeartbeat);
    assert_eq!(r.daemon["running"], false);
    // A held lock means a live owner: --run exits EX_TEMPFAIL, not success or crash.
    let (code, out) = cli_code(&d.0, "--run");
    assert_eq!(code, Some(i32::from(EXIT_ALREADY_RUNNING)), "{out}");
    assert_eq!(out["already_running"], true);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(d.0.join("status.json")).unwrap()).unwrap()["pid"],
        1234
    );
}

#[test]
fn spawn_and_lock_errors_return_failed() {
    let d = State::new();
    let r = service::start(&d.0, &d.0.join("missing.exe"), true, false, Duration::ZERO);
    assert_eq!(r.outcome, Outcome::Failed);
    assert!(!r.ok);
    fs::remove_file(d.0.join("daemon.lock")).unwrap();
    fs::create_dir(d.0.join("daemon.lock")).unwrap();
    let r = service::start(&d.0, &binary(), true, false, Duration::ZERO);
    assert_eq!(r.outcome, Outcome::Failed);
    assert_eq!(r.daemon["running"], false);
}

#[test]
fn poll_failure_retains_observation_and_advances_heartbeat_then_releases_lock() {
    let d = State::new();
    let dir = d.0.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let runner = thread::spawn(move || {
        let mut call = 0;
        run_with_poll(&dir, Duration::from_millis(25), &flag, || {
            call += 1;
            if call == 1 {
                Ok(json!({"weekly_pct":0,"snapshot_at":"2026-01-02T00:00:00Z"}))
            } else {
                Err(io::Error::other("poll offline"))
            }
        })
        .unwrap()
    });
    let mut observed = None;
    until(|| {
        observed = live_status(&d.0).ok().filter(|s| s["error"] == "poll offline");
        observed.is_some()
    });
    let s = observed.unwrap();
    assert_eq!(s["weekly_pct"], 0);
    assert_eq!(s["snapshot_at"], "2026-01-02T00:00:00Z");
    let stamp = s["updated_at"].clone();
    until(|| live_status(&d.0).is_ok_and(|s| s["updated_at"] != stamp));
    stop.store(true, Ordering::Relaxed);
    runner.join().unwrap();
    assert!(live_status(&d.0).is_err());
    let lock = fs::File::open(d.0.join("daemon.lock")).unwrap();
    assert!(lock.try_lock().is_ok());
}
#[test]
fn saved_meter_observation_zero_unknown_and_expired_windows() {
    let d = State::new();
    let now = chrono::Utc::now().timestamp();
    let mut meter = json!({"observed_at":now,"rate_limits":{"five_hour":{"used_percentage":0,"resets_at":now+300},"seven_day":{"used_percentage":42,"resets_at":now-1}}});
    let path = d.0.join("claude_meter.json");
    fs::write(&path, meter.to_string()).unwrap();
    let s = saved_meter(&d.0).unwrap();
    assert_eq!(s["session_pct"], 0.0);
    assert!(s["weekly_pct"].is_null());
    assert!(s["snapshot_at"].is_string());
    meter["observed_at"] = json!(now - 1900);
    fs::write(&path, meter.to_string()).unwrap();
    assert!(saved_meter(&d.0).is_err());
}
#[test]
fn live_probe_rejects_reused_port_stale_future_or_pidless_heartbeat() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
    };
    // The client's read deadline is a fixed 180 ms. On a loaded machine the peer
    // thread can miss it: the probe then fails with TimedOut rather than the
    // rejection under test, and the peer's late write hits an aborted socket
    // (Windows error 10053). Retry only timeouts, then require the exact rejection.
    const TIMEOUT_RETRIES: usize = 50;
    let d = State::new();
    let now = chrono::Utc::now();
    let instance = "e".repeat(32);
    for (proof, stamp, pid, reason) in [
        ("wrong", now, 1, "wrong daemon instance"),
        (
            instance.as_str(),
            now - chrono::Duration::minutes(11),
            1,
            "unverified heartbeat",
        ),
        (
            instance.as_str(),
            now + chrono::Duration::minutes(1),
            1,
            "unverified heartbeat",
        ),
        (instance.as_str(), now, 0, "unverified heartbeat"),
    ] {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let ep = json!({"port":addr.port(),"token":"a".repeat(32),"instance":instance});
        fs::write(d.0.join("local-api.json"), ep.to_string()).unwrap();
        let reply = format!(
            "{}\n",
            json!({"instance":proof,"status":{"pid":pid,"updated_at":stamp}})
        );
        let done = Arc::new(AtomicBool::new(false));
        let peer = thread::spawn({
            let done = Arc::clone(&done);
            move || {
                for client in server.incoming() {
                    if done.load(Ordering::SeqCst) {
                        break;
                    }
                    // A client that already timed out may have closed or reset its
                    // connection; that attempt is retried, so its I/O errors are ignored.
                    let Ok(mut client) = client else { continue };
                    let mut req = String::new();
                    if BufReader::new(&client).read_line(&mut req).is_ok() {
                        let _ = client.write_all(reply.as_bytes());
                    }
                }
            }
        });
        let err = (0..TIMEOUT_RETRIES)
            .map(|_| live_status(&d.0).unwrap_err())
            .find(|e| {
                !matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                )
            })
            .expect("probe timed out on every attempt");
        done.store(true, Ordering::SeqCst);
        drop(TcpStream::connect(addr)); // wake the peer's blocked accept
        peer.join().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        assert_eq!(err.to_string(), reason);
    }
}

#[test]
fn api_refuses_uncredentialed_local_clients() {
    use std::io::{Read, Write};
    let root = State::new();
    let d = root.cli_state();
    let (ok, start) = cli(&d.0, "--start");
    assert!(ok, "{start}");
    let ep: Value = serde_json::from_slice(&fs::read(d.0.join("local-api.json")).unwrap()).unwrap();
    let mut c =
        std::net::TcpStream::connect(("127.0.0.1", ep["port"].as_u64().unwrap() as u16)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    c.write_all(b"{\"status\":\"wrong\"}\n").unwrap();
    let mut reply = Vec::new();
    c.read_to_end(&mut reply).unwrap();
    assert!(reply.is_empty());
    assert!(live_status(&d.0).is_ok());
}

#[cfg(target_os = "linux")]
#[test]
fn systemd_registration_and_controls_use_scoped_user_unit() {
    use std::os::unix::fs::PermissionsExt;
    let d = State::new();
    let state = d.0.join("state with % and $");
    let manager = d.0.join("systemctl");
    fs::write(&manager,r#"#!/bin/sh
printf '%s\n' "$@" >> "$FW_TEST_COMMANDS"
if [ "$2" = start ]; then "$FW_TEST_RUNNER" --run --state-dir "$FW_TEST_STATE" </dev/null >/dev/null 2>&1 & fi
"#).unwrap();
    fs::set_permissions(&manager, fs::Permissions::from_mode(0o700)).unwrap();
    let log = d.0.join("commands");
    let call = |action: &str| {
        let o = Command::new(binary())
            .args([action, "--state-dir"])
            .arg(&state)
            .env("PATH", &d.0)
            .env("FW_TEST_STATE", &state)
            .env("FW_TEST_RUNNER", binary())
            .env("FW_TEST_COMMANDS", &log)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    };
    call("--install-service");
    let receipt: Value =
        serde_json::from_slice(&fs::read(state.join("service.json")).unwrap()).unwrap();
    let name = format!("{}.service", receipt["name"].as_str().unwrap());
    let unit = state.join(&name);
    let text = fs::read_to_string(&unit).unwrap();
    assert!(text.contains("ExecStart=\"/"), "{text}");
    assert!(!text.contains("ExecStart=\":"), "{text}");
    assert!(text.contains("state with %% and $$\""), "{text}");
    assert!(text.contains("Restart=on-failure"));
    call("--start");
    assert!(live_status(&state).is_ok());
    call("--stop");
    assert!(live_status(&state).is_err());
    let commands = fs::read_to_string(log).unwrap();
    assert!(commands.contains(&format!("--user\nstart\n{name}\n")));
    assert!(commands.contains(&format!("--user\ndisable\n--now\n{name}\n")));
}

#[cfg(unix)]
#[test]
#[allow(unsafe_code, reason = "sends SIGTERM through libc")]
fn sigterm_releases_lock_without_setting_persistent_stop() {
    let d = State::new();
    let mut child = Command::new(binary())
        .args(["--run", "--state-dir"])
        .arg(&d.0)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    until(|| live_status(&d.0).is_ok());
    // SAFETY: kill takes only integers. `child` has not been reaped, so its PID is not reused.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    until(|| child.try_wait().unwrap().is_some());
    assert!(child.wait().unwrap().success());
    assert!(!d.0.join("stopped.json").exists());
    assert!(live_status(&d.0).is_err());
}

fn create_dir_redirect(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let status = Command::new("cmd")
            .creation_flags(0x08000000)
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed: {status}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
    }
}

fn remove_dir_redirect(link: &Path) {
    #[cfg(windows)]
    let _ = fs::remove_dir(link);
    #[cfg(unix)]
    let _ = fs::remove_file(link);
}

struct RedirectGuard(PathBuf);
impl RedirectGuard {
    fn new(link: PathBuf, target: &Path) -> Self {
        create_dir_redirect(&link, target);
        Self(link)
    }
}
impl Drop for RedirectGuard {
    fn drop(&mut self) {
        remove_dir_redirect(&self.0);
    }
}

#[test]
fn redirected_state_dir_is_rejected_across_runtime_service_and_live_status() {
    let d = State::new();
    let target = d.0.join("real-target");
    fs::create_dir(&target).unwrap();
    let link = RedirectGuard::new(d.0.join("redirect"), &target);

    let nested = link.0.join("nested-nonexistent");
    let stop = AtomicBool::new(false);
    assert!(run_with_poll(&link.0, Duration::from_secs(1), &stop, || Ok(json!({}))).is_err());
    assert!(run_with_poll(&nested, Duration::from_secs(1), &stop, || Ok(json!({}))).is_err());

    let start_direct = service::start(&link.0, &binary(), true, false, Duration::from_millis(50));
    assert_eq!(start_direct.outcome, Outcome::Failed);
    let start_nested = service::start(&nested, &binary(), true, false, Duration::from_millis(50));
    assert_eq!(start_nested.outcome, Outcome::Failed);

    assert!(service::stop(&link.0, Duration::from_millis(50)).is_err());
    assert!(service::install(&link.0, &binary(), false).is_err());
    assert!(live_status(&link.0).is_err());
    assert!(saved_meter(&link.0).is_err());

    // Target directory must remain completely untouched.
    assert!(fs::read_dir(&target).unwrap().next().is_none());
}

#[test]
fn stopped_marker_and_service_receipt_fail_closed_on_redirect_or_dir() {
    let d = State::new();
    let stop = AtomicBool::new(false);
    let stopped = d.0.join("stopped.json");

    // Directory at stopped.json fails closed instead of exiting Ok(()).
    fs::create_dir(&stopped).unwrap();
    assert!(run_with_poll(&d.0, Duration::from_secs(1), &stop, || Ok(json!({}))).is_err());
    fs::remove_dir(&stopped).unwrap();

    // Live and dangling redirect at stopped.json both fail closed.
    let target = d.0.join("stop-target");
    fs::create_dir(&target).unwrap();
    let stopped_guard = RedirectGuard::new(stopped.clone(), &target);
    assert!(run_with_poll(&d.0, Duration::from_secs(1), &stop, || Ok(json!({}))).is_err());
    fs::remove_dir(&target).unwrap();
    assert!(run_with_poll(&d.0, Duration::from_secs(1), &stop, || Ok(json!({}))).is_err());
    drop(stopped_guard);

    // Dangling redirect at service.json causes service::stop to fail closed.
    let service_json = d.0.join("service.json");
    let reg_target = d.0.join("reg-target");
    fs::create_dir(&reg_target).unwrap();
    let _reg_guard = RedirectGuard::new(service_json, &reg_target);
    fs::remove_dir(&reg_target).unwrap();
    assert!(service::stop(&d.0, Duration::from_millis(50)).is_err());
}

fn http_get(port: u16, path: &str, extra: &str) -> String {
    use std::io::{Read, Write};
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    c.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra}\r\n").as_bytes())
        .unwrap();
    let mut out = Vec::new();
    c.read_to_end(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}
fn header<'a>(response: &'a str, name: &str) -> Option<&'a str> {
    response
        .split("\r\n\r\n")
        .next()?
        .lines()
        .find_map(|l| {
            l.split_once(": ")
                .filter(|(n, _)| n.eq_ignore_ascii_case(name))
        })
        .map(|(_, v)| v)
}

#[test]
fn http_api_is_off_by_default_and_unpublished() {
    let d = State::new();
    let dir = d.0.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let runner = thread::spawn(move || {
        run_with_poll(&dir, Duration::from_millis(25), &flag, || {
            Ok(json!({"weekly_pct":1}))
        })
    });
    until(|| live_status(&d.0).is_ok());
    let ep: Value = serde_json::from_slice(&fs::read(d.0.join("local-api.json")).unwrap()).unwrap();
    assert!(ep.get("http_port").is_none(), "{ep}");
    stop.store(true, Ordering::Relaxed);
    runner.join().unwrap().unwrap();
}

#[test]
fn opt_in_http_api_serves_loopback_with_private_bearer_token() {
    let d = State::new();
    let dir = d.0.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let options = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({"anthropic": {"api_key_env": "ANTHROPIC_API_KEY", "api_key": "sk-ant-never"}}),
        ..Options::default()
    };
    let changed = Arc::new(AtomicBool::new(false));
    let poll_changed = changed.clone();
    let runner = thread::spawn(move || {
        run_with_options(
            &dir,
            Duration::from_millis(25),
            &flag,
            || {
                let pct = if poll_changed.load(Ordering::Relaxed) {
                    8
                } else {
                    7
                };
                Ok(json!({"weekly_pct":pct,"level":"under"}))
            },
            &options,
        )
    });
    until(|| live_status(&d.0).is_ok());
    let ep: Value = serde_json::from_slice(&fs::read(d.0.join("local-api.json")).unwrap()).unwrap();
    let port = ep["http_port"].as_u64().unwrap() as u16;
    let token = ep["token"].as_str().unwrap().to_owned();
    assert_ne!(port, ep["port"].as_u64().unwrap() as u16);
    let bearer = format!("Authorization: Bearer {token}\r\n");

    // Health is public; every data route needs the private token.
    assert!(http_get(port, "/v1/health", "").starts_with("HTTP/1.1 200 OK\r\n"));
    for path in ["/v1/status", "/v1/pacing", "/v1/providers"] {
        for extra in [
            String::new(),
            "Authorization: Bearer wrong\r\n".to_owned(),
            format!("Authorization: Basic {token}\r\n"),
        ] {
            let denied = http_get(port, path, &extra);
            assert!(
                denied.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
                "{path} {denied}"
            );
            assert_eq!(header(&denied, "WWW-Authenticate"), Some("Bearer"));
            assert!(!denied.contains(&token) && !denied.contains("weekly_pct"));
        }
        let ok = http_get(port, path, &bearer);
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{path} {ok}");
        let tag = header(&ok, "ETag").unwrap();
        let conditional = format!("{bearer}If-None-Match: {tag}\r\n");
        if path == "/v1/status" {
            assert!(ok.contains("\"weekly_pct\":7") && !ok.contains(&token));
            changed.store(true, Ordering::Relaxed);
            until(|| live_status(&d.0).is_ok_and(|s| s["weekly_pct"] == 8));
            let updated = http_get(port, path, &conditional);
            assert!(updated.starts_with("HTTP/1.1 200 OK\r\n"), "{updated}");
            assert!(updated.contains("\"weekly_pct\":8"), "{updated}");
            assert_ne!(header(&updated, "ETag").unwrap(), tag);
        } else {
            let cached = http_get(port, path, &conditional);
            assert!(
                cached.starts_with("HTTP/1.1 304 Not Modified\r\n"),
                "{path} {cached}"
            );
            assert_eq!(header(&cached, "ETag"), Some(tag));
        }
    }
    let providers = http_get(port, "/v1/providers", &bearer);
    assert!(providers.contains("ANTHROPIC_API_KEY") && !providers.contains("sk-ant-never"));

    stop.store(true, Ordering::Relaxed);
    runner.join().unwrap().unwrap();
    // Stopping closes the HTTP listener with the loop.
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
}

#[test]
fn opt_in_http_api_serves_loopback_with_private_bearer_token_status_revalidation() {
    use fw_daemon::http::{BearerToken, LoopbackServer, Snapshot};

    let token = "0123456789abcdef0123456789abcdef";
    let server = LoopbackServer::bind(0, Some(BearerToken::new(token).unwrap())).unwrap();
    let port = server.local_addr().unwrap().port();
    let runner = thread::spawn(move || {
        // Advance the snapshot by request count so scheduling cannot change the validator.
        for pct in [7, 7, 8] {
            let snapshot = Snapshot {
                status: &json!({"weekly_pct": pct}),
                providers: &Value::Null,
            };
            until(|| server.serve_one(&snapshot).unwrap());
        }
    });

    let bearer = format!("Authorization: Bearer {token}\r\n");
    let first = http_get(port, "/v1/status", &bearer);
    assert!(first.starts_with("HTTP/1.1 200 OK\r\n"), "{first}");
    let tag = header(&first, "ETag").unwrap();
    let conditional = format!("{bearer}If-None-Match: {tag}\r\n");
    let cached = http_get(port, "/v1/status", &conditional);
    assert!(
        cached.starts_with("HTTP/1.1 304 Not Modified\r\n"),
        "{cached}"
    );
    assert_eq!(header(&cached, "ETag"), Some(tag));
    assert_eq!(cached.split_once("\r\n\r\n").unwrap().1, "");
    let updated = http_get(port, "/v1/status", &conditional);
    assert!(updated.starts_with("HTTP/1.1 200 OK\r\n"), "{updated}");
    assert!(updated.contains("\"weekly_pct\":8"), "{updated}");
    assert_ne!(header(&updated, "ETag").unwrap(), tag);
    runner.join().unwrap();
}

#[test]
fn opt_in_http_api_fails_closed_without_publishing_when_it_cannot_bind() {
    let d = State::new();
    let busy = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = busy.local_addr().unwrap().port();
    let stop = AtomicBool::new(false);
    let options = Options {
        http: HttpConfig {
            enabled: true,
            port,
        },
        providers: Value::Null,
        ..Options::default()
    };
    let r = run_with_options(
        &d.0,
        Duration::from_millis(25),
        &stop,
        || Ok(json!({})),
        &options,
    );
    assert!(r.is_err());
    assert!(!d.0.join("local-api.json").exists());
    assert!(!d.0.join("status.json").exists());
    drop(busy);
}

#[test]
fn cli_run_reads_daemon_http_switch_from_skill_config() {
    use std::io::Write;
    let d = State::new();
    let daemon = d.0.join("daemon");
    fs::create_dir(&daemon).unwrap();
    // Stop the nested runner even if an assertion fails (State only stops its root).
    struct StopOnDrop(PathBuf);
    impl Drop for StopOnDrop {
        fn drop(&mut self) {
            let _ = service::stop(&self.0, Duration::from_secs(5));
        }
    }
    let _runner = StopOnDrop(daemon.clone());
    // A bad port with the switch on fails closed: --run refuses to start.
    fs::write(
        d.0.join("config.json"),
        br#"{"daemon_http":{"enabled":true,"port":"x"}}"#,
    )
    .unwrap();
    let mut cmd = Command::new(binary());
    cmd.args(["--run", "--json", "--state-dir"]).arg(&daemon);
    let out = cmd.output().unwrap();
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["error"].as_str().unwrap().contains("daemon_http.port"),
        "{v}"
    );
    assert!(!daemon.join("local-api.json").exists());
    // Switched on correctly, the detached runner publishes http_port.
    let mut f = fs::File::create(d.0.join("config.json")).unwrap();
    f.write_all(br#"{"meters":[],"limits_only":true,"daemon_http":{"enabled":true}}"#).unwrap();
    drop(f);
    let (ok, start) = cli(&daemon, "--start");
    assert!(ok, "{start}");
    let ep: Value =
        serde_json::from_slice(&fs::read(daemon.join("local-api.json")).unwrap()).unwrap();
    let port = ep["http_port"].as_u64().unwrap() as u16;
    assert!(http_get(port, "/v1/status", "").starts_with("HTTP/1.1 401 "));
    let token = ep["token"].as_str().unwrap();
    assert!(
        http_get(
            port,
            "/v1/status",
            &format!("Authorization: Bearer {token}\r\n")
        )
        .starts_with("HTTP/1.1 200 ")
    );
}
