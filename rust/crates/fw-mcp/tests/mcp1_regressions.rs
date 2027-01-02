//! Regression tests for v0.11.0-MCP1 (`MCP-01`, `MCP-02`, `MCP-03`).

use crate::tool_payload;
use fw_mcp::protocol::{McpServer, ServerConfig, ERR_INVALID_PARAMS};
use fw_mcp::tool_profile::ToolProfile;
use fw_mcp::tools::{call_tool, ToolOutput};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Barrier};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TOKEN: &str = "synthetic_mcp1_bearer_token_0123456789";
static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

struct SkillDir(PathBuf);

impl SkillDir {
    fn new(label: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = fs::canonicalize(std::env::temp_dir()).unwrap();
        let path = root.join(format!("fw_mcp1_{label}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("daemon")).unwrap();
        Self(path)
    }

    fn publish(&self, listener: &TcpListener) {
        let config = json!({"http_port": listener.local_addr().unwrap().port(), "token": TOKEN});
        fs::write(self.0.join("daemon/local-api.json"), config.to_string()).unwrap();
    }

    fn call(&self, name: &str, args: Value) -> ToolOutput {
        call_tool(name, args.as_object().unwrap(), &self.0, None, 0.0).unwrap()
    }
}

impl Drop for SkillDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read_http_head(stream: &mut std::net::TcpStream) -> String {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        assert!(reader.read_line(&mut header).unwrap() > 0);
        if header == "\r\n" {
            break;
        }
        if let Some((k, v)) = header.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    if content_length > 0 {
        let mut body = vec![0u8; content_length];
        reader.read_exact(&mut body).unwrap();
    }
    line.trim_end().to_owned()
}

fn write_http_json(stream: &mut std::net::TcpStream, status: u16, body: &Value) {
    let encoded = body.to_string();
    write!(
        stream,
        "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{encoded}",
        encoded.len()
    )
    .unwrap();
    stream.flush().unwrap();
}

fn spawn_sequence(label: &str, replies: Vec<(u16, Value)>) -> (SkillDir, JoinHandle<Vec<String>>) {
    let skill = SkillDir::new(label);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    skill.publish(&listener);
    let worker = thread::spawn(move || {
        let mut seen = Vec::new();
        for (status, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            seen.push(read_http_head(&mut stream));
            write_http_json(&mut stream, status, &body);
        }
        seen
    });
    (skill, worker)
}

#[test]
fn daemon_client_preserves_structured_error_codes_and_scrubs_unstructured_errors() {
    let (skill, worker) = spawn_sequence(
        "errors",
        vec![
            (409, json!({"error": {"code": "estop_active"}})),
            (410, json!({"error": "cursor_expired"})),
            (409, json!({"error": {"code": "dirty_worktree"}})),
            (409, json!({"error": {"code": "thread_prompt_already_running"}})),
            (503, json!({"error": {"code": "estop_active"}})),
            (503, json!({"error": {"message": TOKEN}})),
            // Endpoint::exchange reloads local-api.json and retries HTTP 401 once.
            (401, json!({"error": {"code": "unauthorized"}})),
            (401, json!({"error": {"code": "unauthorized"}})),
            (409, json!({"error": format!("prose leaking {TOKEN}")})),
            (400, json!({})),
        ],
    );

    let estop = skill.call("worktree_create", json!({"id": "wt-1", "branch": "feat/a"}));
    assert!(estop.is_error);
    assert_eq!(estop.payload["reason"], "estop_active");
    assert_eq!(estop.payload["http_status"], 409);

    let cursor = skill.call("thread_read", json!({"id": "t-1", "cursor": "abcd"}));
    assert!(cursor.is_error);
    assert_eq!(cursor.payload["reason"], "cursor_expired");
    assert_eq!(cursor.payload["http_status"], 410);

    let dirty = skill.call("worktree_remove", json!({"id": "wt-1"}));
    assert!(dirty.is_error);
    assert_eq!(dirty.payload["reason"], "dirty_worktree");
    assert_eq!(dirty.payload["http_status"], 409);

    let busy = skill.call("thread_send", json!({"id": "t-1", "prompt": "hi"}));
    assert!(busy.is_error);
    assert_eq!(busy.payload["reason"], "thread_prompt_already_running");
    assert_eq!(busy.payload["http_status"], 409);
    assert_eq!(busy.payload["thread_id"], "t-1");
    assert_eq!(busy.payload["stage"], "dispatch");

    let estop_503 = skill.call("thread_list", json!({}));
    assert!(estop_503.is_error);
    assert_eq!(estop_503.payload["reason"], "estop_active");
    assert_eq!(estop_503.payload["http_status"], 503);

    let unavail = skill.call("thread_list", json!({}));
    assert!(unavail.is_error);
    assert_eq!(unavail.payload["reason"], "daemon_endpoint_unavailable");
    assert_eq!(unavail.payload["http_status"], 503);
    assert!(!unavail.payload.to_string().contains(TOKEN));

    let unauth = skill.call("worktree_list", json!({}));
    assert!(unauth.is_error);
    assert_eq!(unauth.payload["reason"], "daemon_auth_rejected");

    let prose = skill.call("worktree_remove", json!({"id": "wt-1"}));
    assert!(prose.is_error);
    assert_eq!(prose.payload["reason"], "daemon_http_error");
    assert_eq!(prose.payload["http_status"], 409);
    assert!(!prose.payload.to_string().contains(TOKEN));

    let bare = skill.call("worktree_list", json!({}));
    assert!(bare.is_error);
    assert_eq!(bare.payload["reason"], "daemon_http_error");
    assert_eq!(bare.payload["http_status"], 400);

    let seen = worker.join().unwrap();
    assert_eq!(seen.len(), 10);
}

#[test]
fn read_only_sub_actions_succeed_under_read_only_mode_while_mutations_stay_denied() {
    let (skill, worker) = spawn_sequence(
        "sub_actions",
        vec![
            (200, json!({"notepad": {"schedule_id": "sch-1", "entries": []}})),
            (200, json!({"servers": []})),
            (200, json!({"ok": true, "theme_preset": "obsidian"})),
        ],
    );
    fs::write(
        skill.0.join("config.json"),
        json!({"mcp_manager": {"mcp_tool": true}}).to_string(),
    )
    .unwrap();

    // Production daemon-injected configuration for read-only workers:
    // DeferredProxy + Research profile + read_only permission mode.
    let mut cfg = ServerConfig::new(skill.0.clone());
    cfg.tool_profile = ToolProfile::Research;
    cfg.permission_mode = Some("read_only".to_owned());
    let mut server = McpServer::new(cfg);

    for (id, name, args) in [
        (1, "schedule_notepad", json!({"id": "sch-1", "action": "get"})),
        (2, "mcp_server_update", json!({"action": "list"})),
        (3, "theme_set", json!({"action": "get"})),
    ] {
        let resp = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {"name": "tool_call", "arguments": {"name": name, "arguments": args}}
            }))
            .unwrap();
        assert!(resp.get("error").is_none(), "{name}: {resp}");
        assert_eq!(resp["result"]["isError"], false, "{name}: {resp}");
        let _ = tool_payload(&resp["result"]);
    }

    for (id, name, args) in [
        (10, "schedule_notepad", json!({"id": "sch-1", "action": "set", "key": "k", "value": "v"})),
        (11, "schedule_notepad", json!({"id": "sch-1", "action": "delete", "key": "k"})),
        (12, "mcp_server_update", json!({"action": "remove", "name": "fw"})),
        (13, "theme_set", json!({"action": "set", "theme_preset": "obsidian"})),
        (14, "theme_set", json!({"action": "reset"})),
        (15, "theme_set", json!({})),
    ] {
        let resp = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {"name": "tool_call", "arguments": {"name": name, "arguments": args}}
            }))
            .unwrap();
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "{name} {args}: {resp}");
        assert_eq!(resp["error"]["message"], "unknown tool", "{name} {args}: {resp}");
    }

    let seen = worker.join().unwrap();
    assert_eq!(
        seen,
        vec![
            "GET /v1/schedules/sch-1/notepad HTTP/1.1",
            "GET /v1/mcp HTTP/1.1",
            "GET /v1/ui/theme HTTP/1.1",
        ]
    );
}

#[test]
fn orchestrator_capabilities_probes_run_concurrently() {
    let skill = SkillDir::new("parallel_probes");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    skill.publish(&listener);
    let barrier = Arc::new(Barrier::new(3));
    let worker = thread::spawn(move || {
        let mut handles = Vec::new();
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                let req = read_http_head(&mut stream);
                // All 3 probes must arrive before any reply is sent.
                barrier.wait();
                let body = match req.as_str() {
                    "GET /v1/providers HTTP/1.1" => json!({
                        "providers": {"providers": {"demo": {"models": ["m1"], "enabled": true}}}
                    }),
                    "GET /v1/providers/auth HTTP/1.1" => json!({
                        "ok": true, "providers": {"demo": {"authenticated": true}}
                    }),
                    "GET /v1/health HTTP/1.1" => json!({"ok": true, "version": "1.0.0"}),
                    other => panic!("unexpected probe {other}"),
                };
                write_http_json(&mut stream, 200, &body);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });

    let started = Instant::now();
    let out = skill.call("orchestrator_capabilities", json!({}));
    let elapsed = started.elapsed();
    worker.join().unwrap();
    assert!(!out.is_error, "{}", out.payload);
    assert_eq!(out.payload["providers"]["demo"]["models"], json!(["m1"]));
    assert_eq!(out.payload["daemon"]["version"], "1.0.0");
    assert!(elapsed < Duration::from_secs(5), "probes took {elapsed:?}");
}

struct ChannelReader {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: VecDeque<u8>,
}

impl Read for ChannelReader {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if self.buf.is_empty() {
            match self.rx.recv() {
                Ok(chunk) => self.buf.extend(chunk),
                Err(_) => return Ok(0),
            }
        }
        let n = dst.len().min(self.buf.len());
        for slot in &mut dst[..n] {
            *slot = self.buf.pop_front().unwrap();
        }
        Ok(n)
    }
}

struct LineWriter {
    tx: mpsc::Sender<Vec<u8>>,
    pending: Vec<u8>,
}

impl Write for LineWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            let _ = self.tx.send(line);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            let chunk = std::mem::take(&mut self.pending);
            let _ = self.tx.send(chunk);
        }
        Ok(())
    }
}

#[test]
fn serve_answers_ping_and_records_cancellation_during_blocked_tool_call_with_pure_stdout() {
    let skill = SkillDir::new("nonblocking_ping");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    skill.publish(&listener);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let daemon = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let req = read_http_head(&mut stream);
        assert_eq!(req, "GET /v1/worktrees HTTP/1.1");
        entered_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
        write_http_json(&mut stream, 200, &json!({"schema_version": 1, "worktrees": []}));
    });

    let (in_tx, in_rx) = mpsc::channel();
    let (out_tx, out_rx) = mpsc::channel();
    let skill_dir = skill.0.clone();
    let server_thread = thread::spawn(move || {
        let mut server = McpServer::new(ServerConfig::eager(skill_dir));
        let reader = BufReader::new(ChannelReader {
            rx: in_rx,
            buf: VecDeque::new(),
        });
        let writer = LineWriter {
            tx: out_tx,
            pending: Vec::new(),
        };
        server.serve(reader, writer).unwrap();
        server.cancelled_notices().clone()
    });

    // 1. Send slow tool call and confirm daemon is actively holding it open.
    in_tx
        .send(
            br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"worktree_list","arguments":{}}}
"#
            .to_vec(),
        )
        .unwrap();
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("daemon received worktree_list");

    // 2. While tool call #1 is blocked, send cancellation + ping and assert immediate reply.
    in_tx
        .send(
            br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1,"reason":"abort"}}
{"jsonrpc":"2.0","id":2,"method":"ping"}
"#
            .to_vec(),
        )
        .unwrap();
    let first_raw = out_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("ping must not starve behind blocked tool call");
    assert!(first_raw.ends_with(b"\n"));
    let first: Value = serde_json::from_slice(&first_raw).expect("pure JSON-RPC frame");
    assert_eq!(first, json!({"jsonrpc": "2.0", "id": 2, "result": {}}));

    // 3. Release daemon and close stdin; verify tool call #1 drains cleanly with pure stdout.
    release_tx.send(()).unwrap();
    drop(in_tx);
    let second_raw = out_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("blocked tool call drains after release");
    assert!(second_raw.ends_with(b"\n"));
    let second: Value = serde_json::from_slice(&second_raw).expect("pure JSON-RPC frame");
    assert_eq!(second["id"], 1);
    assert_eq!(second["result"]["isError"], false);
    assert_eq!(tool_payload(&second["result"])["worktrees"], json!([]));
    assert!(out_rx.recv_timeout(Duration::from_millis(200)).is_err());

    let cancelled = server_thread.join().unwrap();
    daemon.join().unwrap();
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0].request_id, "1");
    assert_eq!(cancelled[0].reason.as_deref(), Some("abort"));
}
