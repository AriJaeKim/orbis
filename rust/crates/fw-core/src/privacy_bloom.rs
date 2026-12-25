#![forbid(unsafe_code)]
//! Keyed-MAC Bloom filter for zero-PII open-source privacy gating.
//!
//! Commits only a <= 4 KiB bitset (`tests/fixtures/oss_privacy_bloom.json`) keyed with an
//! out-of-repo 256-bit secret (`ORBIS_PRIVACY_FILTER_KEY` or `~/.fleet-watch/privacy_filter.key`).
//! Without the key the bitset is indistinguishable from random under the HMAC-SHA256 PRF
//! assumption, defeating offline dictionary attacks while scanning repositories in O(N) time.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAC_ALG_HMAC_SHA256: &str = "hmac-sha256-v1";
pub const DOMAIN_TAG: &[u8] = b"orbis-privacy-bloom-v1\0";
pub const ALLOWLIST_DOMAIN_TAG: &[u8] = b"orbis-privacy-bloom-allow-v1\0";

pub const KEY_BYTES: usize = 32;
pub const DEFAULT_M_BITS: usize = 16_384;
pub const MIN_M_BITS: usize = 1_024;
pub const MAX_M_BITS: usize = 65_536;
pub const DEFAULT_K_HASHES: usize = 16;
pub const MIN_K_HASHES: usize = 1;
pub const MAX_K_HASHES: usize = 32;
pub const MAX_FIXTURE_BYTES: usize = 4_096;
pub const MIN_TOKEN_LEN: usize = 3;
pub const MAX_TOKEN_LEN: usize = 128;

pub const ENV_PRIVACY_FILTER_KEY: &str = "ORBIS_PRIVACY_FILTER_KEY";
pub const ENV_PRIVACY_FILTER_KEY_FILE: &str = "ORBIS_PRIVACY_FILTER_KEY_FILE";
pub const ENV_PRIVACY_BLOOM_FILE: &str = "FW_PRIVACY_BLOOM_FILE";
pub const ENV_PRIVACY_REQUIRE_BLOOM: &str = "FW_PRIVACY_REQUIRE_BLOOM";
pub const DEFAULT_KEY_REL_PATH: &str = ".fleet-watch/privacy_filter.key";
pub const DEFAULT_FIXTURE_REL_PATH: &str = "tests/fixtures/oss_privacy_bloom.json";

/// 256-bit secret key for the keyed Bloom filter. Never prints raw bytes in Debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct PrivacyFilterKey([u8; KEY_BYTES]);

impl fmt::Debug for PrivacyFilterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivacyFilterKey(<redacted>)")
    }
}

impl PrivacyFilterKey {
    pub const fn from_bytes(bytes: [u8; KEY_BYTES]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; KEY_BYTES] {
        &self.0
    }

    /// Parse a 32-byte key from trimmed ASCII hex (64 chars) or standard/URL-safe base64.
    pub fn parse(raw: &str) -> Result<Self, PrivacyBloomError> {
        let trimmed = raw.trim();
        if trimmed.len() == KEY_BYTES * 2 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut out = [0u8; KEY_BYTES];
            let bytes = trimmed.as_bytes();
            for i in 0..KEY_BYTES {
                let hi = hex_nibble(bytes[i * 2]).ok_or(PrivacyBloomError::InvalidKey)?;
                let lo = hex_nibble(bytes[i * 2 + 1]).ok_or(PrivacyBloomError::InvalidKey)?;
                out[i] = (hi << 4) | lo;
            }
            return Ok(Self(out));
        }
        for decoded in [
            STANDARD.decode(trimmed),
            URL_SAFE.decode(trimmed),
            URL_SAFE_NO_PAD.decode(trimmed),
        ] {
            if let Ok(bytes) = decoded
                && bytes.len() == KEY_BYTES
            {
                let mut out = [0u8; KEY_BYTES];
                out.copy_from_slice(&bytes);
                return Ok(Self(out));
            }
        }
        Err(PrivacyBloomError::InvalidKey)
    }

    /// Load a key from a file on disk (bounded to 512 bytes).
    pub fn from_file(path: &Path) -> Result<Self, PrivacyBloomError> {
        let meta = std::fs::metadata(path).map_err(|_| PrivacyBloomError::KeyReadFailed)?;
        if meta.len() > 512 {
            return Err(PrivacyBloomError::InvalidKey);
        }
        let raw = std::fs::read_to_string(path).map_err(|_| PrivacyBloomError::KeyReadFailed)?;
        Self::parse(&raw)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrivacyBloomError {
    InvalidKey,
    KeyReadFailed,
    FixtureTooLarge,
    FixtureReadFailed,
    InvalidJson,
    UnsupportedSchema,
    UnsupportedMacAlg,
    InvalidParameters,
    InvalidBitset,
    InvalidAllowlistEntry,
    InvalidToken,
}

impl fmt::Display for PrivacyBloomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidKey => "privacy filter key must decode to 32 bytes (hex or base64)",
            Self::KeyReadFailed => "failed to read privacy filter key file",
            Self::FixtureTooLarge => "privacy bloom fixture exceeds 4 KiB limit",
            Self::FixtureReadFailed => "failed to read privacy bloom fixture",
            Self::InvalidJson => "invalid privacy bloom JSON payload",
            Self::UnsupportedSchema => "unsupported privacy bloom schema_version",
            Self::UnsupportedMacAlg => "unsupported privacy bloom mac_alg",
            Self::InvalidParameters => "invalid privacy bloom m_bits or k_hashes",
            Self::InvalidBitset => "invalid privacy bloom base64 bitset or length mismatch",
            Self::InvalidAllowlistEntry => "invalid privacy bloom allowlist_macs entry",
            Self::InvalidToken => "invalid canonical privacy bloom token",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for PrivacyBloomError {}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct AllowlistMac {
    pub path: String,
    pub mac16: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct FixtureWire {
    schema_version: u32,
    mac_alg: String,
    m_bits: usize,
    k_hashes: usize,
    bits_b64: String,
    #[serde(default)]
    allowlist_macs: Vec<AllowlistMac>,
}

/// Validated keyed-MAC Bloom filter ready for insertion or read-only scanning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyedBloomFilter {
    m_bits: usize,
    k_hashes: usize,
    bits: Vec<u8>,
    allowlist: HashSet<(String, String)>,
}

impl KeyedBloomFilter {
    /// Construct an empty Bloom filter with validated `(m_bits, k_hashes)`.
    pub fn new(m_bits: usize, k_hashes: usize) -> Result<Self, PrivacyBloomError> {
        validate_params(m_bits, k_hashes)?;
        Ok(Self {
            m_bits,
            k_hashes,
            bits: vec![0u8; m_bits / 8],
            allowlist: HashSet::new(),
        })
    }

    /// Construct an empty Bloom filter using default sizing (`16_384` bits / `2 KiB`, `k = 16`).
    pub fn with_defaults() -> Self {
        Self::new(DEFAULT_M_BITS, DEFAULT_K_HASHES).expect("default bloom parameters are valid")
    }

    pub fn m_bits(&self) -> usize {
        self.m_bits
    }

    pub fn k_hashes(&self) -> usize {
        self.k_hashes
    }

    pub fn bitset_bytes(&self) -> &[u8] {
        &self.bits
    }

    pub fn is_empty_bitset(&self) -> bool {
        self.bits.iter().all(|&b| b == 0)
    }

    /// Parse a fixture JSON slice (enforcing `<= MAX_FIXTURE_BYTES`).
    pub fn from_json_bytes(raw: &[u8]) -> Result<Self, PrivacyBloomError> {
        if raw.len() > MAX_FIXTURE_BYTES {
            return Err(PrivacyBloomError::FixtureTooLarge);
        }
        let wire: FixtureWire =
            serde_json::from_slice(raw).map_err(|_| PrivacyBloomError::InvalidJson)?;
        if wire.schema_version != SCHEMA_VERSION {
            return Err(PrivacyBloomError::UnsupportedSchema);
        }
        if wire.mac_alg != MAC_ALG_HMAC_SHA256 {
            return Err(PrivacyBloomError::UnsupportedMacAlg);
        }
        validate_params(wire.m_bits, wire.k_hashes)?;
        let bits = STANDARD
            .decode(wire.bits_b64.trim())
            .map_err(|_| PrivacyBloomError::InvalidBitset)?;
        if bits.len() != wire.m_bits / 8 {
            return Err(PrivacyBloomError::InvalidBitset);
        }
        let mut allowlist = HashSet::with_capacity(wire.allowlist_macs.len());
        for entry in wire.allowlist_macs {
            let norm_path = normalize_rel_path(&entry.path);
            if norm_path.is_empty()
                || entry.mac16.len() != 16
                || !entry
                    .mac16
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(PrivacyBloomError::InvalidAllowlistEntry);
            }
            allowlist.insert((norm_path, entry.mac16));
        }
        Ok(Self {
            m_bits: wire.m_bits,
            k_hashes: wire.k_hashes,
            bits,
            allowlist,
        })
    }

    /// Load and validate a fixture JSON file from disk.
    pub fn from_file(path: &Path) -> Result<Self, PrivacyBloomError> {
        let meta = std::fs::metadata(path).map_err(|_| PrivacyBloomError::FixtureReadFailed)?;
        if meta.len() > MAX_FIXTURE_BYTES as u64 {
            return Err(PrivacyBloomError::FixtureTooLarge);
        }
        let raw = std::fs::read(path).map_err(|_| PrivacyBloomError::FixtureReadFailed)?;
        Self::from_json_bytes(&raw)
    }

    /// Serialize this filter to canonical JSON bytes (rejects payloads > `MAX_FIXTURE_BYTES`).
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, PrivacyBloomError> {
        let mut allowlist_macs: Vec<AllowlistMac> = self
            .allowlist
            .iter()
            .map(|(path, mac16)| AllowlistMac {
                path: path.clone(),
                mac16: mac16.clone(),
            })
            .collect();
        allowlist_macs.sort_by(|a, b| (&a.path, &a.mac16).cmp(&(&b.path, &b.mac16)));
        let wire = FixtureWire {
            schema_version: SCHEMA_VERSION,
            mac_alg: MAC_ALG_HMAC_SHA256.to_owned(),
            m_bits: self.m_bits,
            k_hashes: self.k_hashes,
            bits_b64: STANDARD.encode(&self.bits),
            allowlist_macs,
        };
        let mut out = serde_json::to_vec_pretty(&wire).map_err(|_| PrivacyBloomError::InvalidJson)?;
        out.push(b'\n');
        if out.len() > MAX_FIXTURE_BYTES {
            return Err(PrivacyBloomError::FixtureTooLarge);
        }
        Ok(out)
    }

    /// Insert a single token after canonicalization (`trim` + lowercase, len `3..=128`).
    pub fn insert_token(
        &mut self,
        key: &PrivacyFilterKey,
        raw_token: &str,
    ) -> Result<(), PrivacyBloomError> {
        let token = canonicalize_token(raw_token).ok_or(PrivacyBloomError::InvalidToken)?;
        for bit in self.bit_positions(key, &token) {
            self.bits[bit >> 3] |= 1u8 << (bit & 7);
        }
        Ok(())
    }

    /// Register a keyed per-file allowlist entry without storing plaintext tokens.
    pub fn insert_allowlist(
        &mut self,
        key: &PrivacyFilterKey,
        rel_path: &str,
        raw_token: &str,
    ) -> Result<(), PrivacyBloomError> {
        let norm_path = normalize_rel_path(rel_path);
        let token = canonicalize_token(raw_token).ok_or(PrivacyBloomError::InvalidToken)?;
        if norm_path.is_empty() {
            return Err(PrivacyBloomError::InvalidAllowlistEntry);
        }
        let mac16 = allowlist_mac16(key, &norm_path, &token);
        self.allowlist.insert((norm_path, mac16));
        Ok(())
    }

    /// Test membership of an already-canonical token (or raw token after canonicalization).
    pub fn contains_token(&self, key: &PrivacyFilterKey, raw_token: &str) -> bool {
        if self.is_empty_bitset() {
            return false;
        }
        let Some(token) = canonicalize_token(raw_token) else {
            return false;
        };
        self.contains_canonical(key, &token, None)
    }

    fn contains_canonical(
        &self,
        key: &PrivacyFilterKey,
        canonical: &str,
        norm_path: Option<&str>,
    ) -> bool {
        for bit in self.bit_positions(key, canonical) {
            if (self.bits[bit >> 3] & (1u8 << (bit & 7))) == 0 {
                return false;
            }
        }
        if let Some(path) = norm_path
            && !self.allowlist.is_empty()
        {
            let mac16 = allowlist_mac16(key, path, canonical);
            if self.allowlist.contains(&(path.to_owned(), mac16)) {
                return false;
            }
        }
        true
    }

    /// Scan arbitrary text and return `true` if any extracted canonical token matches.
    /// Never returns or logs the matched token.
    pub fn matches_text(
        &self,
        key: &PrivacyFilterKey,
        text: &str,
        rel_path: Option<&str>,
    ) -> bool {
        if self.is_empty_bitset() {
            return false;
        }
        let norm_path = rel_path.map(normalize_rel_path);
        let path_ref = norm_path.as_deref().filter(|p| !p.is_empty());
        let mut seen = HashSet::new();
        let mut matched = false;
        visit_canonical_tokens(text, |token| {
            if matched {
                return;
            }
            if seen.insert(token.to_owned()) && self.contains_canonical(key, token, path_ref) {
                matched = true;
            }
        });
        matched
    }

    /// Scan text line-by-line and return sorted 1-based line numbers containing a match.
    /// Never exposes matched tokens.
    pub fn matching_lines(
        &self,
        key: &PrivacyFilterKey,
        text: &str,
        rel_path: Option<&str>,
    ) -> Vec<usize> {
        if self.is_empty_bitset() {
            return Vec::new();
        }
        let norm_path = rel_path.map(normalize_rel_path);
        let path_ref = norm_path.as_deref().filter(|p| !p.is_empty());
        let mut hit_lines = Vec::new();
        let mut token_cache: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        for (idx, line) in text.lines().enumerate() {
            let mut line_hit = false;
            visit_canonical_tokens(line, |token| {
                if line_hit {
                    return;
                }
                let is_match = if let Some(&cached) = token_cache.get(token) {
                    cached
                } else {
                    let result = self.contains_canonical(key, token, path_ref);
                    token_cache.insert(token.to_owned(), result);
                    result
                };
                if is_match {
                    line_hit = true;
                }
            });
            if line_hit {
                hit_lines.push(idx + 1);
            }
        }
        hit_lines
    }

    fn bit_positions(&self, key: &PrivacyFilterKey, canonical_token: &str) -> Vec<usize> {
        let mut msg = Vec::with_capacity(DOMAIN_TAG.len() + canonical_token.len());
        msg.extend_from_slice(DOMAIN_TAG);
        msg.extend_from_slice(canonical_token.as_bytes());
        let digest = hmac_sha256(key.as_bytes(), &msg);
        let h1 = u64::from_le_bytes(digest[0..8].try_into().expect("8 bytes"));
        let h2 = u64::from_le_bytes(digest[8..16].try_into().expect("8 bytes")) | 1;
        let mask = (self.m_bits - 1) as u64;
        let mut positions = Vec::with_capacity(self.k_hashes);
        for i in 0..self.k_hashes {
            let i64 = i as u64;
            let tri = if i64 == 0 { 0 } else { i64 * (i64 - 1) / 2 };
            let bit = h1.wrapping_add(i64.wrapping_mul(h2)).wrapping_add(tri) & mask;
            positions.push(bit as usize);
        }
        positions
    }
}

/// Resolve the optional privacy filter key from environment (`ORBIS_PRIVACY_FILTER_KEY`,
/// `ORBIS_PRIVACY_FILTER_KEY_FILE`) or default `~/.fleet-watch/privacy_filter.key`.
pub fn load_key_from_env() -> Result<Option<PrivacyFilterKey>, PrivacyBloomError> {
    if let Ok(raw) = std::env::var(ENV_PRIVACY_FILTER_KEY) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PrivacyFilterKey::parse(trimmed).map(Some);
        }
    }
    if let Ok(path_str) = std::env::var(ENV_PRIVACY_FILTER_KEY_FILE) {
        let trimmed = path_str.trim();
        if !trimmed.is_empty() {
            return PrivacyFilterKey::from_file(Path::new(trimmed)).map(Some);
        }
    }
    if let Some(default_path) = default_key_path()
        && default_path.is_file()
    {
        return PrivacyFilterKey::from_file(&default_path).map(Some);
    }
    Ok(None)
}

pub fn default_key_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(DEFAULT_KEY_REL_PATH))
}

pub fn require_bloom_from_env() -> bool {
    std::env::var(ENV_PRIVACY_REQUIRE_BLOOM).is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Canonicalize a single candidate token: trim whitespace, lowercase, enforce length bounds.
pub fn canonicalize_token(raw: &str) -> Option<String> {
    let lowered = raw.trim().to_lowercase();
    let len = lowered.len();
    if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&len)
        || lowered.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return None;
    }
    Some(lowered)
}

/// Normalize a repository-relative path to lowercase POSIX form.
pub fn normalize_rel_path(path: &str) -> String {
    let mut s = path.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_owned();
    }
    while let Some(rest) = s.strip_prefix('/') {
        s = rest.to_owned();
    }
    s.to_ascii_lowercase()
}

/// Extract deterministic multi-granularity canonical tokens from arbitrary text.
pub fn extract_canonical_tokens(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    visit_canonical_tokens(text, |token| {
        if seen.insert(token.to_owned()) {
            out.push(token.to_owned());
        }
    });
    out
}

fn visit_canonical_tokens(text: &str, mut emit: impl FnMut(&str)) {
    let lowered = if text.is_ascii() {
        text.to_ascii_lowercase()
    } else {
        text.to_lowercase()
    };
    let bytes = lowered.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && !is_span_byte(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && is_span_byte(bytes[i]) {
            i += 1;
        }
        if start == i {
            break;
        }
        let span = trim_non_alnum(&lowered[start..i]);
        if span.is_empty() {
            continue;
        }
        if span.contains('@') {
            let mut parts = span.split('@');
            if let (Some(raw_local), Some(raw_domain), None) =
                (parts.next(), parts.next(), parts.next())
            {
                let local = trim_non_alnum(raw_local);
                let domain = trim_non_alnum(raw_domain);
                if !local.is_empty() && !domain.is_empty() && domain.contains('.') {
                    let full = format!("{local}@{domain}");
                    emit_if_bounded(&full, &mut emit);
                }
            }
            for part in span.split('@') {
                emit_compound(part, &mut emit);
            }
        } else {
            emit_compound(span, &mut emit);
        }
    }
}

fn emit_compound(raw: &str, emit: &mut impl FnMut(&str)) {
    let span = trim_non_alnum(raw);
    if span.is_empty() {
        return;
    }
    emit_if_bounded(span, emit);
    for seg in span.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        let trimmed = trim_non_alnum(seg);
        if !trimmed.is_empty() {
            emit_if_bounded(trimmed, emit);
        }
    }
    for word in span.split(|c: char| !c.is_ascii_alphanumeric()) {
        if !word.is_empty() {
            emit_if_bounded(word, emit);
        }
    }
}

fn emit_if_bounded(token: &str, emit: &mut impl FnMut(&str)) {
    let len = token.len();
    if (MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&len) {
        emit(token);
    }
}

fn is_span_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-' | b'@')
}

fn trim_non_alnum(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_ascii_alphanumeric())
}

/// RFC 2104 HMAC-SHA256 using a 32-byte key (zero extra crates beyond `sha2`).
pub fn hmac_sha256(key: &[u8; KEY_BYTES], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..KEY_BYTES {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

pub fn allowlist_mac16(key: &PrivacyFilterKey, norm_path: &str, canonical_token: &str) -> String {
    let mut msg =
        Vec::with_capacity(ALLOWLIST_DOMAIN_TAG.len() + norm_path.len() + 1 + canonical_token.len());
    msg.extend_from_slice(ALLOWLIST_DOMAIN_TAG);
    msg.extend_from_slice(norm_path.as_bytes());
    msg.push(0);
    msg.extend_from_slice(canonical_token.as_bytes());
    let digest = hmac_sha256(key.as_bytes(), &msg);
    encode_hex(&digest[..8])
}

fn validate_params(m_bits: usize, k_hashes: usize) -> Result<(), PrivacyBloomError> {
    if !(MIN_M_BITS..=MAX_M_BITS).contains(&m_bits)
        || !m_bits.is_power_of_two()
        || !(MIN_K_HASHES..=MAX_K_HASHES).contains(&k_hashes)
    {
        return Err(PrivacyBloomError::InvalidParameters);
    }
    Ok(())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_known_vector() {
        let key = [0x0bu8; KEY_BYTES];
        let digest = hmac_sha256(&key, b"Hi There");
        // Verified against Python stdlib `hmac.digest(bytes([0x0b]*32), b"Hi There", "sha256")`.
        assert_eq!(
            encode_hex(&digest),
            "198a607eb44bfbc69903a0f1cf2bbdc5ba0aa3f3d9ae3c1c7a3b1696a0b68cf7"
        );
    }

    #[test]
    fn key_parser_accepts_hex_and_base64_and_rejects_short_or_corrupt() {
        let raw = [0x5au8; KEY_BYTES];
        let hex_key = encode_hex(&raw);
        let b64_key = STANDARD.encode(raw);
        let k1 = PrivacyFilterKey::parse(&hex_key).expect("hex key");
        let k2 = PrivacyFilterKey::parse(&b64_key).expect("b64 key");
        assert_eq!(k1, k2);
        assert_eq!(format!("{k1:?}"), "PrivacyFilterKey(<redacted>)");
        assert_eq!(PrivacyFilterKey::parse("short"), Err(PrivacyBloomError::InvalidKey));
        assert_eq!(
            PrivacyFilterKey::parse(&"z".repeat(64)),
            Err(PrivacyBloomError::InvalidKey)
        );
    }

    #[test]
    fn catches_synthetic_pii_with_zero_plaintext_and_wrong_key_isolation() {
        let key = PrivacyFilterKey::from_bytes([0x42; KEY_BYTES]);
        let wrong_key = PrivacyFilterKey::from_bytes([0x99; KEY_BYTES]);
        let secrets = [
            "synth_user_91",
            "DESKTOP-9X4K2M1",
            "PrivateVaultDir",
            "jane.synth@corp-priv.example",
        ];
        let mut bloom = KeyedBloomFilter::with_defaults();
        for token in secrets {
            bloom.insert_token(&key, token).expect("insert");
        }
        // Cross-language bit-for-bit parity with `tools/privacy_bloom_gen.py`.
        let bitset_digest: [u8; 32] = Sha256::digest(bloom.bitset_bytes()).into();
        assert_eq!(
            encode_hex(&bitset_digest),
            "44ded02d9f476e26e0af006961c63f1c17e4536fc9a8ce409629150c738211a2"
        );
        let json_bytes = bloom.to_json_bytes().expect("serialize");
        assert!(json_bytes.len() <= MAX_FIXTURE_BYTES);
        let lower_json = String::from_utf8_lossy(&json_bytes).to_ascii_lowercase();
        for token in secrets {
            assert!(!lower_json.contains(&token.to_ascii_lowercase()));
        }

        let loaded = KeyedBloomFilter::from_json_bytes(&json_bytes).expect("roundtrip");
        assert!(loaded.matches_text(
            &key,
            concat!(r"C:\Users\", "synth_user_91", r"\work\app.rs"),
            None
        ));
        assert!(loaded.matches_text(&key, "host = \"DESKTOP-9X4K2M1\"", None));
        assert!(loaded.matches_text(&key, "/mnt/d/PrivateVaultDir/notes.md", None));
        assert!(loaded.matches_text(&key, "owner: jane.synth@corp-priv.example", None));
        assert_eq!(
            loaded.matching_lines(
                &key,
                "clean line\nhost = DESKTOP-9X4K2M1\nalso clean\npath=/tmp/PrivateVaultDir/a",
                None
            ),
            vec![2, 4]
        );

        // Wrong key cannot verify membership (no offline oracle).
        assert!(!loaded.matches_text(&wrong_key, "DESKTOP-9X4K2M1", None));
        assert!(!loaded.matches_text(&wrong_key, "PrivateVaultDir", None));
    }

    #[test]
    fn keyed_allowlist_suppresses_only_exact_path_and_token() {
        let key = PrivacyFilterKey::from_bytes([0x17; KEY_BYTES]);
        let mut bloom = KeyedBloomFilter::with_defaults();
        bloom.insert_token(&key, "synthfolder").expect("insert");
        bloom
            .insert_allowlist(&key, "docs/allowed.md", "synthfolder")
            .expect("allowlist");
        let bytes = bloom.to_json_bytes().expect("serialize");
        let lower = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
        assert!(!lower.contains("synthfolder"));

        let loaded = KeyedBloomFilter::from_json_bytes(&bytes).expect("load");
        assert!(!loaded.matches_text(&key, "ref: synthfolder", Some("docs/allowed.md")));
        assert!(loaded.matches_text(&key, "ref: synthfolder", Some("docs/other.md")));
    }

    #[test]
    fn zero_false_positives_over_100_000_benign_code_words() {
        let key = PrivacyFilterKey::from_bytes([0x73; KEY_BYTES]);
        let mut bloom = KeyedBloomFilter::with_defaults();
        for i in 0..256 {
            bloom
                .insert_token(&key, &format!("priv_secret_token_{i:03}"))
                .expect("insert");
        }
        let mut fps = 0usize;
        for i in 0..100_000 {
            let word = format!("benign_code_identifier_{i:06}");
            if bloom.contains_token(&key, &word) {
                fps += 1;
            }
        }
        assert_eq!(fps, 0, "expected 0 false positives over 100,000 benign code words");
    }
}
