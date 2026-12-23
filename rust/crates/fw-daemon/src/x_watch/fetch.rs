//! Outbound fetches for sanctioned account-watch sources.
//!
//! Every URL must be http(s) on a default port with a public DNS name or address.
//! The resolved address is checked again and pinned with `--resolve`, so DNS
//! rebinding cannot redirect the request to a private host. Redirects, proxies
//! and cookies are disabled. A bearer token travels on curl's stdin, never argv.

use std::{
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use url::{Host, Url};

pub(crate) const MAX_URL_BYTES: usize = 2048;
pub(crate) const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const FETCH_TIMEOUT_SECS: u64 = 20;
const KILL_GRACE_SECS: u64 = 5;
const STATUS_TRAILER_BYTES: usize = 16;
const STDERR_LIMIT_BYTES: usize = 4096;
const POLL_INTERVAL: Duration = Duration::from_millis(50);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Hosts that name the local machine or a private network by convention.
const PRIVATE_SUFFIXES: &[&str] = &[".localhost", ".local", ".internal", ".lan", ".home.arpa", ".intranet"];

pub(crate) trait Fetch: Send + Sync {
    /// Return the 200 body or a short error code safe to show and persist.
    fn get(&self, url: &Url, accept: &str, bearer: Option<&str>) -> Result<Vec<u8>, String>;
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b)) // shared address space (CGNAT, Tailscale)
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || a >= 240)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let s = ip.segments();
    let embedded = |hi: u16, lo: u16| Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo));
    match s[0] {
        0x2002 => return is_public_v4(embedded(s[1], s[2])), // 6to4
        0x0064 if s[1] == 0xff9b => return is_public_v4(embedded(s[6], s[7])), // NAT64
        _ => {}
    }
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // unique local
        || (s[0] & 0xffc0) == 0xfe80 // link local
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || s[0] == 0)
}

pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

/// Validate a configured source URL. Error codes are stable API values.
pub(crate) fn validate_url(raw: &str) -> Result<Url, &'static str> {
    if raw.len() > MAX_URL_BYTES || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("invalid_url");
    }
    let url = Url::parse(raw).map_err(|_| "invalid_url")?;
    if !matches!(url.scheme(), "https" | "http") {
        return Err("unsupported_url_scheme");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("url_credentials_forbidden");
    }
    if url.port().is_some() {
        return Err("url_port_forbidden");
    }
    match url.host() {
        Some(Host::Domain(domain)) => {
            let domain = domain.trim_end_matches('.').to_ascii_lowercase();
            if domain == "localhost"
                || !domain.contains('.')
                || PRIVATE_SUFFIXES.iter().any(|suffix| domain.ends_with(suffix))
            {
                return Err("private_url_forbidden");
            }
        }
        Some(Host::Ipv4(ip)) if is_public_v4(ip) => {}
        Some(Host::Ipv6(ip)) if is_public_v6(ip) => {}
        Some(_) => return Err("private_url_forbidden"),
        None => return Err("invalid_url"),
    }
    Ok(url)
}

/// Resolve and require every address to be public, then pin the first.
fn resolve_public(url: &Url) -> Result<IpAddr, String> {
    let host = url.host_str().ok_or("invalid_url")?;
    let port = url.port_or_known_default().ok_or("invalid_url")?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<IpAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|_| "dns_failed")?
        .map(|addr| addr.ip())
        .collect();
    if addrs.is_empty() {
        return Err("dns_failed".into());
    }
    if !addrs.iter().all(|ip| is_public_ip(*ip)) {
        return Err("private_address_refused".into());
    }
    Ok(addrs[0])
}

fn drain<R: Read + Send + 'static>(mut pipe: R, limit: usize) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut pipe).take(limit as u64 + 1).read_to_end(&mut buf);
        buf
    })
}

fn split_status(raw: &[u8]) -> Result<(u16, &[u8]), String> {
    let trimmed = raw.strip_suffix(b"\n").unwrap_or(raw);
    let split = trimmed
        .iter()
        .rposition(|&b| b == b'\n')
        .ok_or("transport_failed")?;
    let status = std::str::from_utf8(&trimmed[split + 1..])
        .ok()
        .and_then(|code| code.trim().parse::<u16>().ok())
        .ok_or("transport_failed")?;
    Ok((status, &trimmed[..split]))
}

pub(crate) struct CurlFetch;

impl CurlFetch {
    fn command(url: &Url, ip: IpAddr, accept: &str, bearer: bool) -> Command {
        let host = url.host_str().unwrap_or_default();
        let port = url.port_or_known_default().unwrap_or(443);
        let pinned = match ip {
            IpAddr::V4(v4) => format!("{host}:{port}:{v4}"),
            IpAddr::V6(v6) => format!("{host}:{port}:[{v6}]"),
        };
        let mut cmd = fw_core::child_env::command(fw_core::windows_host::curl_program(), fw_core::child_env::Child::Tool);
        cmd.args([
            "-q",
            "--silent",
            "--show-error",
            "--proto",
            "=https,http",
            "--max-redirs",
            "0",
            "--noproxy",
            "*",
            "--max-time",
            &FETCH_TIMEOUT_SECS.to_string(),
            "--max-filesize",
            &MAX_RESPONSE_BYTES.to_string(),
            "--resolve",
            &pinned,
            "-H",
            &format!("Accept: {accept}"),
            "-H",
            &format!("User-Agent: orbis-account-watch/{}", env!("CARGO_PKG_VERSION")),
        ]);
        if bearer {
            cmd.args(["-H", "@-"]);
        }
        cmd.args(["--write-out", "\n%{http_code}", "--", url.as_str()])
            .stdin(if bearer { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }
}

impl Fetch for CurlFetch {
    fn get(&self, url: &Url, accept: &str, bearer: Option<&str>) -> Result<Vec<u8>, String> {
        if bearer.is_some_and(|token| token.chars().any(char::is_control)) {
            return Err("invalid_bearer_token".into());
        }
        validate_url(url.as_str())?;
        let ip = resolve_public(url)?;
        let mut child = Self::command(url, ip, accept, bearer.is_some())
            .spawn()
            .map_err(|_| "curl_unavailable")?;
        if let (Some(token), Some(mut stdin)) = (bearer, child.stdin.take()) {
            let header = format!("Authorization: Bearer {token}\n");
            if stdin.write_all(header.as_bytes()).is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return Err("transport_failed".into());
            }
        }
        let stdout = child.stdout.take().map(|p| drain(p, MAX_RESPONSE_BYTES + STATUS_TRAILER_BYTES));
        let stderr = child.stderr.take().map(|p| drain(p, STDERR_LIMIT_BYTES));
        let deadline = Instant::now() + Duration::from_secs(FETCH_TIMEOUT_SECS + KILL_GRACE_SECS);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let body = stdout.and_then(|h| h.join().ok()).unwrap_or_default();
        drop(stderr.and_then(|h| h.join().ok()));
        let Some(status) = status else {
            return Err("timeout".into());
        };
        if !status.success() {
            // curl exit 63: --max-filesize exceeded. 28: operation timed out.
            return Err(match status.code() {
                Some(63) => "response_too_large",
                Some(28) => "timeout",
                _ => "transport_failed",
            }
            .into());
        }
        if body.len() > MAX_RESPONSE_BYTES + STATUS_TRAILER_BYTES {
            return Err("response_too_large".into());
        }
        let (code, payload) = split_status(&body)?;
        if payload.len() > MAX_RESPONSE_BYTES {
            return Err("response_too_large".into());
        }
        match code {
            200 => Ok(payload.to_vec()),
            300..=399 => Err("redirect_refused".into()),
            _ => Err(format!("http_{code}")),
        }
    }
}

#[cfg(test)]
pub(super) fn split_status_for_test(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    split_status(raw).map(|(code, body)| (code, body.to_vec()))
}
