//! Health trial of a freshly installed slot.
//!
//! The child must answer `/v1/health` three times in a row within 10 s and then stay
//! healthy for 60 s. Three wrong answers in a row, a missed deadline or a crash fail the
//! trial, and the supervisor returns to the previous slot.
#![forbid(unsafe_code)]

use super::{Ended, Host, Probe};
use crate::{
    runtime::{EXIT_ALREADY_RUNNING, EXIT_RESTART_REQUESTED},
    service::restart_request::get_health,
    storage::read,
};
use serde_json::Value;
use std::{io, path::Path, time::Duration};

const HEALTHY_PROBES: u32 = 3;
const HEALTHY_WITHIN: Duration = Duration::from_secs(10);
const SOAK: Duration = Duration::from_secs(60);
/// Bad answers in a row that end the trial at once.
const FAILED_PROBES: u32 = 3;
const PROBE_INTERVAL: Duration = Duration::from_millis(500);
/// Endpoint record of the running daemon, written by `api`.
const ENDPOINT_FILE: &str = "local-api.json";
const MAX_ENDPOINT_BYTES: usize = 512;

pub(super) enum Verdict {
    Healthy,
    /// The child ended normally, or shutdown was requested while it was still running.
    Ended(Ended),
    Failed(&'static str),
}

fn interrupted(host: &mut dyn Host) -> io::Result<Option<Verdict>> {
    if host.stop_requested() {
        return Ok(Some(Verdict::Ended(Ended::StopRequested)));
    }
    let Some(code) = host.exited()? else {
        return Ok(None);
    };
    // A signal delivered directly to the daemon also ends its run with success.
    Ok(Some(match code.map(u8::try_from) {
        Some(Ok(0 | EXIT_ALREADY_RUNNING | EXIT_RESTART_REQUESTED)) => {
            Verdict::Ended(Ended::Exited(code))
        }
        _ => Verdict::Failed("exited"),
    }))
}

pub(super) fn run(host: &mut dyn Host, version: &str) -> io::Result<Verdict> {
    let deadline = host.now() + HEALTHY_WITHIN;
    let mut healthy = 0;
    let mut bad = 0;
    let mut soak_end = None;
    loop {
        if let Some(verdict) = interrupted(host)? {
            return Ok(verdict);
        }
        let probe = host.probe(version);
        // HTTP dispatch can stop before workers finish. A probe can block through that
        // transition, including the last probe that would commit or roll back the slot.
        if let Some(verdict) = interrupted(host)? {
            return Ok(verdict);
        }
        let now = host.now();
        if probe == Probe::Healthy {
            healthy += 1;
            bad = 0;
        } else {
            healthy = 0;
            // Before the first good series, silence only means that startup is not finished.
            if probe == Probe::Unhealthy || soak_end.is_some() {
                bad += 1;
            }
        }
        if bad >= FAILED_PROBES {
            return Ok(Verdict::Failed("unhealthy"));
        }
        match soak_end {
            None if healthy >= HEALTHY_PROBES => soak_end = Some(now + SOAK),
            None if now >= deadline => return Ok(Verdict::Failed("not_ready")),
            // End on a good answer, never on one that is still being counted against it.
            Some(end) if now >= end && bad == 0 => return Ok(Verdict::Healthy),
            _ => {}
        }
        host.pause(PROBE_INTERVAL);
    }
}

/// Asks the daemon that published its endpoint in `dir`. The request carries no token.
pub(super) fn probe(dir: &Path, version: &str) -> Probe {
    match port(dir).and_then(get_health) {
        Err(_) => Probe::NotReady,
        Ok((status, body)) => judge(status, &body, version),
    }
}

fn port(dir: &Path) -> io::Result<u16> {
    let record: Value = serde_json::from_slice(&read(&dir.join(ENDPOINT_FILE), MAX_ENDPOINT_BYTES)?)?;
    record["http_port"].as_u64().and_then(|port| u16::try_from(port).ok()).ok_or_else(|| {
        io::Error::new(io::ErrorKind::Unsupported, "the daemon HTTP API is disabled")
    })
}

fn judge(status: u16, body: &Value, version: &str) -> Probe {
    if status == 200 && body["ok"] == true && body["version"].as_str() == Some(version) {
        Probe::Healthy
    } else {
        Probe::Unhealthy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_healthy_answer_of_the_expected_version_counts() {
        let body = json!({"ok":true,"version":"1.2.3"});
        assert_eq!(judge(200, &body, "1.2.3"), Probe::Healthy);
        assert_eq!(judge(200, &body, "1.2.4"), Probe::Unhealthy);
        assert_eq!(judge(503, &body, "1.2.3"), Probe::Unhealthy);
        assert_eq!(judge(200, &json!({"ok":false,"version":"1.2.3"}), "1.2.3"), Probe::Unhealthy);
    }

    #[test]
    fn the_probe_reads_the_published_port_and_asks_a_real_socket() {
        use std::io::{Read, Write};
        let dir = crate::storage::tests::temp_root("fw-trial-probe");
        assert_eq!(probe(&dir, "1.2.3"), Probe::NotReady, "no endpoint record");
        std::fs::write(dir.join(ENDPOINT_FILE), "{}").unwrap();
        assert_eq!(probe(&dir, "1.2.3"), Probe::NotReady, "HTTP API disabled");

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let record = json!({"http_port": listener.local_addr().unwrap().port()});
        std::fs::write(dir.join(ENDPOINT_FILE), record.to_string()).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 512];
            let length = stream.read(&mut request).unwrap();
            let body = r#"{"ok":true,"version":"1.2.3"}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            String::from_utf8_lossy(&request[..length]).into_owned()
        });
        assert_eq!(probe(&dir, "1.2.3"), Probe::Healthy);
        let request = server.join().unwrap();
        assert!(request.starts_with("GET /v1/health HTTP/1.1\r\n"), "{request}");
        assert!(!request.contains("Authorization"), "{request}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
