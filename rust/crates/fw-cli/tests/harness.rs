use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
const TOKEN: &str = "00112233445566778899aabbccddeeff";
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct SkillDir(PathBuf);

impl SkillDir {
    fn new() -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fw-cli-harness-{}-{id}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join("daemon")).unwrap();
        Self(dir)
    }

    fn endpoint(&self, port: u16, token: &str) {
        fs::write(
            self.0.join("daemon/local-api.json"),
            json!({"http_port": port, "token": token, "port": 123, "instance": "test"}).to_string(),
        )
        .unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command("harness").args(args).output().unwrap()
    }

    fn command(&self, name: &str) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.arg(name).env("FW_SKILL_DIR", &self.0);
        cmd
    }
}

impl SkillDir {
    /// Run with `stdin_bytes` piped to the child's stdin.
    fn run_stdin(&self, args: &[&str], stdin_bytes: &[u8]) -> Output {
        let mut child = Command::new(BIN)
            .args(["harness"])
            .args(args)
            .env("FW_SKILL_DIR", &self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let bytes = stdin_bytes.to_vec();
        // The child may exit before reading everything (oversized input): ignore pipe errors.
        let writer = thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
        let output = child.wait_with_output().unwrap();
        writer.join().unwrap();
        output
    }
}

impl Drop for SkillDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("daemon/local-api.json"));
        let _ = fs::remove_dir(self.0.join("daemon"));
        let _ = fs::remove_dir(&self.0);
    }
}

struct Request {
    line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn mock(
    skill: &SkillDir,
    status: u16,
    extra_headers: &str,
    body: Value,
) -> (u16, JoinHandle<Request>) {
    mock_with(skill, status, extra_headers, move |_| body)
}

fn mock_with(
    skill: &SkillDir,
    status: u16,
    extra_headers: &str,
    reply: impl FnOnce(&Request) -> Value + Send + 'static,
) -> (u16, JoinHandle<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let extra_headers = extra_headers.to_owned();
    listener.set_nonblocking(true).unwrap();
    skill.endpoint(port, TOKEN);
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("mock did not accept a request: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut headers = Vec::new();
        let mut length = 0;
        loop {
            let mut header = String::new();
            assert!(reader.read_line(&mut header).unwrap() > 0);
            if header == "\r\n" {
                break;
            }
            let (name, value) = header.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
            headers.push((name.to_ascii_lowercase(), value.trim().into()));
        }
        let mut request_body = vec![0; length];
        reader.read_exact(&mut request_body).unwrap();
        let request = Request {
            line: line.trim_end().into(),
            headers,
            body: request_body,
        };
        let response = reply(&request).to_string();
        write!(
            socket,
            "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{response}",
            response.len(),
        ).unwrap();
        request
    });
    (port, server)
}

fn assert_authenticated(request: &Request) {
    assert_eq!(
        request
            .headers
            .iter()
            .filter(|(name, _)| name == "authorization")
            .collect::<Vec<_>>(),
        vec![&("authorization".to_owned(), format!("Bearer {TOKEN}"))],
    );
}

fn document(output: &Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code));
    assert!(output.stderr.is_empty());
    assert!(output.stdout.is_ascii());
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    if doc.get("command").is_some() {
        assert_eq!(doc["code"], code);
        return doc["data"].clone();
    }
    doc // token-efficiency also returns a report in plain mode.
}

#[test]
fn traces_clear_with_id_only_removes_the_requested_threads_history() {
    let skill = SkillDir::new();
    for action in ["traces-clear", "traces-delete"] {
        let (_, server) = mock_with(&skill, 200, "", |request| {
            let mut history = vec![
                ("thread-A", 1),
                ("thread-AB", 2),
                ("thread-A", 3),
                ("thread-B", 4),
            ];
            let route = request.line.split_whitespace().nth(1).unwrap();
            // The daemon clears every row when the query is absent.
            let thread = route.strip_prefix("/v1/traces?thread_id=");
            history.retain(|(id, _)| thread.is_some_and(|selected| selected != *id));
            assert_eq!(history, [("thread-AB", 2), ("thread-B", 4)]);
            json!({"schema_version": 1, "deleted": 4 - history.len()})
        });
        let output = skill
            .command("ops")
            .args([action, "--id", "thread-A", "--json"])
            .output()
            .unwrap();
        let request = server.join().unwrap();
        assert_authenticated(&request);
        assert_eq!(
            request.line,
            "DELETE /v1/traces?thread_id=thread-A HTTP/1.1"
        );
        assert_eq!(document(&output, 0)["deleted"], 2);
    }
}

#[test]
fn invalid_trace_filters_fail_before_daemon_lookup() {
    let skill = SkillDir::new();
    for flags in [
        &["--id"][..],
        &["--id", ""],
        &["--id", "   "],
        &["--id", "a&thread_id=b"],
        &["--id", "../bad"],
        &["--id", "a", "--id", "b"],
        &["--body", r#"{"thread_id":"a"}"#],
        &["--id", "a", "--body", "{}"],
    ] {
        let output = skill
            .command("ops")
            .args(["traces-clear", "--json"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(document(&output, 2)["error"]["code"], "invalid_arguments");
    }
}

#[test]
fn bare_traces_clear_keeps_the_explicit_clear_all_operation() {
    let skill = SkillDir::new();
    let (_, server) = mock(&skill, 200, "", json!({"schema_version": 1, "deleted": 4}));
    let output = skill.command("ops").arg("traces-clear").output().unwrap();
    assert_eq!(server.join().unwrap().line, "DELETE /v1/traces HTTP/1.1");
    assert_eq!(document(&output, 0)["deleted"], 4);
}

#[test]
fn explicit_profile_wins_and_missing_credentials_never_fall_back_to_primary() {
    let primary = SkillDir::new();
    let isolated = SkillDir::new();
    let guard = TcpListener::bind("127.0.0.1:0").unwrap();
    guard.set_nonblocking(true).unwrap();
    primary.endpoint(guard.local_addr().unwrap().port(), &"b".repeat(32));
    for (command, args, report) in [
        (
            "ops",
            &["traces-clear", "--id", "thread-A", "--json"][..],
            json!({"schema_version": 1, "deleted": 2}),
        ),
        (
            "token-efficiency",
            &["apply", "--dry-run"],
            json!({"dry_run": true, "changes": [
                {"provider": "codex", "diff": [], "backup_id": null},
                {"provider": "claude", "diff": [], "backup_id": null}
            ]}),
        ),
    ] {
        let mut cmd = primary.command(command);
        cmd.current_dir(&primary.0)
            .args(args)
            .arg("--skill-dir")
            .arg(&isolated.0);
        let missing = cmd.output().unwrap();
        assert_eq!(
            document(&missing, 3)["error"]["code"],
            "daemon_unconfigured"
        );

        let (_, server) = mock(&isolated, 200, "", report.clone());
        let output = cmd.output().unwrap();
        assert_authenticated(&server.join().unwrap());
        assert_eq!(document(&output, 0), report);
        fs::remove_file(isolated.0.join("daemon/local-api.json")).unwrap();

        // --staging belongs to fw-daemon. Never ignore it and contact primary.
        for extra in [
            &["--staging"][..],
            &["--skill-dir", primary.0.to_str().unwrap()],
        ] {
            let ambiguous = primary
                .command(command)
                .args(args)
                .arg("--skill-dir")
                .arg(&isolated.0)
                .args(extra)
                .output()
                .unwrap();
            assert_eq!(ambiguous.status.code(), Some(2));
        }
    }
    assert!(matches!(guard.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}

fn token_reply(args: &[&str], status: u16, report: &Value) -> (Request, Output) {
    let skill = SkillDir::new();
    let (_, server) = mock(&skill, status, "", report.clone());
    let mut cmd = skill.command("token-efficiency");
    let output = cmd.args(args).output().unwrap();
    let request = server.join().unwrap();
    assert_authenticated(&request);
    (request, output)
}

fn token_status() -> Value {
    let providers = ["codex", "gemini", "claude"].map(|provider| {
        json!({"provider": provider, "current": {}, "recommended": {},
               "drift": "missing_file", "backups": [], "error": null})
    });
    json!({"rtk_available": false, "providers": providers})
}

#[test]
fn token_efficiency_accepts_daemon_reports_and_keeps_diffs_and_backup_ids() {
    let diff = json!([{"field": "tool_output_token_limit", "before": 12000, "after": 10000}]);
    for (args, line, report) in [
        (
            &["status"][..],
            "GET /v1/token-efficiency/status HTTP/1.1",
            token_status(),
        ),
        (
            &["apply", "--provider", "codex", "--dry-run"],
            "POST /v1/token-efficiency/apply HTTP/1.1",
            json!({"dry_run": true, "changes": [{"provider": "codex", "diff": diff, "backup_id": null}]}),
        ),
        (
            &["apply", "--provider", "codex"],
            "POST /v1/token-efficiency/apply HTTP/1.1",
            json!({"dry_run": false, "changes": [{"provider": "codex", "diff": diff, "backup_id": "codex-1"}]}),
        ),
        (
            &["apply", "--provider", "codex"],
            "POST /v1/token-efficiency/apply HTTP/1.1",
            json!({"dry_run": false, "changes": [{"provider": "codex", "diff": [], "backup_id": null}]}),
        ),
        (
            &["rollback", "--provider", "codex"],
            "POST /v1/token-efficiency/rollback HTTP/1.1",
            json!({"provider": "codex", "backup_id": "codex-1", "pre_rollback_backup_id": "codex-2"}),
        ),
        (
            &["rollback", "--provider", "codex", "--backup-id", "codex-1"],
            "POST /v1/token-efficiency/rollback HTTP/1.1",
            json!({"provider": "codex", "backup_id": "codex-1", "pre_rollback_backup_id": "codex-2"}),
        ),
    ] {
        let (request, output) = token_reply(args, 200, &report);
        assert_eq!(request.line, line);
        assert_eq!(document(&output, 0), report);
    }
}

#[test]
fn token_efficiency_rejects_reports_for_different_operations() {
    let apply = &["apply", "--provider", "codex"][..];
    let rollback = ["rollback", "--provider", "codex", "--backup-id", "codex-1"];
    let codex = json!({"provider": "codex", "diff": [], "backup_id": null});
    let claude = json!({"provider": "claude", "diff": [], "backup_id": null});
    let restored =
        json!({"provider": "codex", "backup_id": "codex-2", "pre_rollback_backup_id": "codex-3"});
    for (args, report) in [
        (apply, json!({"dry_run": true, "changes": []})),
        (apply, json!({"dry_run": true, "changes": [codex]})),
        (
            &["apply", "--dry-run"],
            json!({"dry_run": false, "changes": [claude, codex]}),
        ),
        (apply, json!({"dry_run": false, "changes": []})),
        (apply, json!({"dry_run": false, "changes": [claude]})),
        (apply, json!({"dry_run": false, "changes": [codex, claude]})),
        (&["apply"], json!({"dry_run": false, "changes": [codex]})),
        (
            &["apply"],
            json!({"dry_run": false, "changes": [codex, codex]}),
        ),
        (&["rollback", "--provider", "claude"], restored.clone()),
        (&rollback, restored),
    ] {
        let (_, output) = token_reply(args, 200, &report);
        assert_eq!(
            document(&output, 5)["error"]["code"],
            "invalid_daemon_response",
            "{args:?}"
        );
    }
}

#[test]
fn unversioned_reports_are_only_accepted_for_token_efficiency() {
    let skill = SkillDir::new();
    let (_, server) = mock(&skill, 200, "", json!({"traces": []}));
    let output = skill
        .command("ops")
        .args(["traces", "--json"])
        .output()
        .unwrap();
    server.join().unwrap();
    assert_eq!(
        document(&output, 5)["error"]["code"],
        "invalid_daemon_response"
    );
}

#[test]
fn token_efficiency_keeps_http_contract_and_provider_failures_nonzero() {
    for (status, report, error) in [
        (
            202,
            json!({"dry_run": true, "changes": [
                {"provider": "claude", "diff": []}, {"provider": "codex", "diff": []}
            ]}),
            "invalid_daemon_response",
        ),
        (
            409,
            json!({"error": {"code": "conflict"}}),
            "daemon_http_error",
        ),
        (
            200,
            json!({"schema_version": 2, "dry_run": true, "changes": [
                {"provider": "claude", "diff": []}, {"provider": "codex", "diff": []}
            ]}),
            "invalid_daemon_response",
        ),
        (
            200,
            json!({"schema_version": 1, "error": {"code": "failed"}}),
            "invalid_daemon_response",
        ),
        (
            200,
            json!({"dry_run": true, "changes": [
                {"provider": "claude", "diff": []}, {"provider": "codex", "diff": false}
            ]}),
            "invalid_daemon_response",
        ),
        (
            200,
            json!({"providers": [], "rtk_available": true}),
            "invalid_daemon_response",
        ),
    ] {
        let (_, output) = token_reply(&["apply", "--dry-run"], status, &report);
        assert_eq!(document(&output, if status == 409 { 4 } else { 5 })["error"]["code"], error);
    }
    let mut report = token_status();
    report["providers"][2]["error"] = json!("config_unavailable");
    let (_, output) = token_reply(&["status"], 200, &report);
    assert_eq!(document(&output, 5), report);
}

#[test]
fn status_calls_authenticated_daemon_status() {
    let skill = SkillDir::new();
    let (_, server) = mock(
        &skill,
        200,
        "",
        json!({
            "schema_version": 1, "status": {"token": TOKEN}, "harness": {"configured": true}
        }),
    );
    let output = skill.run(&["status", "--json"]);
    let request = server.join().unwrap();
    assert_eq!(request.line, "GET /v1/status HTTP/1.1");
    assert!(request.body.is_empty());
    assert_authenticated(&request);
    assert_eq!(
        document(&output, 0),
        json!({
            "schema_version": 1, "ok": true, "harness": {"configured": true}
        })
    );
}

#[test]
fn status_fails_closed_for_legacy_and_disabled_harness() {
    let skill = SkillDir::new();
    for response in [
        json!({"schema_version": 1, "status": {"level": "ok"}}),
        json!({"schema_version": 1, "harness": {"configured": false}}),
    ] {
        let (_, server) = mock(&skill, 200, "", response);
        let output = skill.run(&["status", "--json"]);
        server.join().unwrap();
        let body = document(&output, 3);
        assert_eq!(body["error"]["code"], "harness_unconfigured");
        assert_eq!(body["ok"], false);
    }
}

#[test]
fn prompt_dispatches_model_and_prompt_with_bearer() {
    let skill = SkillDir::new();
    let (port, server) = mock(
        &skill,
        200,
        "",
        json!({
            "schema_version": 1, "ok": true, "content": "Héllo"
        }),
    );
    let endpoint = format!("http://localhost:{port}");
    let output = skill.run(&[
        "prompt",
        "--prompt",
        "Line one\nDeux é",
        "--model",
        "test-model",
        "--endpoint",
        &endpoint,
        "--json",
    ]);
    let request = server.join().unwrap();
    assert_eq!(request.line, "POST /v1/harness/prompt HTTP/1.1");
    assert_authenticated(&request);
    assert!(request
        .headers
        .contains(&("content-type".into(), "application/json".into())));
    assert_eq!(
        serde_json::from_slice::<Value>(&request.body).unwrap(),
        json!({
            "prompt": "Line one\nDeux é", "model": "test-model"
        })
    );
    assert_eq!(
        document(&output, 0),
        json!({
            "schema_version": 1, "ok": true, "content": "Héllo"
        })
    );
}

#[test]
fn http_failures_keep_status_and_discard_remote_error_strings() {
    let skill = SkillDir::new();
    for status in [302, 401, 403, 404, 429, 500, 503] {
        let (_, server) = mock(
            &skill,
            status,
            "Location: http://example.invalid/\r\n",
            json!({
                "error": {"code": TOKEN, "message": "never print this remote diagnostic"}
            }),
        );
        let output = skill.run(&["prompt", "--prompt", "mock request", "--json"]);
        let request = server.join().unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&request.body).unwrap(),
            json!({"prompt": "mock request"})
        );
        let body = document(&output, if matches!(status, 401 | 403 | 429) { 4 } else { 5 });
        assert_eq!(body["error"]["code"], "daemon_http_error");
        assert_eq!(body["error"]["http_status"], status);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains(TOKEN));
        assert!(!stdout.contains("never print"));
    }
}

#[test]
fn output_redacts_echoed_bearer_and_known_secrets() {
    let skill = SkillDir::new();
    let other_secret = ["sk-", "synthetic0123456789abcdef"].concat();
    for format in [vec![], vec!["--json"]] {
        let (_, server) = mock(
            &skill,
            200,
            "",
            json!({
                "schema_version": 1, "ok": true,
                "content": format!("answer {TOKEN}\n{other_secret}\u{1b}"),
                "debug": "never print this metadata"
            }),
        );
        let mut args = vec!["prompt", "--prompt", "hello"];
        args.extend(format.iter().copied());
        let output = skill.run(&args);
        server.join().unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("answer <redacted>"));
        assert!(!stdout.contains(TOKEN));
        assert!(!stdout.contains(&other_secret));
        assert!(!stdout.contains("never print"));
        assert!(!stdout.contains('\u{1b}'));
        assert!(!stdout.contains(r"\u001b"));
    }
}

#[test]
fn malformed_success_and_explicit_failure_are_errors() {
    let skill = SkillDir::new();
    for (response, code) in [
        (
            json!({"schema_version": 1, "ok": true}),
            "invalid_daemon_response",
        ),
        (
            json!({"schema_version": 2, "ok": true, "content": TOKEN}),
            "invalid_daemon_response",
        ),
        (
            json!({"schema_version": 1, "ok": false, "error": TOKEN}),
            "harness_failed",
        ),
    ] {
        let (_, server) = mock(&skill, 200, "", response);
        let output = skill.run(&["prompt", "--prompt", "hello", "--json"]);
        server.join().unwrap();
        assert_eq!(document(&output, 5)["error"]["code"], code);
        assert!(!String::from_utf8(output.stdout).unwrap().contains(TOKEN));
    }
}

#[test]
fn missing_configuration_and_unreachable_listener_fail_closed() {
    let skill = SkillDir::new();
    let output = skill.run(&["status", "--json"]);
    assert_eq!(document(&output, 3)["error"]["code"], "daemon_unconfigured");
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    skill.endpoint(port, TOKEN);
    let output = skill.run(&["status", "--json"]);
    assert_eq!(document(&output, 3)["error"]["code"], "daemon_unreachable");
}

#[test]
fn refuses_to_send_bearer_to_an_unpublished_port() {
    let skill = SkillDir::new();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let port = socket.local_addr().unwrap().port();
    skill.endpoint(if port == 123 { 124 } else { 123 }, TOKEN);
    let endpoint = format!("http://127.0.0.1:{port}");
    let output = skill.run(&[
        "prompt",
        "--prompt",
        "hello",
        "--endpoint",
        &endpoint,
        "--json",
    ]);
    assert_eq!(document(&output, 4)["error"]["code"], "daemon_unconfigured");
    assert!(
        matches!(socket.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn invalid_arguments_keep_exit_two_without_echoing_input() {
    let skill = SkillDir::new();
    for args in [
        vec!["prompt", "--json"],
        vec!["prompt", "--prompt", " ", "--json"],
        vec![
            "status",
            "--endpoint",
            "http://localhost:80/secret",
            "--json",
        ],
        vec!["prompt", "--prompt", "hello", TOKEN, "--json"],
    ] {
        let output = skill.run(&args);
        assert_eq!(document(&output, 2)["error"]["code"], "invalid_arguments");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains(TOKEN));
        assert!(!stdout.contains("/secret"));
    }
}

#[test]
fn prompt_stdin_sends_large_multiline_prompt_without_argv_exposure() {
    let skill = SkillDir::new();
    let line = "Zeile eins: Déjà vu \u{1f680} line of text for the prompt\n";
    let prompt = line.repeat(48 * 1024 / line.len() + 1);
    assert!(prompt.len() >= 48 * 1024 && prompt.contains('\n'));
    let (_, server) = mock(
        &skill,
        200,
        "",
        json!({"schema_version": 1, "ok": true, "content": "done"}),
    );
    let args = [
        "prompt",
        "--prompt-stdin",
        "--model",
        "test-model",
        "--json",
    ];
    assert!(args.iter().all(|arg| !arg.contains("Zeile")));
    let output = skill.run_stdin(&args, prompt.as_bytes());
    let request = server.join().unwrap();
    assert_eq!(request.line, "POST /v1/harness/prompt HTTP/1.1");
    assert_authenticated(&request);
    assert_eq!(
        serde_json::from_slice::<Value>(&request.body).unwrap(),
        json!({"prompt": prompt, "model": "test-model"})
    );
    assert_eq!(
        document(&output, 0),
        json!({"schema_version": 1, "ok": true, "content": "done"})
    );
}

#[test]
fn prompt_stdin_rejections_send_no_network_request() {
    let skill = SkillDir::new();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    skill.endpoint(socket.local_addr().unwrap().port(), TOKEN);
    let oversized = vec![b'a'; 256 * 1024 + 1];
    let cases: Vec<(Vec<&str>, &[u8])> = vec![
        (vec!["prompt", "--prompt-stdin", "--json"], b""),
        (vec!["prompt", "--prompt-stdin", "--json"], b" \n\t\r\n"),
        (
            vec!["prompt", "--prompt-stdin", "--json"],
            &[0xff, 0xfe, b'x'],
        ),
        (vec!["prompt", "--prompt-stdin", "--json"], &oversized),
        (
            vec!["prompt", "--prompt", "hello", "--prompt-stdin", "--json"],
            b"hello",
        ),
        (
            vec!["prompt", "--prompt-stdin", "--prompt", "hello", "--json"],
            b"hello",
        ),
        (
            vec!["prompt", "--prompt-stdin", "--prompt-stdin", "--json"],
            b"hello",
        ),
        (vec!["prompt", "--json"], b"hello"),
        (vec!["status", "--prompt-stdin", "--json"], b"hello"),
    ];
    for (args, stdin) in cases {
        let output = skill.run_stdin(&args, stdin);
        assert_eq!(
            document(&output, 2)["error"]["code"],
            "invalid_arguments",
            "{args:?}"
        );
    }
    assert!(
        matches!(socket.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn prompt_stdin_applies_the_same_serialized_limit_as_prompt() {
    let skill = SkillDir::new();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    skill.endpoint(socket.local_addr().unwrap().port(), TOKEN);
    // Raw size is under 256 KiB but JSON escaping pushes the request over it.
    let escaped = "a\n".repeat(100 * 1024);
    let output = skill.run_stdin(&["prompt", "--prompt-stdin", "--json"], escaped.as_bytes());
    let body = document(&output, 2);
    assert_eq!(body["error"]["code"], "invalid_arguments");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("256 KiB"));
    assert!(
        matches!(socket.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn prompt_stdin_never_reads_a_redirected_file_past_the_cap() {
    use std::io::Seek;
    let skill = SkillDir::new();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    skill.endpoint(socket.local_addr().unwrap().port(), TOKEN);
    let path = skill.0.join("stdin.bin");
    fs::write(&path, vec![b'a'; 512 * 1024]).unwrap();
    let mut file = fs::File::open(&path).unwrap();
    let output = Command::new(BIN)
        .args(["harness", "prompt", "--prompt-stdin", "--json"])
        .env("FW_SKILL_DIR", &skill.0)
        .stdin(Stdio::from(file.try_clone().unwrap()))
        .output()
        .unwrap();
    assert_eq!(document(&output, 2)["error"]["code"], "invalid_arguments");
    // The cap is 256 KiB + 1; a buffered reader would have advanced the shared offset further.
    let offset = file.stream_position().unwrap();
    drop(file);
    fs::remove_file(&path).unwrap();
    assert!(
        offset <= 256 * 1024 + 1,
        "stdin offset advanced to {offset}"
    );
    assert!(
        matches!(socket.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}
