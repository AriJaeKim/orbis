//! The installed CLI owns T3 authentication. Request only the two orchestration
//! scopes for this send, keep the response in memory and release our own grant.
use super::{Path, SecretValue, id_field, wire};
use crate::t3_chat::{CLI_POLL, client};
use std::{
    io::Read,
    process::Stdio,
    sync::mpsc,
    time::{Duration, Instant},
};

const SESSION_RESPONSE_BYTES: usize = 16 * 1024;
const ISSUE_TIMEOUT: Duration = Duration::from_secs(4);
const REVOKE_TIMEOUT: Duration = Duration::from_secs(2);
const ISSUE: &[&str] = &[
    "auth",
    "session",
    "issue",
    "--subject",
    "mcp-client",
    "--scope",
    "orchestration:read",
    "--scope",
    "orchestration:operate",
    "--ttl",
    "1m",
    "--label",
    "orbis-chat",
    "--json",
];

pub(super) struct LocalClient<'a> {
    dir: &'a Path,
    session_id: String,
    pub(super) token: SecretValue,
}

impl<'a> LocalClient<'a> {
    pub(super) fn open(dir: &'a Path) -> Option<Self> {
        let data = command(dir, ISSUE, ISSUE_TIMEOUT)?;
        let issued = wire::parse(&data)?;
        let id = issued.get("sessionId")?.as_str()?;
        if !id_field(id) {
            return None;
        }
        let raw = issued.get("token")?.as_str()?;
        if !raw.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        let token = SecretValue::new(raw).ok()?;
        Some(Self {
            dir,
            session_id: id.to_owned(),
            token,
        })
    }
}

impl Drop for LocalClient<'_> {
    fn drop(&mut self) {
        // An unsuccessful cleanup expires after the short TTL. It cannot change
        // the send result or trigger a retry of an already accepted message.
        let _ = command(
            self.dir,
            &["auth", "session", "revoke", &self.session_id],
            REVOKE_TIMEOUT,
        );
    }
}

fn command(dir: &Path, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut child = client(dir)
        .ok()?
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if stdout
            .take((SESSION_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .is_ok()
            && bytes.len() <= SESSION_RESPONSE_BYTES
        {
            let _ = tx.send(bytes);
        }
    });
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .ok();
            }
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(CLI_POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}
