use super::{transport, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use fw_core::daemon_fs as fs;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use url::Url;

const SCOPE: &str = "https://www.googleapis.com/auth/colaboratory";
const STORE: &str = "Private Colab credential storage unavailable or unsafe";
const INVALID: &str = "Invalid or incomplete OAuth credentials. Login required.";
const CALLBACK: &str = "OAuth callback refused or timed out";
const CLIENT: &str = "Set COLAB_CLIENT_ID and COLAB_CLIENT_SECRET for a Google desktop client";
const MAX_BYTES: usize = 65536;

#[derive(Serialize, Deserialize)]
struct Token {
    client_id: String,
    scope: String,
    access_token: String,
    refresh_token: String,
    expires_at: i64,
}

#[derive(Deserialize)]
struct Reply {
    scope: Option<String>,
    token_type: String,
    access_token: String,
    refresh_token: Option<String>,
    expires_in: i64,
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let value = fw_core::json::parse_strict(
        bytes,
        fw_core::json::Limits {
            max_bytes: MAX_BYTES,
            ..Default::default()
        },
    )
    .map_err(|_| INVALID)?;
    serde_json::from_value(value).map_err(|_| INVALID)
}

fn validated(token: Token) -> Result<Token> {
    if !token.scope.split_ascii_whitespace().any(|s| s == SCOPE)
        || token.access_token.trim().is_empty()
        || token.refresh_token.trim().is_empty()
        || token.client_id.trim().is_empty()
        || token.expires_at <= 0
    {
        return Err(INVALID);
    }
    Ok(token)
}

fn issued(bytes: &[u8], client_id: String, previous: Option<Token>) -> Result<Token> {
    let reply: Reply = decode(bytes)?;
    if !reply.token_type.eq_ignore_ascii_case("bearer") || reply.expires_in <= 0 {
        return Err(INVALID);
    }
    validated(Token {
        client_id,
        scope: reply
            .scope
            .or_else(|| previous.as_ref().map(|t| t.scope.clone()))
            .ok_or(INVALID)?,
        access_token: reply.access_token,
        refresh_token: reply
            .refresh_token
            .or_else(|| previous.map(|t| t.refresh_token))
            .ok_or(INVALID)?,
        expires_at: Utc::now()
            .timestamp()
            .checked_add(reply.expires_in)
            .ok_or(INVALID)?,
    })
}

fn path() -> Result<PathBuf> {
    let home = PathBuf::from(std::env::var_os(fw_core::skill_dir::HOME_ENV).ok_or(STORE)?);
    if !home.is_absolute() {
        return Err(STORE);
    }
    let dir = home.join(".orbis-colab");
    fs::private_dir(&dir, true).map_err(|_| STORE)?;
    Ok(dir.join("oauth.json"))
}

fn read(path: &Path) -> Result<Option<Token>> {
    if !fs::regular_exists_no_follow(path).map_err(|_| STORE)? {
        return Ok(None);
    }
    #[cfg(windows)]
    fs::repair_private_acl(path).map_err(|_| STORE)?;
    let (file, meta) =
        fs::regular(path, std::fs::OpenOptions::new().read(true)).map_err(|_| STORE)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
            return Err(STORE);
        }
    }
    if meta.len() > MAX_BYTES as u64 {
        return Err(STORE);
    }
    validated(decode(
        &fs::read_bounded(file, MAX_BYTES).map_err(|_| STORE)?,
    )?)
    .map(Some)
}

fn save(path: &Path, token: &Token) -> Result<()> {
    let bytes = serde_json::to_vec(token).map_err(|_| STORE)?;
    if bytes.len() > MAX_BYTES {
        return Err(STORE);
    }
    fs::atomic_private(path, &bytes).map_err(|_| STORE)
}

fn summary(token: Option<&Token>) -> Value {
    match token {
        None => json!({"state":"signed_out"}),
        Some(t) => {
            json!({"state":if t.expires_at <= Utc::now().timestamp() {"expired"} else {"cached"}, "expires_at":t.expires_at})
        }
    }
}

pub(super) fn exit_code(reason: &str) -> i32 {
    match reason {
        CLIENT => crate::EXIT_INVALID_ARGS,
        CALLBACK | INVALID | transport::DENIED => crate::EXIT_REFUSED,
        transport::OFFLINE => crate::EXIT_TRANSPORT,
        _ => crate::EXIT_RUNTIME,
    }
}

pub(super) fn status() -> Result<Value> {
    Ok(summary(read(&path()?)?.as_ref()))
}

pub(super) fn manage(action: &str) -> Result<Value> {
    let path = path()?;
    let _lock = fs::lock(&path.with_extension("lock"))
        .map_err(|_| STORE)?
        .ok_or("Another OAuth operation is active")?;
    if action == "logout" {
        fs::remove_if_present(&path).map_err(|_| STORE)?;
        return Ok(summary(None));
    }
    let env = |key| {
        std::env::var(key)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or(CLIENT)
    };
    let id = env("COLAB_CLIENT_ID")?;
    let secret = env("COLAB_CLIENT_SECRET")?;
    let mut fields = vec![
        ("client_id", id.as_str()),
        ("client_secret", secret.as_str()),
    ];
    let previous;
    let (redirect, verifier, code);
    if action == "refresh" {
        previous = Some(read(&path)?.filter(|t| t.client_id == id).ok_or(INVALID)?);
        fields.extend([
            ("grant_type", "refresh_token"),
            (
                "refresh_token",
                previous.as_ref().ok_or(INVALID)?.refresh_token.as_str(),
            ),
        ]);
    } else {
        previous = None;
        (redirect, verifier, code) = authorize(&id)?;
        fields.extend([
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("code_verifier", verifier.as_str()),
            ("redirect_uri", redirect.as_str()),
        ]);
    }
    let response = transport::exchange(&fields)?;
    let token = issued(&response, id, previous)?;
    save(&path, &token)?;
    Ok(summary(Some(&token)))
}

fn consent(id: &str, redirect: &str, state: &str, verifier: &str) -> Result<Url> {
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    Url::parse_with_params(
        "https://accounts.google.com/o/oauth2/v2/auth",
        [
            ("client_id", id),
            ("redirect_uri", redirect),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("state", state),
            ("code_challenge_method", "S256"),
            ("code_challenge", challenge.as_str()),
        ],
    )
    .map_err(|_| CALLBACK)
}

fn callback(line: &str, expected: &str) -> Result<String> {
    let mut parts = line.split_ascii_whitespace();
    if parts.next() != Some("GET") {
        return Err(CALLBACK);
    }
    let query = parts
        .next()
        .and_then(|s| s.strip_prefix("/?"))
        .ok_or(CALLBACK)?;
    if parts.next() != Some("HTTP/1.1") || parts.next().is_some() {
        return Err(CALLBACK);
    }
    let (mut state, mut code) = (None, None);
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "state" if state.is_none() => state = Some(v),
            "code" if code.is_none() => code = Some(v),
            "error" | "state" | "code" => return Err(CALLBACK),
            _ => (),
        }
    }
    if state.as_deref() != Some(expected) {
        return Err(CALLBACK);
    }
    code.filter(|v| !v.trim().is_empty())
        .map(|v| v.into_owned())
        .ok_or(CALLBACK)
}

fn authorize(id: &str) -> Result<(String, String, String)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| CALLBACK)?;
    listener.set_nonblocking(true).map_err(|_| CALLBACK)?;
    let redirect = format!("http://{}/", listener.local_addr().map_err(|_| CALLBACK)?);
    let state = fs::nonce().map_err(|_| CALLBACK)?;
    let verifier = format!(
        "{}{}",
        fs::nonce().map_err(|_| CALLBACK)?,
        fs::nonce().map_err(|_| CALLBACK)?
    );
    let url = consent(id, &redirect, &state, &verifier)?;
    eprintln!("Open on this host within five minutes:\n{url}");
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        let mut socket = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(_) => return Err(CALLBACK),
        };
        socket.set_nonblocking(false).map_err(|_| CALLBACK)?;
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .map_err(|_| CALLBACK)?;
        socket
            .set_write_timeout(Some(Duration::from_secs(3)))
            .map_err(|_| CALLBACK)?;
        let mut line = String::new();
        if BufReader::new((&socket).take(8192))
            .read_line(&mut line)
            .is_err()
            || !line.ends_with("\r\n")
        {
            continue;
        }
        let Ok(code) = callback(&line, &state) else {
            continue;
        };
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nReturn to the CLI to check login.");
        return Ok((redirect, verifier, code));
    }
    Err(CALLBACK)
}

#[cfg(test)]
mod tests;
