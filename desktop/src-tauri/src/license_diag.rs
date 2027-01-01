//! Offline license activation and the redacted diagnostics report: typed Tauri commands for the
//! "Diagnostics & License" panel.
//!
//! Safety rules, all enforced here rather than in the window:
//! * Only the PUBLIC license key is ever read, and only its SHA-256 fingerprint leaves this module.
//!   A pasted token that carries anything shaped like private key material is rejected unread.
//! * A pasted token is never echoed back; the window only sees the parsed display fields.
//! * Signature and expiry checks stay in `license_check.py` (the single verifier); a token is staged
//!   beside `license.json`, checked there with `--enforce`, and only a `licensed` result is moved
//!   into place, so the activated bytes are exactly the verified bytes.
//! * The diagnostics bundle's SHA-256 is recomputed here from the written zip and compared with the
//!   exporter's own claim; the redaction readout carries archive names and counts, never a raw path.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde_json::Value;

use crate::contract::{self, DiagnosticsExport, LicenseMode, LicenseStatus, ShellError, ShellErrorCode};
use crate::daemon_client;
use crate::runner::{self, process_env, skill_dir};

// ---------------------------------------------------------------------------------------------- limits

/// Largest license document accepted (mirrors `license_check.py` MAX_LICENSE_BYTES).
pub const MAX_LICENSE_BYTES: usize = 16 * 1024;
/// Largest public key file read (mirrors `license_check.py` MAX_KEY_BYTES).
pub const MAX_PUBKEY_BYTES: u64 = 4 * 1024;
/// Largest pasted token accepted: a base64 encoding of a MAX_LICENSE_BYTES document plus slack.
pub const MAX_TOKEN_CHARS: usize = MAX_LICENSE_BYTES * 2;
/// Optional prefix on a base64 token ("Fleet Watch License, schema 1").
pub const TOKEN_PREFIX: &str = "FWL1.";
/// The trusted public key `license_check.py` uses (beside `license.json` in the skill folder).
pub const LICENSE_PUBKEY_FILE: &str = "license_key.pub";
/// Ed25519 public key length in bytes.
const PUBLIC_KEY_LEN: usize = 32;
/// How many fingerprint bytes are shown, and how many hex digits per group.
const FINGERPRINT_BYTES: usize = 16;
const FINGERPRINT_GROUP: usize = 4;
const FINGERPRINT_PREFIX: &str = "SHA256:";
/// Display bounds for license fields.
const MAX_PLAN_CHARS: usize = 48;
const MAX_EXPIRY_CHARS: usize = 40;
const MAX_FEATURES: usize = 16;
const MAX_FEATURE_LEN: usize = 32;
const MAX_REASON_LEN: usize = 64;
/// Diagnostics readout bounds.
const MAX_REPORT_ENTRIES: usize = 32;
const MAX_ARCHIVE_PATH_CHARS: usize = 64;
const MAX_STATUS_LEN: usize = 32;
const SHA256_HEX_LEN: usize = 64;
/// Lower-cased key fragments that mark private key material inside a pasted token.
const SECRET_KEY_MARKERS: &[&str] = &["private", "secret", "seed", "password", "passphrase"];
/// Value fragment that marks a PEM private key inside a pasted token.
const PEM_PRIVATE_MARKER: &str = "PRIVATE KEY";
/// Suffix of the per-attempt staging file written beside `license.json`.
const STAGING_SUFFIX: &str = ".activate.tmp";
/// Fixed reason codes produced here (license_check.py produces the rest).
pub const REASON_TOKEN_EMPTY: &str = "token_empty";
pub const REASON_TOKEN_TOO_LARGE: &str = "token_too_large";
pub const REASON_TOKEN_MALFORMED: &str = "token_malformed";
pub const REASON_TOKEN_SECRET: &str = "token_contains_secret";
pub const REASON_LICENSE_MISSING: &str = "license_missing";
pub const REASON_LICENSE_UNREADABLE: &str = "license_unreadable";
pub const REASON_LICENSE_FILE_UNSAFE: &str = "license_file_unsafe";
pub const REASON_ACTIVATION_WRITE_FAILED: &str = "activation_write_failed";

// ---------------------------------------------------------------------------------------------- sha-256

/// Streaming SHA-256 (FIPS 180-4); kept dependency-free so the desktop crate's lock file is unchanged.
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
    0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
    0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
    0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];
const SHA256_INIT: [u32; 8] =
    [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self { state: SHA256_INIT, buf: [0; 64], buf_len: 0, total_len: 0 }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        while !data.is_empty() {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (chunk, word) in out.chunks_exact_mut(4).zip(self.state) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

// ---------------------------------------------------------------------------------------------- tokens

/// Decode standard or URL-safe base64, padding optional, whitespace ignored.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn sextet(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    }
    let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let body_len = clean.iter().rposition(|&b| b != b'=').map_or(0, |i| i + 1);
    if clean.len() - body_len > 2 || clean[..body_len].contains(&b'=') || body_len % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(body_len * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in &clean[..body_len] {
        acc = (acc << 6) | sextet(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Pasted token -> license document bytes: raw JSON, or base64/base64url JSON with an optional `FWL1.` prefix.
pub fn decode_token(token: &str) -> Result<Vec<u8>, &'static str> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(REASON_TOKEN_EMPTY);
    }
    if trimmed.chars().count() > MAX_TOKEN_CHARS {
        return Err(REASON_TOKEN_TOO_LARGE);
    }
    let bytes = if trimmed.starts_with('{') {
        trimmed.as_bytes().to_vec()
    } else {
        let body = trimmed.strip_prefix(TOKEN_PREFIX).unwrap_or(trimmed);
        base64_decode(body).ok_or(REASON_TOKEN_MALFORMED)?
    };
    if bytes.len() > MAX_LICENSE_BYTES {
        return Err(REASON_TOKEN_TOO_LARGE);
    }
    Ok(bytes)
}

/// True when any key (at any depth) names secret material, or any string carries a PEM private key.
pub fn carries_secret(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(k, v)| {
            let key = k.to_ascii_lowercase();
            SECRET_KEY_MARKERS.iter().any(|m| key.contains(m)) || carries_secret(v)
        }),
        Value::Array(items) => items.iter().any(carries_secret),
        Value::String(s) => s.to_ascii_uppercase().contains(PEM_PRIVATE_MARKER),
        _ => false,
    }
}

/// Display fields of a license document. Shown as "unverified" unless the verifier says `licensed`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LicenseFields {
    pub plan: Option<String>,
    pub expiry: Option<String>,
    pub seats: Option<u64>,
    pub features: Vec<String>,
}

fn clean_expiry(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?.trim();
    let ok = !s.is_empty()
        && s.len() <= MAX_EXPIRY_CHARS
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'+' | b'-' | b'.' | b' '));
    ok.then(|| s.to_string())
}

fn clean_plan(value: Option<&Value>) -> Option<String> {
    let text = contract::clean_text(value)?;
    let mut out: String = text.chars().take(MAX_PLAN_CHARS).collect();
    if text.chars().count() > MAX_PLAN_CHARS {
        out.push('…');
    }
    Some(out)
}

/// Bounded display fields from a parsed license document (never the customer, signature or any key).
pub fn license_fields(doc: &Value) -> LicenseFields {
    let features = doc
        .get("features")
        .and_then(Value::as_array)
        .map(|items| {
            items.iter().filter_map(|v| contract::ident(Some(v), MAX_FEATURE_LEN)).take(MAX_FEATURES).collect()
        })
        .unwrap_or_default();
    LicenseFields {
        plan: clean_plan(doc.get("edition")),
        expiry: clean_expiry(doc.get("expiry")),
        seats: doc.get("seats").and_then(Value::as_u64),
        features,
    }
}

/// Decode, parse and screen a pasted token. Err carries a fixed reason code.
pub fn screen_token(token: &str) -> Result<(Vec<u8>, LicenseFields), &'static str> {
    let bytes = decode_token(token)?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|_| REASON_TOKEN_MALFORMED)?;
    if !doc.is_object() {
        return Err(REASON_TOKEN_MALFORMED);
    }
    if carries_secret(&doc) {
        return Err(REASON_TOKEN_SECRET);
    }
    let fields = license_fields(&doc);
    if fields.plan.is_none() || fields.expiry.is_none() {
        return Err(REASON_TOKEN_MALFORMED);
    }
    Ok((bytes, fields))
}

// ---------------------------------------------------------------------------------------------- key fingerprint

/// `SHA256:abcd:ef01:...` over the 32 public key bytes; the key itself is never returned.
pub fn key_fingerprint(key: &[u8]) -> String {
    let digest = hex(&sha256(key)[..FINGERPRINT_BYTES]);
    let groups: Vec<&str> =
        (0..digest.len()).step_by(FINGERPRINT_GROUP).map(|i| &digest[i..i + FINGERPRINT_GROUP]).collect();
    format!("{FINGERPRINT_PREFIX}{}", groups.join(":"))
}

/// `license_key.pub` text -> key bytes: exactly one non-comment hex line of PUBLIC_KEY_LEN bytes.
pub fn parse_public_key(text: &str) -> Option<Vec<u8>> {
    let lines: Vec<&str> =
        text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    match lines.as_slice() {
        [line] => from_hex(line).filter(|k| k.len() == PUBLIC_KEY_LEN),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------- bounded reads

enum FileRead {
    Missing,
    Unsafe,
    Bytes(Vec<u8>),
}

/// Read a regular, non-link file of at most `limit` bytes without following symlinks or reparse points.
fn read_bounded(path: &Path, limit: u64) -> FileRead {
    let file = match crate::open_no_follow(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return FileRead::Missing,
        Err(_) => return FileRead::Unsafe,
    };
    match file.metadata() {
        Ok(meta) if crate::is_regular_non_reparse(&meta) && meta.len() <= limit => {}
        _ => return FileRead::Unsafe,
    }
    let mut bytes = Vec::new();
    if file.take(limit + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > limit {
        return FileRead::Unsafe;
    }
    FileRead::Bytes(bytes)
}

fn public_key_fingerprint(skill: &Path) -> Option<String> {
    match read_bounded(&skill.join(LICENSE_PUBKEY_FILE), MAX_PUBKEY_BYTES) {
        FileRead::Bytes(raw) => std::str::from_utf8(&raw).ok().and_then(parse_public_key).map(|k| key_fingerprint(&k)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------- license commands

/// Installed license as the panel shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LicenseDetails {
    /// Policy-aware status (`license_check.py`, `--enforce` only when config.json turns it on).
    pub status: LicenseStatus,
    pub present: bool,
    /// Signature + expiry check with `--enforce` regardless of policy.
    pub verified: bool,
    pub verification_reason: String,
    #[serde(flatten)]
    pub fields: LicenseFields,
    pub key_fingerprint: Option<String>,
}

/// Result of checking a pasted token. The token itself is never echoed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LicenseTokenCheck {
    pub valid: bool,
    pub reason: String,
    #[serde(flatten)]
    pub fields: LicenseFields,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LicenseActivation {
    pub activated: bool,
    pub check: LicenseTokenCheck,
    /// The installed license after a successful activation.
    pub details: Option<LicenseDetails>,
}

impl LicenseTokenCheck {
    fn rejected(reason: &str, fields: LicenseFields) -> Self {
        Self { valid: false, reason: reason.to_string(), fields }
    }
}

/// Run the single verifier with `--enforce` on `license_path`.
pub(crate) fn forced_check(skill: &Path, license_path: &Path) -> Result<LicenseStatus, ShellError> {
    let args = vec!["license".into(), "--skill-dir".into(), skill.as_os_str().into(),
                    "--license-file".into(), license_path.as_os_str().into(), "--json".into()];
    contract::parse_license(&crate::native_json(args, runner::LICENSE_LIMITS)?)
}

fn reason_of(status: &LicenseStatus) -> String {
    contract::ident(Some(&Value::String(status.reason.clone())), MAX_REASON_LEN).unwrap_or_else(|| "unknown".into())
}

pub fn license_details_in(skill: &Path) -> Result<LicenseDetails, ShellError> {
    let config = crate::read_config(skill)?;
    let enforced = contract::license_enforced(config.as_ref());
    let key_fingerprint = public_key_fingerprint(skill);
    if let Some(obj) = daemon_client::try_fetch_license_in(skill)? {
        let val = Value::Object(obj);
        let (status, verified, verification_reason) = contract::parse_daemon_license(&val, enforced)?;
        let present = val.get("status").and_then(Value::as_str) != Some("missing");
        let license_path = skill.join(runner::LICENSE_FILE);
        let fields = match read_bounded(&license_path, MAX_LICENSE_BYTES as u64) {
            FileRead::Bytes(raw) => serde_json::from_slice::<Value>(&raw)
                .ok()
                .filter(Value::is_object)
                .map(|doc| license_fields(&doc))
                .unwrap_or_else(|| license_fields(&val)),
            _ => license_fields(&val),
        };
        return Ok(LicenseDetails { status, present, verified, verification_reason, fields, key_fingerprint });
    }
    let status = crate::license_status_in(skill)?;
    let license_path = skill.join(runner::LICENSE_FILE);
    let (present, fields, verified, verification_reason) = match read_bounded(&license_path, MAX_LICENSE_BYTES as u64) {
        FileRead::Missing => (false, LicenseFields::default(), false, REASON_LICENSE_MISSING.to_string()),
        FileRead::Unsafe => (true, LicenseFields::default(), false, REASON_LICENSE_UNREADABLE.to_string()),
        FileRead::Bytes(raw) => {
            let doc: Option<Value> = serde_json::from_slice(&raw).ok().filter(Value::is_object);
            let fields = doc.as_ref().map(license_fields).unwrap_or_default();
            // When policy already enforces, the status *is* the forced check; skip the second run.
            let checked;
            let forced = if status.enforced {
                &status
            } else {
                checked = forced_check(skill, &license_path)?;
                &checked
            };
            (true, fields, forced.mode == LicenseMode::Licensed, reason_of(forced))
        }
    };
    Ok(LicenseDetails { status, present, verified, verification_reason, fields, key_fingerprint })
}

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

fn staging_path(skill: &Path) -> PathBuf {
    let n = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    skill.join(format!("{}.{}-{n}{STAGING_SUFFIX}", runner::LICENSE_FILE, std::process::id()))
}

fn remove_if_regular(path: &Path) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| crate::is_regular_non_reparse(&m)) {
        let _ = std::fs::remove_file(path);
    }
}

/// Stage `bytes` beside license.json, check it, and (when `install` and licensed) move it into place.
fn stage_and_check(skill: &Path, bytes: &[u8], fields: LicenseFields, install: bool) -> Result<(LicenseTokenCheck, bool), ShellError> {
    if !crate::is_dir_non_reparse(skill) {
        return Err(ShellError::new(ShellErrorCode::ConfigUnreadable));
    }
    let staged = staging_path(skill);
    let written = OpenOptions::new().write(true).create_new(true).open(&staged).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    if written.is_err() {
        remove_if_regular(&staged);
        return Ok((LicenseTokenCheck::rejected(REASON_ACTIVATION_WRITE_FAILED, fields), false));
    }
    let checked = forced_check(skill, &staged);
    let status = match checked {
        Ok(s) => s,
        Err(e) => {
            remove_if_regular(&staged);
            return Err(e);
        }
    };
    let check = LicenseTokenCheck { valid: status.mode == LicenseMode::Licensed, reason: reason_of(&status), fields };
    if !(install && check.valid) {
        remove_if_regular(&staged);
        return Ok((check, false));
    }
    let target = skill.join(runner::LICENSE_FILE);
    let target_ok = match std::fs::symlink_metadata(&target) {
        Ok(meta) => crate::is_regular_non_reparse(&meta),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    if !target_ok {
        remove_if_regular(&staged);
        return Ok((LicenseTokenCheck::rejected(REASON_LICENSE_FILE_UNSAFE, check.fields), false));
    }
    if std::fs::rename(&staged, &target).is_err() {
        remove_if_regular(&staged);
        return Ok((LicenseTokenCheck::rejected(REASON_ACTIVATION_WRITE_FAILED, check.fields), false));
    }
    Ok((check, true))
}

pub fn verify_token_in(skill: &Path, token: &str) -> Result<LicenseTokenCheck, ShellError> {
    match screen_token(token) {
        Err(reason) => Ok(LicenseTokenCheck::rejected(reason, LicenseFields::default())),
        Ok((bytes, fields)) => stage_and_check(skill, &bytes, fields, false).map(|(check, _)| check),
    }
}

pub fn activate_token_in(skill: &Path, token: &str) -> Result<LicenseActivation, ShellError> {
    let (bytes, fields) = match screen_token(token) {
        Err(reason) => {
            let check = LicenseTokenCheck::rejected(reason, LicenseFields::default());
            return Ok(LicenseActivation { activated: false, check, details: None });
        }
        Ok(screened) => screened,
    };
    let (check, activated) = stage_and_check(skill, &bytes, fields, true)?;
    let details = if activated { Some(license_details_in(skill)?) } else { None };
    Ok(LicenseActivation { activated, check, details })
}

// ---------------------------------------------------------------------------------------------- diagnostics report

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RedactionSummary {
    pub included_files: u64,
    pub redacted_files: u64,
    pub truncated_files: u64,
    pub skipped_files: u64,
    pub missing_files: u64,
    pub original_bytes: u64,
    pub included_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReportEntry {
    pub archive_path: String,
    pub status: String,
    pub redacted: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiagnosticsReport {
    pub export: DiagnosticsExport,
    /// SHA-256 of the written zip, computed here.
    pub sha256: String,
    /// True when the exporter's own `sha256` claim matches ours.
    pub sha256_verified: bool,
    pub redaction: RedactionSummary,
    pub entries: Vec<ReportEntry>,
}

/// A zip member name safe to show: relative, no `..`, a small character set, bounded.
pub fn clean_archive_path(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    let ok = !s.is_empty()
        && s.len() <= MAX_ARCHIVE_PATH_CHARS
        && !s.starts_with('/')
        && !s.split('/').any(|part| part.is_empty() || part == "..")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'));
    ok.then(|| s.to_string())
}

/// Redaction counts and the bounded entry list from `diagnostics_export.py --json` `entries`.
pub fn redaction_summary(value: &Value) -> (RedactionSummary, Vec<ReportEntry>) {
    let mut summary = RedactionSummary::default();
    let mut entries = Vec::new();
    let empty = Vec::new();
    let items = value.get("entries").and_then(Value::as_array).unwrap_or(&empty);
    for item in items {
        let status = contract::ident(item.get("status"), MAX_STATUS_LEN).unwrap_or_else(|| "unknown".into());
        let flag = |k: &str| item.get(k).and_then(Value::as_bool) == Some(true);
        let num = |k: &str| item.get(k).and_then(Value::as_u64).unwrap_or(0);
        let (redacted, truncated) = (flag("redacted"), flag("truncated"));
        match status.as_str() {
            "included" => {
                summary.included_files += 1;
                summary.original_bytes = summary.original_bytes.saturating_add(num("original_bytes"));
                summary.included_bytes = summary.included_bytes.saturating_add(num("included_bytes"));
                summary.redacted_files += u64::from(redacted);
                summary.truncated_files += u64::from(truncated);
            }
            "missing" => summary.missing_files += 1,
            s if s.starts_with("skipped_") => summary.skipped_files += 1,
            _ => {}
        }
        if entries.len() < MAX_REPORT_ENTRIES {
            if let Some(archive_path) = clean_archive_path(item.get("archive_path")) {
                entries.push(ReportEntry { archive_path, status, redacted, truncated });
            }
        }
    }
    (summary, entries)
}

fn hash_file(path: &Path) -> Option<String> {
    let mut file = crate::open_no_follow(path).ok()?;
    if !file.metadata().is_ok_and(|m| crate::is_regular_non_reparse(&m)) {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return None,
        }
    }
    Some(hex(&hasher.finish()))
}

fn report_from(export: DiagnosticsExport, zip: &Path, value: &Value) -> Result<DiagnosticsReport, ShellError> {
    let sha256 = hash_file(zip).ok_or_else(|| ShellError::new(ShellErrorCode::ExportFailed))?;
    let claimed = value.get("sha256").and_then(Value::as_str).filter(|s| s.len() == SHA256_HEX_LEN);
    let sha256_verified = claimed.is_some_and(|c| c.eq_ignore_ascii_case(&sha256));
    let (redaction, entries) = redaction_summary(value);
    Ok(DiagnosticsReport { export, sha256, sha256_verified, redaction, entries })
}

pub fn diagnostics_report_with_limits(
    skill: &Path,
    folder: &Path,
    label: &'static str,
    limits: runner::Limits,
) -> Result<DiagnosticsReport, ShellError> {
    let (export, zip, value) = crate::export_diagnostics_raw(skill, folder, label, limits)?;
    report_from(export, &zip, &value).inspect_err(|_| remove_if_regular(&zip))
}

// ---------------------------------------------------------------------------------------------- tauri commands

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, ShellError> + Send + 'static) -> Result<T, ShellError> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|_| ShellError::new(ShellErrorCode::Internal))?
}

fn current_skill() -> Result<PathBuf, ShellError> {
    skill_dir(&process_env)
}

#[tauri::command]
pub async fn get_license_details() -> Result<LicenseDetails, ShellError> {
    blocking(|| license_details_in(&current_skill()?)).await
}

#[tauri::command]
pub async fn verify_license_token(token: String) -> Result<LicenseTokenCheck, ShellError> {
    blocking(move || verify_token_in(&current_skill()?, &token)).await
}

#[tauri::command]
pub async fn activate_license_token(token: String) -> Result<LicenseActivation, ShellError> {
    blocking(move || activate_token_in(&current_skill()?, &token)).await
}

#[tauri::command]
pub async fn export_diagnostics_report() -> Result<DiagnosticsReport, ShellError> {
    blocking(|| {
        let skill = current_skill()?;
        let (folder, label) = crate::export_folder()?;
        diagnostics_report_with_limits(&skill, &folder, label, runner::EXPORT_LIMITS)
    })
    .await
}

// ---------------------------------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fw-licdiag-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        dir
    }

    fn b64url(data: &[u8]) -> String {
        const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let n = chunk.iter().enumerate().fold(0u32, |acc, (i, &b)| acc | (u32::from(b) << (16 - 8 * i)));
            for i in 0..=chunk.len() {
                out.push(ALPHA[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    }

    fn sample_doc() -> Value {
        json!({
            "schema": 1, "customer": "Example Co", "edition": "Pro", "seats": 5,
            "expiry": "2027-12-31T00:00:00+00:00", "features": ["pacing", "diagnostics", "BAD-Feature", 7],
            "signature": "00".repeat(64),
        })
    }

    fn leftover_staging(skill: &Path) -> usize {
        std::fs::read_dir(skill)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(STAGING_SUFFIX))
            .count()
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Streaming in odd-sized pieces equals one-shot hashing across block boundaries.
        let data: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let mut h = Sha256::new();
        for piece in data.chunks(37) {
            h.update(piece);
        }
        assert_eq!(h.finish(), sha256(&data));
    }

    #[test]
    fn base64_accepts_both_alphabets_and_rejects_garbage() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVs\nbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("-_8").unwrap(), vec![0xfb, 0xff]);
        assert_eq!(base64_decode("+/8=").unwrap(), vec![0xfb, 0xff]);
        assert!(base64_decode("a").is_none());
        assert!(base64_decode("ab=c").is_none());
        assert!(base64_decode("ab!c").is_none());
        assert!(base64_decode("ab===").is_none());
    }

    #[test]
    fn tokens_decode_from_json_or_prefixed_base64() {
        let raw = sample_doc().to_string();
        assert_eq!(decode_token(&format!("  {raw}\n")).unwrap(), raw.as_bytes());
        assert_eq!(decode_token(&format!("{TOKEN_PREFIX}{}", b64url(raw.as_bytes()))).unwrap(), raw.as_bytes());
        assert_eq!(decode_token(&b64url(raw.as_bytes())).unwrap(), raw.as_bytes());
        assert_eq!(decode_token("   ").unwrap_err(), REASON_TOKEN_EMPTY);
        assert_eq!(decode_token("FWL1.***").unwrap_err(), REASON_TOKEN_MALFORMED);
        assert_eq!(decode_token(&"A".repeat(MAX_TOKEN_CHARS + 1)).unwrap_err(), REASON_TOKEN_TOO_LARGE);
        let big = format!("{{\"pad\":\"{}\"}}", "x".repeat(MAX_LICENSE_BYTES));
        assert_eq!(decode_token(&big).unwrap_err(), REASON_TOKEN_TOO_LARGE);
    }

    #[test]
    fn tokens_with_private_key_material_are_rejected() {
        for doc in [
            json!({"edition": "Pro", "expiry": "2027-01-01T00:00:00Z", "private_key": "ab"}),
            json!({"edition": "Pro", "expiry": "2027-01-01T00:00:00Z", "meta": {"Signing_Seed": "ab"}}),
            json!({"edition": "Pro", "expiry": "2027-01-01T00:00:00Z", "notes": ["-----BEGIN PRIVATE KEY-----"]}),
            json!({"edition": "Pro", "expiry": "2027-01-01T00:00:00Z", "client_secret": null}),
        ] {
            assert_eq!(screen_token(&doc.to_string()).unwrap_err(), REASON_TOKEN_SECRET, "{doc}");
        }
        assert!(!carries_secret(&sample_doc()));
    }

    #[test]
    fn license_fields_are_bounded_and_never_carry_customer_or_signature() {
        let (_, fields) = screen_token(&sample_doc().to_string()).unwrap();
        assert_eq!(fields.plan.as_deref(), Some("Pro"));
        assert_eq!(fields.expiry.as_deref(), Some("2027-12-31T00:00:00+00:00"));
        assert_eq!(fields.seats, Some(5));
        assert_eq!(fields.features, vec!["pacing", "diagnostics"]);
        let json = serde_json::to_string(&fields).unwrap();
        assert!(!json.contains("Example Co") && !json.contains("signature"));

        let many: Vec<String> = (0..40).map(|i| format!("f{i}")).collect();
        let doc = json!({"edition": "E".repeat(200), "expiry": "<script>", "features": many});
        let f = license_fields(&doc);
        assert_eq!(f.features.len(), MAX_FEATURES);
        assert!(f.plan.unwrap().chars().count() <= MAX_PLAN_CHARS + 1);
        assert_eq!(f.expiry, None);
        assert_eq!(screen_token(&doc.to_string()).unwrap_err(), REASON_TOKEN_MALFORMED);
        assert_eq!(screen_token("[1,2]").unwrap_err(), REASON_TOKEN_MALFORMED);
        assert_eq!(screen_token("{not json").unwrap_err(), REASON_TOKEN_MALFORMED);
    }

    #[test]
    fn fingerprint_is_a_digest_never_the_key() {
        let key_hex = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let key = parse_public_key(&format!("# Fleet Watch license key\n{key_hex}\n")).unwrap();
        let fp = key_fingerprint(&key);
        assert!(fp.starts_with(FINGERPRINT_PREFIX));
        let body = fp.trim_start_matches(FINGERPRINT_PREFIX);
        assert_eq!(body.split(':').count(), FINGERPRINT_BYTES * 2 / FINGERPRINT_GROUP);
        assert!(body.split(':').all(|g| g.len() == FINGERPRINT_GROUP));
        assert_eq!(body.replace(':', ""), hex(&sha256(&key)[..FINGERPRINT_BYTES]));
        assert!(!fp.contains(&key_hex[..8]));
        assert_eq!(parse_public_key("abcd"), None);
        assert_eq!(parse_public_key(&format!("{key_hex}\n{key_hex}")), None);
    }

    #[test]
    fn redaction_summary_counts_and_cleans_entries() {
        let value = json!({"entries": [
            {"archive_path": "config.json", "status": "included", "redacted": true, "original_bytes": 100, "included_bytes": 80},
            {"archive_path": "daemon/events.tail.jsonl", "status": "included", "redacted": true, "truncated": true,
             "original_bytes": 5000, "included_bytes": 900},
            {"archive_path": "license.json", "status": "missing"},
            {"archive_path": "../etc/passwd", "status": "skipped_unsafe_path"},
            {"archive_path": "C:\\Users\\example\\x.json", "status": "skipped_unreadable"},
            {"archive_path": "/abs.json", "status": "Weird Status"},
        ]});
        let (s, entries) = redaction_summary(&value);
        assert_eq!(s, RedactionSummary {
            included_files: 2, redacted_files: 2, truncated_files: 1, skipped_files: 2, missing_files: 1,
            original_bytes: 5100, included_bytes: 980,
        });
        let names: Vec<&str> = entries.iter().map(|e| e.archive_path.as_str()).collect();
        assert_eq!(names, vec!["config.json", "daemon/events.tail.jsonl", "license.json"]);
        assert!(entries[1].truncated && entries[1].redacted);
        assert_eq!(redaction_summary(&json!({})).0, RedactionSummary::default());
    }

    #[test]
    fn verify_and_activate_stage_check_and_install_only_valid_tokens() {
        let skill = temp_dir("activate");
        let key_hex = "03a107bff3ce10be1d70dd18e74bc09967e4d6309ba50d5f1ddc8664125531b8";
        std::fs::write(skill.join(LICENSE_PUBKEY_FILE), key_hex).unwrap();
        std::fs::write(skill.join("update_key.pub"), "79b5562e8fe654f94078b112e8a98ba7901f853ae695bed7e0e3910bad049664").unwrap();
        let target = skill.join(runner::LICENSE_FILE);

        // Bad signature: verify reports it, activation installs nothing, no staging left behind.
        let bad = sample_doc().to_string();
        let check = verify_token_in(&skill, &bad).unwrap();
        assert!(!check.valid);
        assert_eq!(check.reason, "license_bad_signature");
        assert_eq!(check.fields.plan.as_deref(), Some("Pro"));
        let act = activate_token_in(&skill, &bad).unwrap();
        assert!(!act.activated && act.details.is_none());
        assert!(!target.exists());
        assert_eq!(leftover_staging(&skill), 0);

        // Screened-out tokens never reach the verifier or the disk.
        let secret = json!({"edition": "Pro", "expiry": "2027-01-01T00:00:00Z", "private_key": "00"}).to_string();
        assert_eq!(activate_token_in(&skill, &secret).unwrap().check.reason, REASON_TOKEN_SECRET);
        assert!(!target.exists());

        // Valid token (base64url + prefix): verify does not install; activate installs exactly those bytes.
        let mut good = sample_doc();
        good["expiry"] = json!("2099-12-31T00:00:00+00:00");
        good["signature"] = json!("3ad454eb4e410b3f5041ce0507e63f49a5105e921e9d50bb29dcb8276ec31b91154bb0111d2c0bf133757259b5a4fbdcb3c62f2606ce567cf09dbfa4731c4e03");
        let good_raw = good.to_string();
        let token = format!("{TOKEN_PREFIX}{}", b64url(good_raw.as_bytes()));
        assert!(verify_token_in(&skill, &token).unwrap().valid);
        assert!(!target.exists());
        let act = activate_token_in(&skill, &token).unwrap();
        assert!(act.activated && act.check.valid);
        assert_eq!(std::fs::read(&target).unwrap(), good_raw.as_bytes());
        assert_eq!(leftover_staging(&skill), 0);
        let details = act.details.unwrap();
        assert!(details.present && details.verified);
        assert_eq!(details.verification_reason, "license_valid");
        assert_eq!(details.status.mode, LicenseMode::Unrestricted); // config.json does not enforce
        assert_eq!(details.fields.features, vec!["pacing", "diagnostics"]);
        assert!(details.key_fingerprint.is_some());

        let fp = details.key_fingerprint.clone().unwrap();
        assert!(fp.starts_with(FINGERPRINT_PREFIX));
        let wire = serde_json::to_string(&details).unwrap();
        assert!(!wire.contains(key_hex) && !wire.contains("Example Co") && !wire.contains("\"good\""));

        // A bad token never replaces a valid installed license.
        assert!(!activate_token_in(&skill, &bad).unwrap().activated);
        assert_eq!(std::fs::read(&target).unwrap(), good_raw.as_bytes());

        std::fs::remove_dir_all(&skill).unwrap();
    }

    #[test]
    fn details_report_missing_license_without_running_a_forced_check() {
        let skill = temp_dir("details-missing");
        let d = license_details_in(&skill).unwrap();
        assert!(!d.present && !d.verified);
        assert_eq!(d.verification_reason, REASON_LICENSE_MISSING);
        assert_eq!(d.fields, LicenseFields::default());
        std::fs::remove_dir_all(&skill).unwrap();
    }

    #[test]
    fn diagnostics_report_recomputes_sha256_and_flags_a_wrong_claim() {
        let dir = temp_dir("report");
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let zip = out.join("sample.zip");
        std::fs::write(&zip, b"PK fake zip body").unwrap();
        let check = |claim: String| {
            let result = json!({"ok":true, "included_count":1, "missing_count":1, "skipped_count":0,
                "zip_bytes":16, "sha256":claim, "entries":[{"archive_path":"config.json","status":"included",
                "redacted":true,"original_bytes":40,"included_bytes":30},{"archive_path":"license.json","status":"missing"}]});
            let export = contract::parse_diagnostics(&result, "sample.zip", "Downloads").unwrap();
            report_from(export, &zip, &result).unwrap()
        };
        let report = check(hex(&sha256(b"PK fake zip body")));
        assert_eq!(report.sha256, hex(&sha256(b"PK fake zip body")));
        assert!(report.sha256_verified);
        assert_eq!(report.redaction.redacted_files, 1);
        assert_eq!(report.redaction.missing_files, 1);
        assert_eq!(report.entries.len(), 2);
        let wire = serde_json::to_string(&report).unwrap();
        assert!(!wire.contains(&*out.to_string_lossy().replace('\\', "\\\\")));

        let report = check("0".repeat(64));
        assert!(!report.sha256_verified);
        assert_eq!(report.sha256, hex(&sha256(b"PK fake zip body")));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn license_details_uses_native_daemon_route_without_python() {
        let token = "0123456789abcdef0123456789abcdef01234567";
        let body = json!({
            "schema_version": 1,
            "status": "valid",
            "valid": true,
            "edition": "Pro",
            "seats": 5,
            "expiry": "2028-01-01T00:00:00Z",
            "perpetual_fallback": true
        })
        .to_string();
        let reply: &'static str = Box::leak(
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                .into_boxed_str(),
        );
        let (port, handle) = crate::daemon_client::test_support::serve_once(reply);
        let skill = temp_dir("native-details");
        std::fs::create_dir_all(skill.join(crate::daemon_client::DAEMON_DIR)).unwrap();
        let rec = json!({"port": 1, "token": token, "instance": "t", "http_port": port});
        std::fs::write(
            skill.join(crate::daemon_client::DAEMON_DIR).join(crate::daemon_client::LOCAL_API_FILE),
            serde_json::to_vec(&rec).unwrap(),
        )
        .unwrap();

        // No scripts/license_check.py exists; must succeed purely via GET /v1/license.
        let details = license_details_in(&skill).unwrap();
        let req = handle.join().unwrap();
        assert!(req.starts_with("GET /v1/license HTTP/1.1"));
        assert!(details.present && details.verified);
        assert_eq!(details.verification_reason, "license_valid");
        assert_eq!(details.fields.plan.as_deref(), Some("Pro"));
        assert_eq!(details.fields.seats, Some(5));
        assert_eq!(details.status.mode, LicenseMode::Unrestricted);

        std::fs::remove_dir_all(&skill).unwrap();
    }
}
