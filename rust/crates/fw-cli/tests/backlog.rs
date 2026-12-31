use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, net::TcpListener, thread};

const TOKEN: &str = "00112233445566778899aabbccddeeff";
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        let name = format!("fw-cli-backlog-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(dir.join("daemon")).unwrap();
        Self(dir)
    }
    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fleet-watch"));
        cmd.arg("backlog").args(args).env("FW_SKILL_DIR", &self.0).output().unwrap()
    }
    /// Answers one request and returns its request line and body.
    fn exchange(&self, args: &[&str], status: u16, reply: Value) -> (Output, String, Value) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let record = json!({"http_port": listener.local_addr().unwrap().port(), "token": TOKEN});
        fs::write(self.0.join("daemon/local-api.json"), record.to_string()).unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let (mut head, mut length) = (Vec::new(), 0);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end().to_owned();
                if line.is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                head.push(line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let reply = reply.to_string();
            write!(
                socket,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
            assert!(head.iter().any(|line| line.contains(TOKEN)));
            (head[0].clone(), serde_json::from_slice(&body).unwrap())
        });
        let output = self.run(args);
        let (line, body) = server.join().unwrap();
        (output, line, body)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn each_action_sends_its_request() {
    let dir = Dir::new();
    for (args, line, body) in [
        (vec!["claim", "BL-0001", "--worker", "w", "--host", "pc-a", "--ttl", "60"], "POST /v1/backlog/BL-0001/claim",
            json!({"worker_id": "w", "host_id": "pc-a", "lease_ttl_s": 60})),
        (vec!["claim-next", "--worker", "w", "--project", "fw", "--slice", "s"], "POST /v1/backlog/claim-next",
            json!({"worker_id": "w", "project_id": "fw", "slice_id": "s"})),
        (vec!["heartbeat", "BL-0001", "--lease", "l", "--ttl", "90"], "POST /v1/backlog/BL-0001/heartbeat",
            json!({"lease_id": "l", "extend_ttl_s": 90})),
        (vec!["release", "BL-0001", "--force"], "POST /v1/backlog/BL-0001/release", json!({"force": true})),
        (vec!["complete", "BL-0001", "--lease", "l", "--pr", "https://example.com/1", "--sha", "abc"],
            "POST /v1/backlog/BL-0001/complete",
            json!({"lease_id": "l", "pr_url": "https://example.com/1", "head_sha": "abc"})),
        (vec!["split-slice", "--project", "fw", "--slice", "s", "--child", "one", "--files", "src/a, docs", "--child", "two"],
            "POST /v1/backlog/split-slice",
            json!({"project_id": "fw", "slice_id": "s", "children": [{"title": "one", "file_scope": ["src/a", "docs"]}, {"title": "two"}]})),
        (vec!["split-slice", "BL-0001", "--child", "one"], "POST /v1/backlog/split-slice",
            json!({"parent_id": "BL-0001", "children": [{"title": "one"}]})),
        (vec!["main", "local"], "PATCH /v1/toggles", json!({"fleet_sharing": {"backlog_main": "local"}})),
        (vec!["main", "clear"], "PATCH /v1/toggles", json!({"fleet_sharing": {"backlog_main": null}})),
    ] {
        let (output, sent, sent_body) = dir.exchange(&args, 200, json!({"ok": true, "lease_id": "l"}));
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(sent.starts_with(&format!("{line} ")), "{sent}");
        assert_eq!(sent_body, body);
    }
}

#[test]
fn a_lost_claim_fails_and_names_the_holder() {
    let dir = Dir::new();
    let lost = json!({"error": "already_claimed", "id": "BL-0001", "claimed_by_host": "pc-a", "worker_id": "w1",
        "expires_at": "2026-12-01T00:00:00Z"});
    let args = ["claim", "BL-0001", "--worker", "w2"];
    let (output, _, _) = dir.exchange(&args, 409, lost.clone());
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success() && output.stdout.is_empty());
    assert!(text.contains("already_claimed") && text.contains("held by pc-a"), "{text}");
    let (output, _, _) = dir.exchange(&[&args[..], &["--json"]].concat(), 409, lost);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!output.status.success());
    assert_eq!((&value["ok"], &value["http_status"], &value["claimed_by_host"]), (&json!(false), &json!(409), &json!("pc-a")));
    let down = json!({"error": {"code": "main_unreachable"}});
    let (output, _, _) = dir.exchange(&args, 503, down);
    assert!(!output.status.success() && String::from_utf8_lossy(&output.stderr).contains("main_unreachable"));
}

#[test]
fn bad_arguments_fail_before_a_request() {
    let dir = Dir::new();
    for args in [
        &["claim", "BL-0001"][..],
        &["claim", "--worker", "w"],
        &["claim", "../x", "--worker", "w"],
        &["claim", "BL-0001", "--worker", "w", "--ttl", "soon"],
        &["claim", "BL-0001", "BL-0002", "--worker", "w"],
        &["claim", "BL-0001", "--worker", "w", "--force"],
        &["claim-next", "BL-0001", "--worker", "w"],
        &["heartbeat", "BL-0001"],
        &["release", "BL-0001"],
        &["release", "BL-0001", "--force", "--lease", "l"],
        &["complete", "BL-0001"],
        &["split-slice", "--slice", "s", "--child", "one"],
        &["split-slice", "BL-0001"],
        &["split-slice", "BL-0001", "--files", "src", "--child", "one"],
        &["main"],
        &["steal"],
    ] {
        assert_eq!(dir.run(args).status.code(), Some(2), "{args:?}");
    }
    let help = dir.run(&["--help"]);
    assert!(help.status.success() && String::from_utf8_lossy(&help.stdout).contains("claim-next"));
}

#[test]
fn help_json_argument_boundaries() {
    let dir = Dir::new();
    let assert_invalid_json = |subcmd: &str, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_fleet-watch"))
            .arg(subcmd)
            .args(args)
            .env("FW_SKILL_DIR", &dir.0)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{subcmd} {args:?}: {out:?}");
        assert!(out.stderr.is_empty(), "{subcmd} {args:?} stderr: {:?}", String::from_utf8_lossy(&out.stderr));
        let body: Value = serde_json::from_slice(&out.stdout).expect("expected v1 JSON error on stdout");
        assert_eq!(body["ok"], false, "{subcmd} {args:?}: {body}");
        assert_eq!(body["schema_version"], 1, "{subcmd} {args:?}: {body}");
        assert_eq!(body["error"]["code"], "invalid_arguments", "{subcmd} {args:?}: {body}");
    };
    for args in [
        &["claim", "BL-1234", "--worker", "--help", "--json"][..],
        &["claim", "BL-1234", "--worker", "-h", "--json"],
        &["bogus", "--help", "--json"],
        &["claim", "BL-1234", "--workr", "w", "--help", "--json"],
        &["claim", "BL-1234", "--help", "--json"],
        &["--help", "--json"],
        &["-h", "--json"],
    ] {
        assert_invalid_json("backlog", args);
    }
    for args in [
        &["plan", "--file", "--help", "--json"][..],
        &["plan", "--file", "-h", "--json"],
        &["bogus", "--help", "--json"],
        &["plan", "--fil", "x.json", "--help", "--json"],
        &["plan", "--help", "--json"],
        &["--help", "--json"],
        &["-h", "--json"],
    ] {
        assert_invalid_json("onboard", args);
    }
    for (subcmd, args) in [
        ("backlog", &["--help"][..]),
        ("backlog", &["-h"]),
        ("backlog", &["claim", "--help"]),
        ("onboard", &["--help"]),
        ("onboard", &["-h"]),
        ("onboard", &["plan", "--help"]),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_fleet-watch"))
            .arg(subcmd)
            .args(args)
            .env("FW_SKILL_DIR", &dir.0)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{subcmd} {args:?}: {out:?}");
        assert!(out.stderr.is_empty());
        assert!(String::from_utf8_lossy(&out.stdout).contains("Usage:"));
    }
}
