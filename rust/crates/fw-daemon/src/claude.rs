//! Headless Claude control requests. Never sends a user turn.
use crate::{clock::epoch_now, meters, storage};
#[cfg(test)]
use chrono::DateTime;
use fw_core::json::{Limits, parse_strict};
use serde_json::{Map, Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{Receiver, sync_channel},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(30);
use meters::METER_FILE;
const FLAGS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--no-session-persistence",
    "--safe-mode",
    "--strict-mcp-config",
    "--tools",
    "",
    "--disable-slash-commands",
    "--permission-prompts",
    "none",
];

pub(crate) struct Poller {
    dir: PathBuf,
    every: Duration,
    claude: Option<PathBuf>,
    last_start: Option<Instant>,
}

impl Poller {
    pub(crate) fn new(dir: PathBuf, every: Duration, claude: Option<PathBuf>) -> Self {
        Self {
            dir,
            every,
            claude,
            last_start: None,
        }
    }

    /// `stage_home` points the probe at the provider's own login. What it returns is kept until
    /// the probe has ended.
    pub(crate) fn tick<Home>(
        &mut self,
        stage_home: impl FnOnce(&mut Command, Option<&crate::t3_quota::T3QuotaConfig>) -> io::Result<Home>,
    ) -> io::Result<()> {
        let claude = self.claude.clone();
        let skill = self.dir.parent().map(Path::to_path_buf);
        self.refresh(epoch_now(), Instant::now(), || {
            let exe = executable(claude.as_deref())
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Claude CLI unavailable"))?;
            let mut command = fw_core::child_env::command(exe, fw_core::child_env::Child::Claude);
            let quota = skill.as_deref().and_then(|dir| crate::t3_quota::T3QuotaConfig::load(dir).ok());
            let _home = stage_home(&mut command, quota.as_ref())?;
            let dir = env::temp_dir().join(format!("fw-meter-probe-{}", storage::nonce()?));
            let builder = fs::DirBuilder::new();
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = builder;
                builder.mode(0o700);
                builder
            };
            builder.create(&dir)?;
            command
                .args(FLAGS)
                .current_dir(&dir)
                .env_remove("CLAUDECODE")
                .env_remove("CLAUDE_CODE_ENTRYPOINT")
                .env_remove("CLAUDE_CODE_SSE_PORT");
            let result = probe(command, TIMEOUT);
            let _ = fs::remove_dir(dir);
            result
        })
    }

    fn refresh(
        &mut self,
        now: f64,
        started: Instant,
        probe: impl FnOnce() -> io::Result<(Value, f64)>,
    ) -> io::Result<()> {
        let path = self.dir.join(METER_FILE);
        if self
            .last_start
            .is_some_and(|last| started.duration_since(last) < self.every)
            || observed(&path)
                .is_some_and(|seen| (0.0..self.every.as_secs_f64()).contains(&(now - seen)))
        {
            return Ok(());
        }
        self.last_start = Some(started);
        let (body, seen) = probe()?;
        let rate_limits = limits(&body, seen)?;
        let until = Instant::now() + Duration::from_secs(2);
        let sidecar = self.dir.join("claude_meter.json.lock");
        let _lock = loop {
            if let Some(lock) = meter_lock(&sidecar)? {
                break lock;
            }
            if Instant::now() >= until {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Claude meter writer busy",
                ));
            }
            thread::sleep(Duration::from_millis(20));
        };
        let written = epoch_now();
        if observed(&path).is_some_and(|old| (seen..=written + 300.0).contains(&old)) {
            return Ok(());
        }
        storage::atomic(
            &path,
            &serde_json::to_vec(&json!({
                "v": 1, "source": "get_usage", "session_id": null,
                "observed_at": seen, "written_at": written, "rate_limits": rate_limits,
            }))?,
            None,
        )
    }
}

fn observed(path: &Path) -> Option<f64> {
    let limits = Limits::default();
    let bytes = storage::read(path, limits.max_bytes).ok()?;
    let value = parse_strict(&bytes, limits).ok()?;
    meters::epoch(&value["observed_at"])
}

#[cfg(not(windows))]
use storage::lock as meter_lock;

#[cfg(windows)]
#[allow(unsafe_code, reason = "locks the meter file through LockFileEx")]
fn meter_lock(path: &Path) -> io::Result<Option<fs::File>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::ERROR_LOCK_VIOLATION,
        Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx},
        System::IO::OVERLAPPED,
    };
    let (file, _) = storage::regular(
        path,
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false),
    )?;
    // Match msvcrt.locking in usage_statusline.py: byte zero of the shared sidecar.
    // SAFETY: OVERLAPPED holds only integers, a raw pointer and a handle; all-zero is valid.
    let mut offset: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: `file` owns the live handle and is not opened for overlapped I/O, so the call
    // finishes with `offset` before it returns. `offset` is writable and outlives the call.
    if unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut offset,
        )
    } != 0
    {
        return Ok(Some(file));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
        return Ok(None);
    }
    Err(error)
}

fn executable(configured: Option<&Path>) -> Option<PathBuf> {
    let override_env = env::var_os("CLAUDE_BIN")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let explicit = configured.or(override_env.as_deref());
    let name = explicit.unwrap_or_else(|| Path::new("claude"));
    let native = |path: PathBuf| {
        let path = if cfg!(windows) && path.extension().is_none() {
            path.with_extension("exe")
        } else {
            path
        };
        if cfg!(windows)
            && !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
        {
            return None;
        }
        path.is_file().then(|| path.canonicalize().ok()).flatten()
    };
    if explicit.is_some() && (name.is_absolute() || name.components().count() > 1) {
        return native(name.to_path_buf());
    }
    if let Some(path) = env::var_os("PATH")
        .into_iter()
        .flat_map(|p| env::split_paths(&p).collect::<Vec<_>>())
        .filter(|p| p.is_absolute())
        .find_map(|p| native(p.join(name)))
    {
        return Some(path);
    }
    if explicit.is_some() {
        return None;
    }
    if let Some(path) = env::home_dir().and_then(|p| native(p.join(".local/bin").join(name))) {
        return Some(path);
    }
    #[cfg(unix)]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        if let Some(path) = native(Path::new(dir).join(name)) {
            return Some(path);
        }
    }
    None
}

fn answer(rx: &Receiver<io::Result<Vec<u8>>>, deadline: Instant, id: &str) -> io::Result<Value> {
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "Claude usage probe timed out")
            })?;
        let bytes = rx.recv_timeout(remaining).map_err(|e| match e {
            std::sync::mpsc::RecvTimeoutError::Timeout => {
                io::Error::new(io::ErrorKind::TimedOut, "Claude usage probe timed out")
            }
            std::sync::mpsc::RecvTimeoutError::Disconnected => {
                io::Error::new(io::ErrorKind::UnexpectedEof, "Claude usage probe exited")
            }
        })??;
        let Ok(frame) = parse_strict(&bytes, Limits::default()) else {
            continue;
        };
        let reply = &frame["response"];
        if frame["type"] == "control_response" && reply["request_id"] == id {
            if reply["subtype"] != "success" {
                return Err(io::Error::other(
                    "Claude rejected the usage control request",
                ));
            }
            return Ok(reply["response"].clone());
        }
    }
}

fn probe(mut command: Command, timeout: Duration) -> io::Result<(Value, f64)> {
    let deadline = Instant::now() + timeout;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut process = fw_meters::ChildGuard::spawn_in_tree(&mut command)?;
    let mut stdin = process.child_mut().stdin.take().expect("piped stdin");
    let stdout = process.child_mut().stdout.take().expect("piped stdout");
    let (tx, rx) = sync_channel(4);
    thread::Builder::new()
        .name("claude-meter-output".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut frame = Vec::new();
                match reader
                    .by_ref()
                    .take(Limits::default().max_bytes as u64 + 1)
                    .read_until(b'\n', &mut frame)
                {
                    Ok(0) => break,
                    Ok(_) if frame.len() <= Limits::default().max_bytes => {
                        if tx.send(Ok(frame)).is_err() {
                            break;
                        }
                    }
                    Ok(_) => {
                        let _ = tx.send(Err(storage::invalid("Claude usage reply too large")));
                        break;
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        })?;
    for (id, request) in [
        ("fw-init", json!({"subtype": "initialize"})),
        (
            "fw-usage",
            json!({"subtype": "get_usage", "skip_behaviors": true}),
        ),
    ] {
        writeln!(
            stdin,
            "{}",
            json!({"type": "control_request", "request_id": id, "request": request})
        )?;
        let reply = answer(&rx, deadline, id)?;
        if id == "fw-usage" {
            let seen = epoch_now();
            drop(stdin);

            // Give the headless CLI a chance to exit on EOF before the guard reaps it.
            let exit_by = deadline.min(Instant::now() + Duration::from_millis(500));
            while Instant::now() < exit_by {
                if let Some(status) = process.try_wait_exited()? {
                    if !status.success() {
                        return Err(io::Error::other("Claude usage probe exited unsuccessfully"));
                    }
                    break;
                }
                let _ = rx.recv_timeout(Duration::from_millis(10));
            }
            return Ok((reply, seen));
        }
    }
    unreachable!("get_usage is the final request")
}

fn limits(body: &Value, now: f64) -> io::Result<Map<String, Value>> {
    let windows = fw_meters::claude_usage_limits::probe_windows(body, now)
        .map_err(storage::invalid)?;
    let mut normalized = Map::new();
    for (key, window) in windows {
        let Some((pct, reset)) = window else {
            continue;
        };
        normalized.insert(
            key.into(),
            json!({"used_percentage": pct, "resets_at": reset}),
        );
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{pace::Config, storage::tests::temp_root, worker::Worker};

    fn body(now: f64) -> Value {
        let reset = DateTime::from_timestamp(now as i64 + 300, 0)
            .unwrap()
            .to_rfc3339();
        json!({"rate_limits": {
            "five_hour": {"utilization": 0, "resets_at": reset},
            "seven_day": {"utilization": 34.5, "resets_at": reset},
        }})
    }

    #[test]
    fn opt_in_and_cadence_match_python_defaults() {
        let cadence = |v| Config::from_value(&v).meter_poll_every;
        assert_eq!(cadence(json!({})), None);
        assert_eq!(cadence(json!({"meter_poll":"true"})), None);
        assert_eq!(cadence(json!({"meter_poll":true,"meters":["codex"]})), None);
        assert_eq!(
            cadence(json!({"meter_poll":true})),
            Some(Duration::from_secs(600))
        );
        assert_eq!(
            cadence(json!({"meter_poll":true,"meter_poll_min":2.5})),
            Some(Duration::from_secs(150))
        );
        assert_eq!(
            cadence(json!({"meter_poll":true,"meter_poll_min":0})),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn probe_rejects_out_of_range_usage_and_out_of_span_resets() {
        let now = epoch_now();
        let mut reply = body(now);
        reply["rate_limits"]["seven_day"]["utilization"] = json!(100.01);
        assert!(limits(&reply, now).is_err());
        let mut reply = body(now);
        reply["rate_limits"]["five_hour"]["resets_at"] = json!(
            DateTime::from_timestamp(now as i64 + 86400, 0).unwrap().to_rfc3339()
        );
        assert!(limits(&reply, now).is_err());
    }

    #[test]
    fn accepts_real_zero_and_preserves_inactive_session_as_unknown() {
        let now = epoch_now();
        let mut reply = body(now);
        assert_eq!(
            limits(&reply, now).unwrap()["five_hour"]["used_percentage"],
            0.0
        );
        for inactive in [
            Value::Null,
            json!({"utilization": 0, "resets_at": null}),
            json!({"utilization": null, "resets_at": null}),
        ] {
            reply["rate_limits"]["five_hour"] = inactive;
            let parsed = limits(&reply, now).unwrap();
            assert!(!parsed.contains_key("five_hour"));
            assert_eq!(parsed["seven_day"]["used_percentage"], 34.5);
        }
    }

    #[test]
    fn failure_preserves_saved_bytes_and_is_throttled() {
        let dir = temp_root("fw-claude-meter-failure");
        let path = dir.join(METER_FILE);
        let now = epoch_now();
        let start = Instant::now();
        let old =
            json!({"observed_at":now - 599.0, "rate_limits":body(now)["rate_limits"]}).to_string();
        fs::write(&path, &old).unwrap();
        let every = Duration::from_secs(600);
        let mut poller = Poller::new(dir.clone(), every, None);
        poller
            .refresh(now, start, || panic!("fresh observation"))
            .unwrap();

        let mut invalid = body(now);
        invalid["rate_limits"]["seven_day"]["utilization"] = json!(false);
        assert!(
            poller
                .refresh(now + 1.0, start, || Ok((invalid, now)))
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), old);
        poller
            .refresh(now + 2.0, start + every - Duration::from_secs(1), || {
                panic!("failed attempts are throttled")
            })
            .unwrap();
        let error = poller
            .refresh(now + 601.0, start + every, || {
                Err(io::Error::new(io::ErrorKind::TimedOut, "mock timeout"))
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(fs::read_to_string(&path).unwrap(), old);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_missing_weekly_and_bad_reset_timestamps() {
        let now = epoch_now();
        let mut reply = body(now);
        for bad in [
            Value::Null,
            json!("2026-12-05T00:00:00"),
            json!("2099-01-01T00:00:00Z"),
        ] {
            reply["rate_limits"]["seven_day"]["resets_at"] = bad;
            assert!(limits(&reply, now).is_err());
        }
        reply["rate_limits"]
            .as_object_mut()
            .unwrap()
            .remove("seven_day");
        assert!(limits(&reply, now).is_err());
    }

    #[test]
    fn newer_statusline_observation_wins_and_future_clock_recovers() {
        let dir = temp_root("fw-claude-meter-race");
        let path = dir.join(METER_FILE);
        let now = epoch_now();
        let every = Duration::from_secs(600);
        let start = Instant::now();
        let mut poller = Poller::new(dir.clone(), every, None);
        let newer = json!({"observed_at":now + 1.0}).to_string();
        poller
            .refresh(now, start, || {
                fs::write(&path, &newer)?;
                Ok((body(now), now))
            })
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);
        fs::write(&path, json!({"observed_at":now + 301.0}).to_string()).unwrap();
        poller
            .refresh(now, start + every, || Ok((body(now), now)))
            .unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["source"], "get_usage");
        assert_eq!(saved["observed_at"], now);
        assert_eq!(saved["rate_limits"]["seven_day"]["used_percentage"], 34.5);
        fs::remove_dir_all(dir).unwrap();
    }

    // Run the test binary as a fixture command so the protocol exercises real pipes
    // on both Windows and Unix without a live Claude CLI or shell.
    #[test]
    fn mock_claude_child() {
        let Ok(mode) = env::var("FW_TEST_CLAUDE_CHILD") else {
            return;
        };
        if mode == "grandchild" {
            let lock = storage::lock(Path::new("child.lock")).unwrap().unwrap();
            fs::write("ready", b"").unwrap();
            thread::sleep(Duration::from_secs(10));
            drop(lock);
            return;
        }
        if mode == "tree" {
            // Deliberately leave the descendant for the probe's tree guard.
            #[allow(
                clippy::zombie_processes,
                reason = "the probe's process tree guard must reap this descendant"
            )]
            let _child = fixture("grandchild").stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !Path::new("ready").exists() {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
        }
        let mut lines = io::stdin().lock().lines();
        let mut receive = || {
            let line = lines.next().unwrap().unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        assert_eq!(
            receive(),
            json!({"type":"control_request","request_id":"fw-init",
            "request":{"subtype":"initialize"}})
        );
        if mode == "stall" {
            thread::sleep(Duration::from_secs(15));
            return;
        }
        println!("{{\"type\":\"system\"}}");
        println!(
            "{}",
            json!({"type":"control_response","response":{
            "request_id":"fw-init","subtype":"success","response":{}}})
        );
        assert_eq!(
            receive(),
            json!({"type":"control_request","request_id":"fw-usage",
            "request":{"subtype":"get_usage","skip_behaviors":true}})
        );
        let subtype = if mode == "reject" { "error" } else { "success" };
        println!(
            "{}",
            json!({"type":"control_response","response":{
            "request_id":"fw-usage","subtype":subtype,"response":body(epoch_now())}})
        );
        assert!(
            lines.next().is_none(),
            "probe must close stdin without sending a user turn"
        );
    }

    fn fixture(mode: &str) -> Command {
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", "claude::tests::mock_claude_child", "--nocapture"])
            .env("FW_TEST_CLAUDE_CHILD", mode);
        command
    }

    #[test]
    fn background_probe_saves_a_readable_meter_without_a_live_cli() {
        let dir = temp_root("fw-claude-meter-child");
        let mut poller = Poller::new(dir.clone(), Duration::from_secs(600), None);
        let worker = Worker::spawn(
            "fw-test-claude-meter",
            Duration::from_secs(600),
            move || {
                poller.refresh(epoch_now(), Instant::now(), || {
                    probe(fixture("ok"), Duration::from_secs(5))
                })
            },
        );
        let (_, result) = worker
            .wait_first(Duration::from_secs(8))
            .expect("worker result");
        assert!(result.is_ok(), "{result:?}");
        let meter = meters::claude_meter(&dir, &Config::default().zone, 30.0, epoch_now());
        assert_eq!(meter["ok"], true);
        assert_eq!(meter["five_hour"]["pct"], 0.0);
        assert_eq!(meter["seven_day"]["pct"], 34.5);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn successful_probe_reaps_grandchildren_before_home_cleanup() {
        let dir = storage::tests::TempDir::new("claude-tree");
        let mut cmd = fixture("tree");
        cmd.current_dir(dir.path());
        probe(cmd, Duration::from_secs(5)).unwrap();
        assert!(dir.path().join("ready").exists());
        let deadline = Instant::now() + Duration::from_secs(2);
        while storage::is_locked(&dir.path().join("child.lock")).unwrap() {
            assert!(Instant::now() < deadline, "meter grandchild survived");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn subprocess_rejection_and_timeout_fail_closed() {
        let err = probe(fixture("reject"), Duration::from_secs(5)).unwrap_err();
        assert!(err.to_string().contains("rejected"));
        let then = Instant::now();
        let err = probe(fixture("stall"), Duration::from_millis(200)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(then.elapsed() < Duration::from_secs(5));
    }
}
