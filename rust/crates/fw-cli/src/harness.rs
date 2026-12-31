use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::{
    default_skill_dir, has_json_flag, invalid_args, json_strict, ok_out, path_safety, redact,
    take_value, CliOutput, BINARY_NAME, CLI_SCHEMA_VERSION, EXIT_RUNTIME, EXIT_REFUSED, EXIT_TRANSPORT,
};

const HELP: &str = "Usage:\n  fleet-watch harness status [--json] [--skill-dir DIR] [--endpoint URL]\n  fleet-watch harness prompt (--prompt TEXT | --prompt-stdin) [--model MODEL] [--json] [--skill-dir DIR] [--endpoint URL]\n\n--prompt-stdin reads the prompt as UTF-8 from stdin (keeps it out of argv); exactly one of --prompt or --prompt-stdin is required.\nUse the daemon HTTP listener and bearer from daemon/local-api.json.\n--endpoint accepts an HTTP loopback origin on the port published by that daemon.";
const MAX_REQUEST: usize = 256 * 1024;
const MAX_HEADERS: usize = 32 * 1024;
const MAX_RESPONSE: usize = 2 * 1024 * 1024;

pub(crate) fn run(args: &[String]) -> CliOutput {
    let json_hint = has_json_flag(args);
    let prompt_mode = match args.first().map(String::as_str) {
        Some("-h" | "--help") => return ok_out(HELP.into()),
        Some("status") => false,
        Some("prompt") => true,
        _ => return invalid_args("harness requires status or prompt", json_hint),
    };
    let mut as_json = false;
    let mut prompt = None;
    let mut prompt_stdin = false;
    let mut model = None;
    let mut endpoint = None;
    let mut skill_dir = None;
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let slot = match flag {
            "--json" => {
                as_json = true;
                i += 1;
                continue;
            }
            "--prompt-stdin" if prompt_mode => {
                if prompt_stdin {
                    return invalid_args("duplicate --prompt-stdin", json_hint);
                }
                prompt_stdin = true;
                i += 1;
                continue;
            }
            "-h" | "--help" => return ok_out(HELP.into()),
            "--prompt" if prompt_mode => &mut prompt,
            "--model" if prompt_mode => &mut model,
            "--endpoint" => &mut endpoint,
            "--skill-dir" => &mut skill_dir,
            _ => return invalid_args("unknown harness option", json_hint),
        };
        if slot.is_some() {
            return invalid_args(&format!("duplicate {flag}"), json_hint);
        }
        match take_value(args, &mut i, flag) {
            Ok(value)
                if !value.trim().is_empty() && (flag == "--prompt" || !value.starts_with("--")) =>
            {
                *slot = Some(value)
            }
            _ => return invalid_args(&format!("missing or empty value for {flag}"), json_hint),
        }
        i += 1;
    }
    let (method, route, body, timeout) = if prompt_mode {
        let prompt = match (prompt, prompt_stdin) {
            (Some(_), true) => {
                return invalid_args(
                    "--prompt and --prompt-stdin are mutually exclusive",
                    as_json,
                )
            }
            (Some(prompt), false) => prompt.to_owned(),
            (None, true) => match unbuffered_stdin().and_then(read_prompt) {
                Ok(prompt) => prompt,
                Err(message) => return invalid_args(message, as_json),
            },
            (None, false) => {
                return invalid_args(
                    "harness prompt requires --prompt or --prompt-stdin",
                    as_json,
                )
            }
        };
        let mut payload = json!({"prompt": prompt});
        if let Some(model) = model {
            payload["model"] = json!(model);
        }
        let body = payload.to_string();
        if body.len() > MAX_REQUEST {
            return invalid_args("harness prompt request exceeds 256 KiB", as_json);
        }
        ("POST", "/v1/harness/prompt", body, Duration::from_secs(120))
    } else {
        ("GET", "/v1/status", String::new(), Duration::from_secs(5))
    };

    let port_override = match endpoint.map(parse_endpoint).transpose() {
        Ok(port) => port,
        Err(()) => return invalid_args("--endpoint must be an HTTP loopback origin", as_json),
    };
    let dir = skill_dir
        .map(PathBuf::from)
        .unwrap_or_else(default_skill_dir);
    let result = credentials(&dir, port_override).and_then(|(port, token)| {
        let response = request(port, &token, method, route, &body, timeout)?;
        if prompt_mode {
            prompt_result(&response, &token)
        } else {
            status_result(&response)
        }
    });
    match result {
        Ok((value, text)) => ok_out(if as_json { render(&value) } else { text }),
        Err(err) => err.output(as_json),
    }
}

/// Stdin as a bare file handle. `Stdin::lock()` wraps a `BufReader` that reads ahead in 8 KiB+
/// blocks, so a redirected file's offset could pass the cap; a duplicated handle (sharing the same
/// open file description, hence offset) has no buffer, so every `read` asks the OS for at most the
/// bytes `read_prompt` still allows.
fn unbuffered_stdin() -> Result<std::fs::File, &'static str> {
    #[cfg(unix)]
    let owned = std::os::fd::AsFd::as_fd(&std::io::stdin()).try_clone_to_owned();
    #[cfg(windows)]
    let owned = std::os::windows::io::AsHandle::as_handle(&std::io::stdin()).try_clone_to_owned();
    owned
        .map(std::fs::File::from)
        .map_err(|_| "cannot read the prompt from stdin")
}

/// Read the prompt from `input`, buffering at most `MAX_REQUEST + 1` bytes. The serialized
/// request is never smaller than the raw prompt, so oversized input is rejected before it is
/// buffered in full; the exact serialized-size check still runs afterwards, as for `--prompt`.
/// `input` must be unbuffered (see `unbuffered_stdin`) for the cap to bound the source's read-ahead.
fn read_prompt(input: impl Read) -> Result<String, &'static str> {
    let mut bytes = Vec::new();
    input
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read the prompt from stdin")?;
    if bytes.len() > MAX_REQUEST {
        return Err("harness prompt request exceeds 256 KiB");
    }
    let prompt = String::from_utf8(bytes).map_err(|_| "stdin prompt is not valid UTF-8")?;
    if prompt.trim().is_empty() {
        return Err("stdin prompt is empty");
    }
    Ok(prompt)
}

pub(crate) fn parse_endpoint(input: &str) -> Result<u16, ()> {
    // Match the daemon's IPv4 loopback bind. Resolve localhost ourselves; no DNS or proxy.
    let authority = input.strip_prefix("http://").ok_or(())?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let (host, port) = authority.split_once(':').unwrap_or((authority, "80"));
    if !matches!(host, "127.0.0.1" | "localhost") || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    port.parse::<u16>().ok().filter(|&port| port != 0).ok_or(())
}

fn valid_token(token: &str) -> bool {
    let core = token.trim_end_matches('=');
    (32..=256).contains(&token.len())
        && !core.is_empty()
        && core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

pub(crate) fn credentials(dir: &Path, port_override: Option<u16>) -> Result<(u16, String), Failure> {
    let record = path_safety::read_bytes_safe(&dir.join("daemon/local-api.json"), None, 512)
        .ok()
        .and_then(|bytes| json_strict::parse_strict(&bytes).ok())
        .ok_or(Failure::Config(
            "cannot read the private daemon/local-api.json; start the daemon with HTTP enabled",
        ))?;
    let port = record["http_port"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .filter(|&port| port != 0)
        .ok_or(Failure::Config(
            "daemon HTTP is unconfigured; enable daemon_http and restart the daemon",
        ))?;
    if port_override.is_some_and(|override_port| override_port != port) {
        return Err(Failure::Credential(
            "--endpoint must use the port published in daemon/local-api.json",
        ));
    }
    let token = record["token"]
        .as_str()
        .filter(|token| valid_token(token))
        .ok_or(Failure::Credential(
            "invalid bearer credential in daemon/local-api.json; restart the daemon",
        ))?;
    Ok((port, token.to_owned()))
}

pub(crate) enum Failure {
    Config(&'static str),
    Unreachable,
    Transport,
    Response,
    Unconfigured,
    Http(u16),
    Rejected(i32),
    Credential(&'static str),
}

impl Failure {
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Self::Config(_) | Self::Unreachable | Self::Transport | Self::Unconfigured => EXIT_TRANSPORT,
            Self::Credential(_) => EXIT_REFUSED,
            Self::Http(status) => crate::output::http_exit(*status),
            Self::Rejected(code) => *code,
            Self::Response => EXIT_RUNTIME,
        }
    }

    pub(crate) fn output(self, as_json: bool) -> CliOutput {
        let exit_code = self.exit_code();
        let (code, message, status) = match self {
            Self::Config(message) | Self::Credential(message) => ("daemon_unconfigured", message.into(), None),
            Self::Unreachable => (
                "daemon_unreachable",
                "cannot connect to the daemon HTTP listener".into(),
                None,
            ),
            Self::Transport => (
                "daemon_io_error",
                "daemon HTTP request failed or timed out".into(),
                None,
            ),
            Self::Response => (
                "invalid_daemon_response",
                "daemon returned an invalid v1 harness response".into(),
                None,
            ),
            Self::Unconfigured => (
                "harness_unconfigured",
                "the daemon does not report a configured harness".into(),
                None,
            ),
            Self::Http(status) => {
                let message = match status {
                    401 | 403 => {
                        format!("daemon rejected the local bearer credential (HTTP {status})")
                    }
                    404 | 405 | 501 | 503 => {
                        format!("daemon harness is unavailable (HTTP {status})")
                    }
                    _ => format!("daemon harness request failed (HTTP {status})"),
                };
                ("daemon_http_error", message, Some(status))
            }
            Self::Rejected(_) => (
                "harness_failed",
                "daemon reported a harness failure".into(),
                None,
            ),
        };
        let mut info = json!({"code": code, "message": message});
        if let Some(status) = status {
            info["http_status"] = json!(status);
        }
        let (stdout, stderr) = if as_json {
            (
                format!(
                    "{}\n",
                    render(
                        &json!({"schema_version": CLI_SCHEMA_VERSION, "ok": false, "error": info})
                    )
                ),
                String::new(),
            )
        } else {
            (String::new(), format!("{BINARY_NAME}: {message}\n"))
        };
        CliOutput {
            exit_code,
            stdout,
            stderr,
        }
    }
}

pub(crate) fn render(value: &Value) -> String {
    json_strict::to_pretty_sorted_ascii_json(value).expect("serialize harness JSON")
}

pub(crate) fn request(
    port: u16,
    token: &str,
    method: &str,
    route: &str,
    body: &str,
    timeout: Duration,
) -> Result<Value, Failure> {
    match exchange(port, token, method, route, body, timeout, false)?.1 {
        value if value["schema_version"].as_u64() == Some(1) => Ok(value),
        _ => Err(Failure::Response),
    }
}

/// `keep_refusals` also returns the JSON body of an error status. Without it, that body is never read.
pub(crate) fn exchange(
    port: u16,
    token: &str,
    method: &str,
    route: &str,
    body: &str,
    timeout: Duration,
    keep_refusals: bool,
) -> Result<(u16, Value), Failure> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
        .map_err(|_| Failure::Unreachable)?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|_| Failure::Transport)?;
    let text_media = match (method, route) {
        ("GET", "/v1/analytics/digest/weekly") => Some("text/markdown"),
        ("GET", "/v1/analytics/export?format=csv") => Some("text/csv"),
        _ => None,
    };
    use fw_core::trace_context::{Hop, Span};
    let mut trace = Span::outbound(Hop::Cli);
    trace.set_success(false);
    let trace_headers = trace.context().headers();
    let accept = text_media.unwrap_or("application/json");
    write!(stream, "{method} {route} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nAccept: {accept}\r\n{trace_headers}Connection: close\r\n")
        .map_err(|_| Failure::Transport)?;
    if !body.is_empty() {
        write!(
            stream,
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )
        .map_err(|_| Failure::Transport)?;
    }
    stream
        .write_all(b"\r\n")
        .and_then(|()| stream.write_all(body.as_bytes()))
        .map_err(|_| Failure::Transport)?;
    let response = read_response(&mut stream, Instant::now() + timeout, keep_refusals, text_media);
    trace.set_success(response.as_ref().is_ok_and(|(status, _)| *status < 400));
    response
}

fn read_response(
    stream: &mut TcpStream,
    deadline: Instant,
    keep_refusals: bool,
    text_media: Option<&str>,
) -> Result<(u16, Value), Failure> {
    let mut received = Vec::new();
    let header_end = loop {
        if let Some(start) = received.windows(4).position(|part| part == b"\r\n\r\n") {
            break start + 4;
        }
        if received.len() >= MAX_HEADERS {
            return Err(Failure::Response);
        }
        read_more(stream, deadline, &mut received, 8192)?;
    };
    if header_end > MAX_HEADERS {
        return Err(Failure::Response);
    }
    let head = std::str::from_utf8(&received[..header_end - 4]).map_err(|_| Failure::Response)?;
    let mut lines = head.split("\r\n");
    let mut status_line = lines.next().ok_or(Failure::Response)?.splitn(3, ' ');
    if !matches!(status_line.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(Failure::Response);
    }
    let status = status_line
        .next()
        .filter(|code| code.len() == 3)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|&code| (100..=599).contains(&code))
        .ok_or(Failure::Response)?;
    // Never follow Location headers.
    let refusal = keep_refusals && (400..600).contains(&status);
    if !(200..300).contains(&status) && !refusal {
        return Err(Failure::Http(status));
    }
    let mut length = None;
    let mut media = None;
    for line in lines {
        let (key, value) = line.split_once(':').ok_or(Failure::Response)?;
        if key.eq_ignore_ascii_case("content-type") && text_media.is_some()
            && media.replace(value.split(';').next().unwrap_or_default().trim()).is_some()
        {
            return Err(Failure::Response);
        }
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(Failure::Response);
        }
        if key.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err(Failure::Response);
            }
            length = value
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&len| len <= MAX_RESPONSE);
            if length.is_none() {
                return Err(Failure::Response);
            }
        }
    }
    let text_media = text_media.filter(|_| status == 200);
    if text_media.is_some_and(|expected| !media.is_some_and(|mime| mime.eq_ignore_ascii_case(expected))) {
        return Err(Failure::Response);
    }
    let end = header_end + length.ok_or(Failure::Response)?;
    if received.len() > end {
        return Err(Failure::Response);
    }
    while received.len() < end {
        let remaining = end - received.len();
        read_more(stream, deadline, &mut received, remaining)?;
    }
    if text_media.is_some() {
        let text = std::str::from_utf8(&received[header_end..end]).map_err(|_| Failure::Response)?;
        return Ok((status, Value::String(text.to_owned())));
    }
    let value =
        json_strict::parse_strict(&received[header_end..end]).map_err(|_| Failure::Response)?;
    Ok((status, value))
}

fn read_more(
    stream: &mut TcpStream,
    deadline: Instant,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Result<(), Failure> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Failure::Transport);
    }
    stream
        .set_read_timeout(Some(remaining))
        .map_err(|_| Failure::Transport)?;
    let mut chunk = [0; 8192];
    let capacity = limit.min(chunk.len());
    let count = stream
        .read(&mut chunk[..capacity])
        .map_err(|_| Failure::Transport)?;
    if count == 0 {
        return Err(Failure::Response);
    }
    bytes.extend_from_slice(&chunk[..count]);
    Ok(())
}

// Harness support is explicit. The pre-harness status response only contains the watcher snapshot.
fn status_result(response: &Value) -> Result<(Value, String), Failure> {
    if response["ok"] == false || !response["error"].is_null() {
        return Err(Failure::Rejected(crate::output::refusal_exit(200, response)));
    }
    let Some(harness) = response.get("harness") else {
        return Err(Failure::Unconfigured);
    };
    match harness["configured"].as_bool() {
        Some(true) => Ok((
            json!({"schema_version": CLI_SCHEMA_VERSION, "ok": true, "harness": {"configured": true}}),
            "Harness configured".into(),
        )),
        Some(false) => Err(Failure::Unconfigured),
        None => Err(Failure::Response),
    }
}

fn prompt_result(response: &Value, token: &str) -> Result<(Value, String), Failure> {
    if response["ok"] == false || !response["error"].is_null() {
        return Err(Failure::Rejected(crate::output::refusal_exit(200, response)));
    }
    if response["ok"] != true {
        return Err(Failure::Response);
    }
    let mut content = response["content"]
        .as_str()
        .ok_or(Failure::Response)?
        .to_owned();
    content.retain(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'));
    let content = redact::scrub(&content.replace(token, "<redacted>"), None);
    Ok((
        json!({"schema_version": CLI_SCHEMA_VERSION, "ok": true, "content": content}),
        content,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_allows_only_daemon_loopback_origins() {
        assert_eq!(parse_endpoint("http://127.0.0.1:3000/"), Ok(3000));
        assert_eq!(parse_endpoint("http://localhost"), Ok(80));
        for endpoint in [
            "https://localhost:3000",
            "http://127.0.0.2:3000",
            "http://[::1]:3000",
            "http://user@localhost:3000",
            "http://localhost:3000#fragment",
            "http://localhost:3000/path",
            "http://localhost:3000?query",
            "http://localhost:0",
            "http://localhost:+3000",
            "http://localhost:65536",
        ] {
            assert_eq!(parse_endpoint(endpoint), Err(()));
        }
    }

    #[test]
    fn stdin_prompt_is_bounded_utf8_and_non_empty() {
        let text = "line one\nDeux é\n";
        assert_eq!(read_prompt(text.as_bytes()), Ok(text.to_owned()));
        assert!(read_prompt(&b""[..]).is_err());
        assert!(read_prompt(&b" \n\t "[..]).is_err());
        assert!(read_prompt(&[0xff, 0xfe, b'a'][..]).is_err());
        assert!(read_prompt(&vec![b'a'; MAX_REQUEST][..]).is_ok());
        assert!(read_prompt(&vec![b'a'; MAX_REQUEST + 1][..]).is_err());
        // Never buffers past the cap, even from an unbounded reader.
        assert!(read_prompt(std::io::repeat(b'a')).is_err());
    }

    #[test]
    fn bearer_rejects_header_injection_and_non_token68() {
        assert!(valid_token("0123456789abcdef0123456789abcdef"));
        assert!(!valid_token(
            "0123456789abcdef0123456789abcdef\r\nX-Extra: yes"
        ));
        assert!(!valid_token("0123456789abcdef0123456789abc=def"));
        assert!(!valid_token("short"));
    }
}
