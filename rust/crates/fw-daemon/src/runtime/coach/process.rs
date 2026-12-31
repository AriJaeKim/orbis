//! Isolated interpreter bridge. Only return the outcome and a bounded diagnostic,
//! never the intake document (which may contain channel text or wake tokens).
#![forbid(unsafe_code)]

use super::{Config, Runner};
use crate::storage::{regular_exists_no_follow, verify_parent_no_reparse};
use fw_core::secrets::redact_string;
use fw_meters::ChildGuard;
use serde_json::Value;
use std::{
    io::{self, Read},
    process::Stdio,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const POLL_INTERVAL: Duration = Duration::from_millis(25);
const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
const MAX_PIPE_BYTES: u64 = 16 * 1024;
const MAX_ERROR_CHARS: usize = 512;

// Load by exact filename without inheriting the calling directory on sys.path.
// Preserve the installed policy's retry/off/skipped distinctions and error precedence.
const BRIDGE: &str = r#"
import contextlib, importlib.util, json, pathlib, sys
script, skill = map(pathlib.Path, sys.argv[1:])
sys.path.insert(0, str(script.parent))

MAX_PHASE_DEPTH = 32
MAX_DETAIL_CHARS = 1024

def failure(doc, path='tick', depth=0):
    if depth > MAX_PHASE_DEPTH:
        return 'tick result too deep'
    if isinstance(doc, dict):
        if 'error' in doc or doc.get('ok') is False:
            detail = doc.get('error')
            return path + ': ' + (detail if isinstance(detail, str) else 'phase failed')
        if path.endswith('.dispatch') and doc.get('uncertain'):
            return path + ': delivery uncertain'
        for key, value in doc.items():
            found = failure(value, path + '.' + key, depth + 1)
            if found:
                return found
    elif isinstance(doc, (list, tuple)):
        for value in doc:
            found = failure(value, path, depth + 1)
            if found:
                return found

with contextlib.redirect_stdout(sys.stderr):
    spec = importlib.util.spec_from_file_location('coach_intake', script)
    intake = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = intake
    spec.loader.exec_module(intake)
    try:
        doc = intake.tick(skill)
    except Exception as exc:
        outcome = intake.tick_outcome(error=exc) if hasattr(intake, 'tick_outcome') else 'error'
        detail = type(exc).__name__ + ': ' + str(exc)
    else:
        detail = failure(doc)
        if detail:
            outcome = 'error'
        elif hasattr(intake, 'tick_outcome'):
            outcome = intake.tick_outcome(doc)
        else:
            outcome = 'success' if isinstance(doc, dict) and doc.get('ran') is True else 'error'
        if isinstance(doc, dict):
            detail = detail or doc.get('skipped') or doc.get('reason')
        if outcome == 'success' and (not isinstance(doc, dict) or doc.get('ran') is not True):
            outcome = 'error'
print(json.dumps({'outcome': outcome, 'detail': str(detail)[:MAX_DETAIL_CHARS] if detail else None}))
"#;

fn capture(mut pipe: impl Read + Send + 'static) -> io::Result<mpsc::Receiver<Vec<u8>>> {
    let (send, receive) = mpsc::sync_channel(1);
    thread::Builder::new().spawn(move || -> io::Result<()> {
        let mut bytes = Vec::new();
        pipe.by_ref()
            .take(MAX_PIPE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        io::copy(&mut pipe, &mut io::sink())?;
        let _ = send.send(bytes);
        Ok(())
    })?;
    Ok(receive)
}

/// Shutdown cancels the attempt without producing a tick or diagnostic.
pub(super) fn invoke(runner: &Runner, cfg: &Config) -> Result<Option<Value>, String> {
    if verify_parent_no_reparse(&cfg.script).is_err()
        || !regular_exists_no_follow(&cfg.script).unwrap_or(false)
    {
        return Err("coach_intake script missing or unsafe".into());
    }
    let mut command = fw_core::child_env::command(&cfg.python, fw_core::child_env::Child::Operator);
    command
        .args(["-I", "-B", "-X", "utf8", "-c", BRIDGE])
        .arg(&cfg.script)
        .arg(&runner.skill)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // ChildGuard uses CREATE_NO_WINDOW and assigns a Windows Job before resume.
    let start = Instant::now();
    let mut child = ChildGuard::spawn_in_tree(&mut command)
        .map_err(|e| format!("coach Python start failed: {}", e.kind()))?;
    let stdout = capture(child.child_mut().stdout.take().unwrap()).map_err(|_| "capture stdout")?;
    let stderr = capture(child.child_mut().stderr.take().unwrap()).map_err(|_| "capture stderr")?;
    let status = loop {
        if runner.stopping() {
            return Ok(None);
        }
        if start.elapsed() >= runner.timeout {
            return Err("coach intake timed out".into());
        }
        if let Some(status) = child.try_wait_exited().map_err(|_| "coach wait failed")? {
            break status;
        }
        thread::sleep(POLL_INTERVAL);
    };
    // Close descendants holding either pipe before waiting for EOF.
    drop(child);
    let remaining = || {
        runner
            .timeout
            .saturating_sub(start.elapsed())
            .max(PIPE_DRAIN_GRACE)
    };
    let stdout = stdout
        .recv_timeout(remaining())
        .map_err(|_| "coach stdout failed")?;
    let stderr = stderr
        .recv_timeout(remaining())
        .map_err(|_| "coach stderr failed")?;
    if !status.success() {
        let message = String::from_utf8_lossy(&stderr);
        let last = message.lines().last().unwrap_or_default();
        return Err(format!("coach intake {status}: {}", diagnostic(last)));
    }
    if stdout.len() as u64 > MAX_PIPE_BYTES {
        return Err("coach result too large".into());
    }
    let result: Value = serde_json::from_slice(&stdout).map_err(|_| "invalid coach result")?;
    if !matches!(
        result["outcome"].as_str(),
        Some("success" | "error" | "off" | "skipped" | "retry")
    ) {
        return Err("invalid coach outcome".into());
    }
    Ok(Some(result))
}

pub(crate) fn diagnostic(text: &str) -> String {
    redact_string(text)
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_ERROR_CHARS)
        .collect()
}
