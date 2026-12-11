//! Offline Ed25519 license verification, matching `tools/release.py license verify`.
//!
//! A license is a JSON object `{schema, customer, edition, seats, expiry, signature}` (extra fields
//! are allowed and covered by the signature). The signature is Ed25519 over the canonical JSON of
//! every top-level field except `signature` (sorted keys, no spaces, UTF-8, not ASCII-escaped),
//! exactly as Python `manifest_signing_bytes` builds it.
//!
//! Verification is pure and fail-closed: anything malformed, unsigned or tampered is
//! [`LicenseStatus::Invalid`]; an authentic license past its expiry is [`LicenseStatus::Expired`];
//! only an authentic, unexpired license is [`LicenseStatus::Valid`]. Expiry is checked only after
//! the signature, so `Expired` always describes a genuinely minted license.
//!
//! Deliberately stricter than the Python verifier (both reject only licenses the minter never
//! emits): `expiry` must be the exact minted form `YYYY-MM-DDTHH:MM:SSZ`, and `seats` must fit in
//! a `u64`.
use crate::json::{Limits, MAX_DEPTH, parse_strict};
use crate::signing::{prime_order, signing_bytes_v1, verify_ed25519};
use chrono::NaiveDate;
use serde_json::{Map, Value};
use std::fmt;

/// The only license schema version this verifier understands (Python `LICENSE_SCHEMA_VERSION`).
pub const LICENSE_SCHEMA_VERSION: u64 = 1;
/// Largest license file accepted (Python `MAX_LICENSE_BYTES`).
pub const MAX_LICENSE_BYTES: usize = 16 * 1024;
/// Ed25519 public key length in bytes.
pub const PUBLIC_KEY_LEN: usize = 32;
/// Ed25519 signature length in bytes.
pub const SIGNATURE_LEN: usize = 64;
/// Length of the minted expiry form `YYYY-MM-DDTHH:MM:SSZ`.
const EXPIRY_LEN: usize = 20;
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// The fields of an authentic license.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct License {
    pub schema: u64,
    pub customer: String,
    pub edition: String,
    pub seats: u64,
    /// The expiry exactly as signed, e.g. `2030-01-01T00:00:00Z`.
    pub expiry: String,
    /// The expiry as Unix seconds (UTC).
    pub expiry_unix_secs: i64,
}

/// Why a license or public key was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseError {
    /// The license file exceeds [`MAX_LICENSE_BYTES`].
    TooLarge,
    /// Not strict UTF-8 JSON (syntax, duplicate keys, non-finite numbers, nesting).
    MalformedJson,
    /// The JSON document is not an object.
    NotAnObject,
    /// `schema` is missing, not an integer, or not [`LICENSE_SCHEMA_VERSION`].
    BadSchema,
    /// A required string field is missing, not a string, or blank.
    BadField(&'static str),
    /// `seats` is missing, not an integer, or below 1.
    BadSeats,
    /// `expiry` is not exactly `YYYY-MM-DDTHH:MM:SSZ` naming a real instant.
    BadExpiry,
    /// `signature` is not 64 bytes of hex.
    BadSignatureEncoding,
    /// The canonical signing bytes could not be built.
    Canonicalization,
    /// The Ed25519 signature does not verify under the public key.
    SignatureMismatch,
    /// The public key file or bytes are not one valid prime-order Ed25519 key.
    BadPublicKey,
}

impl fmt::Display for LicenseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "license exceeds {MAX_LICENSE_BYTES} bytes"),
            Self::MalformedJson => f.write_str("license is not strict UTF-8 JSON"),
            Self::NotAnObject => f.write_str("license JSON must be an object"),
            Self::BadSchema => write!(f, "license schema must be {LICENSE_SCHEMA_VERSION}"),
            Self::BadField(name) => write!(f, "license field {name} must be a non-empty string"),
            Self::BadSeats => f.write_str("license seats must be an integer >= 1"),
            Self::BadExpiry => f.write_str("license expiry must be YYYY-MM-DDTHH:MM:SSZ"),
            Self::BadSignatureEncoding => {
                write!(f, "license signature must be {SIGNATURE_LEN} hex bytes")
            }
            Self::Canonicalization => f.write_str("license cannot be canonicalized for signing"),
            Self::SignatureMismatch => f.write_str("signature check failed"),
            Self::BadPublicKey => f.write_str("invalid license public key"),
        }
    }
}
impl std::error::Error for LicenseError {}

/// The outcome of verifying a license. Never anything but `Valid` for a usable license.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseStatus {
    Valid(License),
    Expired(License),
    Invalid(LicenseError),
}

impl LicenseStatus {
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid(_))
    }
}

/// Python `str.isspace`: Unicode White_Space plus the ASCII separators U+001C..=U+001F.
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python `str.splitlines` boundaries.
fn py_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r'
            | '\u{0b}'
            | '\u{0c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Python `ed25519.from_hex`: every whitespace character dropped, then exactly `N` bytes of hex.
fn from_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digits: Vec<u8> = text
        .chars()
        .filter(|c| !py_space(*c))
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    if digits.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (byte, [hi, lo]) in out.iter_mut().zip(digits.as_chunks::<2>().0) {
        *byte = hi << 4 | lo;
    }
    Some(out)
}

/// The key from a `license_key.pub` file: one hex line, blank and `#` comment lines ignored
/// (Python `load_public_key`), and it must be a valid prime-order Ed25519 point.
pub fn parse_license_pubkey(file_bytes: &[u8]) -> Result<[u8; PUBLIC_KEY_LEN], LicenseError> {
    let text = String::from_utf8_lossy(file_bytes);
    let mut lines = text
        .split(py_line_break)
        .map(|line| line.trim_matches(py_space))
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Err(LicenseError::BadPublicKey);
    };
    let key = from_hex::<PUBLIC_KEY_LEN>(line).ok_or(LicenseError::BadPublicKey)?;
    if !prime_order(&key) {
        return Err(LicenseError::BadPublicKey);
    }
    Ok(key)
}

/// Unix seconds for the exact minted form `YYYY-MM-DDTHH:MM:SSZ` (year 0001..=9999).
fn parse_expiry(raw: &str) -> Option<i64> {
    let b = raw.as_bytes();
    let digits_at = |range: std::ops::Range<usize>| -> Option<u32> {
        b[range].iter().try_fold(0u32, |acc, d| {
            d.is_ascii_digit().then(|| acc * 10 + u32::from(d - b'0'))
        })
    };
    if b.len() != EXPIRY_LEN
        || [
            (4, b'-'),
            (7, b'-'),
            (10, b'T'),
            (13, b':'),
            (16, b':'),
            (19, b'Z'),
        ]
        .iter()
        .any(|&(i, c)| b[i] != c)
    {
        return None;
    }
    let year = digits_at(0..4)?;
    if year == 0 {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(year as i32, digits_at(5..7)?, digits_at(8..10)?)?;
    let time = date.and_hms_opt(digits_at(11..13)?, digits_at(14..16)?, digits_at(17..19)?)?;
    Some(time.and_utc().timestamp())
}

fn text_field(obj: &Map<String, Value>, name: &'static str) -> Result<String, LicenseError> {
    match obj.get(name) {
        Some(Value::String(s)) if !s.trim_matches(py_space).is_empty() => Ok(s.clone()),
        _ => Err(LicenseError::BadField(name)),
    }
}

/// A non-negative JSON integer token (not `1.0`, `1e0`, a bool or a string).
fn json_uint(value: Option<&Value>) -> Option<u64> {
    match value {
        Some(Value::Number(n)) if !n.to_string().contains(['.', 'e', 'E']) => n.as_u64(),
        _ => None,
    }
}

fn check(
    license_bytes: &[u8],
    public_key: &[u8],
    now_unix_secs: i64,
) -> Result<LicenseStatus, LicenseError> {
    if !prime_order(public_key) {
        return Err(LicenseError::BadPublicKey);
    }
    if license_bytes.len() > MAX_LICENSE_BYTES {
        return Err(LicenseError::TooLarge);
    }
    let body = license_bytes
        .strip_prefix(UTF8_BOM)
        .unwrap_or(license_bytes);
    let limits = Limits {
        max_bytes: MAX_LICENSE_BYTES,
        max_depth: MAX_DEPTH,
    };
    let doc = parse_strict(body, limits).map_err(|_| LicenseError::MalformedJson)?;
    let obj = doc.as_object().ok_or(LicenseError::NotAnObject)?;
    let schema = json_uint(obj.get("schema"))
        .filter(|&s| s == LICENSE_SCHEMA_VERSION)
        .ok_or(LicenseError::BadSchema)?;
    let seats = json_uint(obj.get("seats"))
        .filter(|&s| s >= 1)
        .ok_or(LicenseError::BadSeats)?;
    let customer = text_field(obj, "customer")?;
    let edition = text_field(obj, "edition")?;
    let expiry = text_field(obj, "expiry")?;
    let signature = text_field(obj, "signature")?;
    let expiry_unix_secs = parse_expiry(&expiry).ok_or(LicenseError::BadExpiry)?;
    let signature =
        from_hex::<SIGNATURE_LEN>(&signature).ok_or(LicenseError::BadSignatureEncoding)?;
    let signed = signing_bytes_v1(&doc).map_err(|_| LicenseError::Canonicalization)?;
    if !verify_ed25519(public_key, &signed, &signature) {
        return Err(LicenseError::SignatureMismatch);
    }
    let license = License {
        schema,
        customer,
        edition,
        seats,
        expiry,
        expiry_unix_secs,
    };
    Ok(if now_unix_secs >= expiry_unix_secs {
        LicenseStatus::Expired(license)
    } else {
        LicenseStatus::Valid(license)
    })
}

/// Verify a license file's bytes under a raw 32-byte Ed25519 public key at `now_unix_secs`.
/// Pure and offline; see the module docs for the outcomes.
pub fn verify_license_bytes(
    license_bytes: &[u8],
    public_key: &[u8],
    now_unix_secs: i64,
) -> LicenseStatus {
    check(license_bytes, public_key, now_unix_secs).unwrap_or_else(LicenseStatus::Invalid)
}
