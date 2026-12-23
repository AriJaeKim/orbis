//! A single deadline covers managed startup, admission and the non-replayed POST.
//! The process receives no prompt on its command line or before its readiness receipt.
use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, sync_channel};

const FAILED: &str = "bounded_manager_unavailable";
const DEADLINE: &str = "bounded_deadline";
const FRAME_BYTES: u64 = 32 * 1024;

const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };

#[test]
fn managed_python_matches_platform() {
    #[cfg(windows)]
    assert_eq!(PYTHON, "python");
    #[cfg(not(windows))]
    assert_eq!(PYTHON, "python3");
}

pub(super) struct Managed {
    child: Child,
    frames: Receiver<Value>,
    deadline: Instant,
}

impl Managed {
    pub(super) fn open(endpoint: Endpoint, root: &Path, deadline: Instant) -> Checked<Self> {
        let tools = root.join("tools");
        let (kind, script) = match endpoint {
            Endpoint::Local => ("local", "qwen4_local_warm_server.py"),
            Endpoint::T4 => ("t4", "qwen4_colab_warm_server.py"),
        };
        if default_fw_dir().as_deref() != Some(root)
            || storage::verify_dir_no_reparse(&tools).is_err()
            || !storage::regular_exists_no_follow(&tools.join(script)).unwrap_or(false)
        {
            return Err(FAILED);
        }
        let mut cmd = fw_core::child_env::command(PYTHON, fw_core::child_env::Child::ModelRuntime);
        cmd.args([
            "-I",
            "-B",
            "-X",
            "utf8",
            "-c",
            include_str!("managed.py"),
            kind,
        ])
        .current_dir(tools)
        .env("QWEN4_BACKEND", "colibri")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        let child = cmd.spawn().map_err(|_| FAILED)?;
        let (tx, frames) = sync_channel(2);
        let mut active = Self {
            child,
            frames,
            deadline,
        };
        let stdout = active.child.stdout.take().ok_or(FAILED)?;
        std::thread::Builder::new()
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                for _ in 0..2 {
                    let mut bytes = Vec::new();
                    if reader
                        .by_ref()
                        .take(FRAME_BYTES)
                        .read_until(b'\n', &mut bytes)
                        .is_err()
                        || bytes.last() != Some(&b'\n')
                    {
                        break;
                    }
                    let Ok(frame) = serde_json::from_slice(&bytes) else {
                        break;
                    };
                    if tx.send(frame).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| FAILED)?;
        Ok(active)
    }

    pub(super) fn receive(&self) -> Checked<Value> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(DEADLINE)?;
        self.frames.recv_timeout(remaining).map_err(|e| match e {
            std::sync::mpsc::RecvTimeoutError::Timeout => DEADLINE,
            _ => FAILED,
        })
    }

    pub(super) fn complete(&mut self, request: &Value) -> Checked<Value> {
        if Instant::now() >= self.deadline {
            return Err(DEADLINE);
        }
        let mut pipe = self.child.stdin.take().ok_or(FAILED)?;
        let bytes = serde_json::to_vec(request).map_err(|_| INVALID)?;
        if bytes.len() > 2048 {
            return Err(INVALID);
        }
        pipe.write_all(&bytes).map_err(|_| FAILED)?;
        drop(pipe);
        self.receive()
    }
}

impl Drop for Managed {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
