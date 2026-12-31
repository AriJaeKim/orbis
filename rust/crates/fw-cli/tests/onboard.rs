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
        let name = format!("fw-cli-onboard-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(dir.join("daemon")).unwrap();
        Self(dir)
    }
    fn file(&self, bytes: &[u8]) -> String {
        let path = self.0.join("d2.json");
        fs::write(&path, bytes).unwrap();
        path.to_str().unwrap().to_owned()
    }
    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fleet-watch"));
        cmd.arg("onboard").args(args).env("FW_SKILL_DIR", &self.0).output().unwrap()
    }
    /// Answers one request per reply and returns each request line and body.
    fn exchange(&self, args: &[&str], replies: Vec<(u16, Value)>) -> (Output, Vec<(String, Value)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let record = json!({"http_port": listener.local_addr().unwrap().port(), "token": TOKEN});
        fs::write(self.0.join("daemon/local-api.json"), record.to_string()).unwrap();
        let server = thread::spawn(move || {
            replies.into_iter().map(|(status, reply)| {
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
                (head[0].clone(), serde_json::from_slice(&body).unwrap_or(Value::Null))
            }).collect()
        });
        let output = self.run(args);
        (output, server.join().unwrap())
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap()
}

#[test]
fn onboard_discover_and_plan_send_the_reviewed_file() {
    let dir = Dir::new();
    let (out, sent) = dir.exchange(&["discover", "--json"], vec![(200, json!({"host": "d2"}))]);
    assert_eq!((code(&out), sent[0].0.as_str()), (0, "GET /v1/onboarding/discover HTTP/1.1"));
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["host"], "d2");

    let desired = json!({"schema_version": 1, "role": "local_only"});
    // A byte order mark from Windows PowerShell is accepted.
    let file = dir.file(format!("\u{feff}{desired}").as_bytes());
    let plan = ["plan", "--file", &file, "--json"];
    let (out, sent) = dir.exchange(&plan, vec![(200, json!({"plan_hash": "aa", "blockers": []}))]);
    assert_eq!((code(&out), sent[0].0.as_str()), (0, "POST /v1/onboarding/plan HTTP/1.1"));
    assert_eq!(sent[0].1, desired);
    let blocked = json!({"plan_hash": "aa", "blockers": [{"code": "root_missing"}]});
    let (out, _) = dir.exchange(&plan, vec![(200, blocked)]);
    assert_eq!(code(&out), 3);
    assert!(String::from_utf8_lossy(&out.stdout).contains("root_missing"));
}

#[test]
fn onboard_apply_repeats_one_key_and_maps_every_refusal() {
    let dir = Dir::new();
    let desired = json!({"schema_version": 1, "role": "local_only"});
    let file = dir.file(desired.to_string().as_bytes());
    let hash = "ab".repeat(32);
    let apply = ["apply", "--file", &file, "--expect", &hash, "--json"];
    let host = || (200, json!({"host": "d2"}));
    let (out, first) = dir.exchange(&apply, vec![host(), (200, json!({"status": "applied", "drift": []}))]);
    assert_eq!((code(&out), first[1].0.as_str()), (0, "POST /v1/onboarding/apply HTTP/1.1"));
    assert_eq!((&first[1].1["desired"], &first[1].1["plan_hash"]), (&desired, &json!(hash)));
    let (_, again) = dir.exchange(&apply, vec![host(), (200, json!({"drift": []}))]);
    assert_eq!(first[1].1["client_request_id"], again[1].1["client_request_id"]);

    for (status, stage, exit) in [
        (400, "review", 2), (403, "review", 3), (409, "review", 3), (422, "review", 3),
        (403, "shared_projects", 4), (409, "revalidate", 4), (422, "projects", 4),
        (503, "activate", 4), (500, "review", 4), (404, "review", 4),
    ] {
        let refusal = json!({"error": {"code": "refused"}, "stage": stage, "blockers": []});
        let (out, _) = dir.exchange(&apply, vec![host(), (status, refusal)]);
        assert_eq!(code(&out), exit, "{status}");
        let shown: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!((&shown["ok"], &shown["stage"]), (&json!(false), &json!(stage)));
    }
    // Discovery failed, so nothing was applied.
    let (out, sent) = dir.exchange(&apply, vec![(503, json!({"error": {"code": "projects_unavailable"}}))]);
    assert_eq!((code(&out), sent.len()), (4, 1));
    let text = &apply[..5];
    let refusal = json!({"error": {"code": "onboarding_blocked"}, "stage": "review",
        "blockers": [{"code": "root_missing", "subject": "orbis"}]});
    let (out, _) = dir.exchange(text, vec![host(), (422, refusal)]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("stage review; root_missing (orbis)"));
}

#[test]
fn onboard_verify_only_asks_for_a_read_only_dry_run() {
    let dir = Dir::new();
    let args = ["verify", "--target", "d2.example.org", "--repo", "github.com/o/r", "--parent", "thr_1",
        "--provider", "codex", "--model", "gpt-6.2-sol", "--dry-run", "--json"];
    let offline = json!({"eligible": false, "launched": false, "stage": "peer", "blockers": ["peer_offline"]});
    let ready = json!({"eligible": true, "launched": false, "blockers": []});
    let (out, sent) = dir.exchange(&args, vec![(200, offline), (200, ready)]);
    assert_eq!((code(&out), sent.len()), (0, 2));
    assert_eq!(sent[1].0, "POST /v1/onboarding/verify HTTP/1.1");
    assert_eq!(sent[1].1, json!({"dry_run": true, "target_node": "d2.example.org", "repo": "github.com/o/r",
        "parent_thread_id": "thr_1", "provider": "codex", "model": "gpt-6.2-sol", "task_kind": "research",
        "permission_mode": "read_only"}));
    let refused = json!({"eligible": false, "launched": false, "stage": "project", "blockers": ["project_not_shared"]});
    let (out, _) = dir.exchange(&args, vec![(200, refused)]);
    assert_eq!(code(&out), 3);
}

#[test]
fn onboard_rejects_bad_input_before_contacting_the_daemon() {
    let dir = Dir::new();
    let file = dir.file(b"{}");
    let hash = "ab".repeat(32);
    for args in [
        vec![],
        vec!["setup"],
        vec!["plan"],
        vec!["plan", "--file"],
        vec!["plan", "--file", &file, "--file", &file],
        vec!["plan", "--file", &file, "--dry-run"],
        vec!["plan", "--file", "missing.json"],
        vec!["apply", "--file", &file],
        vec!["apply", "--file", &file, "--expect", "abc"],
        vec!["discover", "--file", &file],
        vec!["discover", "extra"],
        vec!["discover", "--endpoint", "http://example.org:80"],
        vec!["verify", "--target", "a.b", "--repo", "r", "--parent", "t", "--provider", "codex", "--model", "m"],
    ] {
        assert_eq!(code(&dir.run(&args)), 2, "{args:?}");
    }
    for bytes in [&b"[]"[..], b"{", br#"{"role":"local_only","role":"send_only"}"#] {
        let file = dir.file(bytes);
        assert_eq!(code(&dir.run(&["plan", "--file", &file])), 2);
    }
    // Valid input, no daemon.
    let file = dir.file(b"{}");
    assert_eq!(code(&dir.run(&["apply", "--file", &file, "--expect", &hash])), 4);
}
